use std::sync::OnceLock;

use crate::error::{CodecError, StageId};

pub const CODER_USE_BITS: u32 = 31;
pub const CODER_LIMIT100: u32 = 1u32 << CODER_USE_BITS;
pub const CODER_LIMIT025: u32 = CODER_LIMIT100 / 4;
pub const CODER_LIMIT050: u32 = (CODER_LIMIT100 / 4) * 2;
pub const CODER_LIMIT075: u32 = (CODER_LIMIT100 / 4) * 3;
pub const CODER_MAXSCALE: u32 = CODER_LIMIT025 - 1;
const MASK100: u32 = CODER_LIMIT100 - 1;

const NONE: u32 = u32::MAX;
const K_IMPLICIT_EOF_ZERO_BITS: u64 = 3072;
pub(crate) const RECIP_LEN: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AriError {
    OutOfMemory,
    Corrupted,
    UnexpectedEof,
    InvalidInterval,
    ScaleExceedsRange,
    EncRange,
    EncExcluded,
    EncNullOrder,
    InvalidModelSConfig,
    InvalidModelBConfig,
}

impl From<AriError> for CodecError {
    #[cold]
    #[inline(never)]
    fn from(err: AriError) -> Self {
        match err {
            AriError::OutOfMemory => CodecError::OutOfMemory,
            AriError::Corrupted => CodecError::fatal(StageId::None, "corrupted arithmetic stream"),
            AriError::UnexpectedEof => {
                CodecError::fatal(StageId::None, "unexpected end of arithmetic stream")
            }
            AriError::InvalidInterval => {
                CodecError::fatal(StageId::None, "invalid symbol interval in arithmetic encoder")
            }
            AriError::ScaleExceedsRange => {
                CodecError::fatal(StageId::None, "symbol scale exceeds arithmetic encoder range")
            }
            AriError::EncRange => {
                CodecError::fatal(StageId::None, "symbol out of range in arithmetic encoder")
            }
            AriError::EncExcluded => {
                CodecError::fatal(StageId::None, "excluded symbol in arithmetic encoder")
            }
            AriError::EncNullOrder => {
                CodecError::fatal(StageId::None, "cannot escape null order in arithmetic encoder")
            }
            AriError::InvalidModelSConfig => {
                CodecError::fatal(StageId::None, "invalid model_s configuration")
            }
            AriError::InvalidModelBConfig => {
                CodecError::fatal(StageId::None, "invalid model_b configuration")
            }
        }
    }
}

pub(crate) struct RecipTable {
    packed: [u64; RECIP_LEN],
}

impl RecipTable {
    fn new() -> Self {
        let mut packed = [0u64; RECIP_LEN];
        #[cfg(all(target_pointer_width = "64", not(target_arch = "wasm32")))]
        {
            for (d, slot) in packed.iter_mut().enumerate().skip(1) {
                *slot = (1u128 << 63).div_ceil(d as u128) as u64;
            }
        }
        #[cfg(not(all(target_pointer_width = "64", not(target_arch = "wasm32"))))]
        {
            for (d, slot) in packed.iter_mut().enumerate().skip(1) {
                let k = 31 - (d as u32).leading_zeros();
                let sh = 32 + k;
                let m = (1u64 << sh).div_ceil(d as u64);
                *slot = (m << 6) | u64::from(sh as u8);
            }
        }
        Self { packed }
    }

    #[inline(always)]
    pub(crate) fn packed_entry(&self, d: u32) -> Option<u64> {
        if d == 0 {
            return None;
        }
        self.packed.get(d as usize).copied()
    }

    #[inline(always)]
    pub(crate) fn div_u32_packed(n: u32, entry: u64) -> u32 {
        debug_assert!(n <= (1u32 << 31));
        #[cfg(all(target_pointer_width = "64", not(target_arch = "wasm32")))]
        {
            ((u128::from(n) * u128::from(entry)) >> 63) as u32
        }
        #[cfg(not(all(target_pointer_width = "64", not(target_arch = "wasm32"))))]
        {
            ((u64::from(n) * (entry >> 6)) >> (entry & 63)) as u32
        }
    }

    #[inline(always)]
    pub(crate) fn div_u32_small(&self, n: u32, d: u32) -> u32 {
        debug_assert!(n <= (1u32 << 31));
        debug_assert!(d >= 1 && (d as usize) < RECIP_LEN);
        Self::div_u32_packed(n, self.packed[(d as usize) & (RECIP_LEN - 1)])
    }

    #[inline(always)]
    pub(crate) fn div_u32(&self, n: u32, d: u32) -> u32 {
        debug_assert!(n <= (1u32 << 31));
        debug_assert!(d > 0);
        if let Some(&entry) = self.packed.get(d as usize) {
            Self::div_u32_packed(n, entry)
        } else {
            n / d
        }
    }
}

static RECIP_TABLE: OnceLock<RecipTable> = OnceLock::new();

#[inline]
pub(crate) fn recip_table() -> &'static RecipTable {
    RECIP_TABLE.get_or_init(RecipTable::new)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Symbol {
    pub low_count: u32,
    pub high_count: u32,
    pub scale: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodedSymbol {
    Escape,
    Symbol(u16),
}

pub struct ArithmeticBitWriter {
    data: Vec<u8>,
    bit_buf: u64,
    bits_used: u8,
}

impl Default for ArithmeticBitWriter {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl ArithmeticBitWriter {
    #[inline]
    pub fn new() -> Self {
        Self {
            data: Vec::new(),
            bit_buf: 0,
            bits_used: 0,
        }
    }

    #[inline]
    pub fn with_buffer(data: Vec<u8>) -> Self {
        Self {
            data,
            bit_buf: 0,
            bits_used: 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn emit_u64(&mut self, word: u64) -> Result<(), AriError> {
        if self.data.capacity() - self.data.len() < 8 {
            let grow = self.data.capacity().max(256);
            self.data
                .try_reserve(grow)
                .map_err(|_| AriError::OutOfMemory)?;
        }
        self.data.extend_from_slice(&word.to_be_bytes());
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn write_bits_flush(&mut self, val: u64, count: u32, used: u32) -> Result<(), AriError> {
        let hi_bits = 64 - used;
        let rem = used + count - 64;
        let word = (self.bit_buf << hi_bits) | (val >> rem);
        self.emit_u64(word)?;
        self.bit_buf = if rem == 0 {
            0
        } else {
            val & ((1u64 << rem) - 1)
        };
        self.bits_used = rem as u8;
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn write_bits(&mut self, val: u64, count: u32) -> Result<(), AriError> {
        debug_assert!((1..=63).contains(&count));
        debug_assert!(val < (1u64 << count));
        let used = u32::from(self.bits_used);
        let new_used = used + count;
        if new_used < 64 {
            self.bit_buf = (self.bit_buf << count) | val;
            self.bits_used = new_used as u8;
            return Ok(());
        }
        self.write_bits_flush(val, count, used)
    }

    #[inline(always)]
    pub fn write_bit<const BIT: u8>(&mut self) -> Result<(), AriError> {
        self.write_bits(u64::from(BIT & 1), 1)
    }

    #[inline(always)]
    pub fn write_n_zero_bits(&mut self, n: u64) -> Result<(), AriError> {
        if n == 0 {
            return Ok(());
        }
        if n <= 31 {
            return self.write_bits(0, n as u32);
        }
        self.write_n_zero_bits_slow(n)
    }

    #[cold]
    #[inline(never)]
    fn write_n_zero_bits_slow(&mut self, mut n: u64) -> Result<(), AriError> {
        if self.bits_used > 0 {
            let rem = u64::from(64 - self.bits_used);
            if n >= rem {
                let word = self.bit_buf << (rem as u32);
                self.emit_u64(word)?;
                self.bit_buf = 0;
                self.bits_used = 0;
                n -= rem;
            } else {
                self.bit_buf <<= n as u32;
                self.bits_used += n as u8;
                return Ok(());
            }
        }
        let full = usize::try_from(n / 8).map_err(|_| AriError::OutOfMemory)?;
        if full > 0 {
            self.data
                .try_reserve(full)
                .map_err(|_| AriError::OutOfMemory)?;
            self.data.resize(self.data.len() + full, 0);
        }
        self.bits_used = (n % 8) as u8;
        self.bit_buf = 0;
        Ok(())
    }

    #[inline(always)]
    pub fn write_n_one_bits(&mut self, n: u64) -> Result<(), AriError> {
        if n == 0 {
            return Ok(());
        }
        if n <= 31 {
            return self.write_bits((1u64 << n) - 1, n as u32);
        }
        self.write_n_one_bits_slow(n)
    }

    #[cold]
    #[inline(never)]
    fn write_n_one_bits_slow(&mut self, mut n: u64) -> Result<(), AriError> {
        if self.bits_used > 0 {
            let rem = u64::from(64 - self.bits_used);
            if n >= rem {
                let r = rem as u32;
                let word = (self.bit_buf << r) | (u64::MAX >> (64 - r));
                self.emit_u64(word)?;
                self.bit_buf = 0;
                self.bits_used = 0;
                n -= rem;
            } else {
                let nu = n as u32;
                self.bit_buf = (self.bit_buf << nu) | (u64::MAX >> (64 - nu));
                self.bits_used += n as u8;
                return Ok(());
            }
        }
        let full = usize::try_from(n / 8).map_err(|_| AriError::OutOfMemory)?;
        if full > 0 {
            self.data
                .try_reserve(full)
                .map_err(|_| AriError::OutOfMemory)?;
            self.data.resize(self.data.len() + full, 0xFF);
        }
        let tail = (n % 8) as u8;
        if tail > 0 {
            self.bit_buf = (1u64 << tail) - 1;
            self.bits_used = tail;
        }
        Ok(())
    }

    pub fn pad(&mut self) -> Result<(), AriError> {
        if self.bits_used > 0 {
            let nbytes = usize::from(self.bits_used.div_ceil(8));
            let aligned = self.bit_buf << (64 - u32::from(self.bits_used));
            self.data
                .try_reserve(nbytes)
                .map_err(|_| AriError::OutOfMemory)?;
            self.data.extend_from_slice(&aligned.to_be_bytes()[..nbytes]);
            self.bit_buf = 0;
            self.bits_used = 0;
        }
        Ok(())
    }

    #[inline]
    pub fn into_data(self) -> Vec<u8> {
        self.data
    }
}

pub struct ArithmeticEncoder {
    bitwriter: ArithmeticBitWriter,
    clow: u32,
    chigh: u32,
    nrbits: u64,
    recip: &'static RecipTable,
}

impl Default for ArithmeticEncoder {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl ArithmeticEncoder {
    #[inline]
    pub fn new() -> Self {
        Self {
            bitwriter: ArithmeticBitWriter::new(),
            clow: 0,
            chigh: CODER_LIMIT100 - 1,
            nrbits: 0,
            recip: recip_table(),
        }
    }

    #[inline]
    pub fn with_buffer(buf: Vec<u8>) -> Self {
        Self {
            bitwriter: ArithmeticBitWriter::with_buffer(buf),
            clow: 0,
            chigh: CODER_LIMIT100 - 1,
            nrbits: 0,
            recip: recip_table(),
        }
    }

    #[cold]
    #[inline(never)]
    fn flush_nrbits_and_tail(
        &mut self,
        old_nr: u64,
        first_bit: u32,
        bits: u64,
        k: u32,
    ) -> Result<(), AriError> {
        if first_bit == 0 {
            self.bitwriter.write_bit::<0>()?;
            self.bitwriter.write_n_one_bits(old_nr)?;
        } else {
            self.bitwriter.write_bit::<1>()?;
            self.bitwriter.write_n_zero_bits(old_nr)?;
        }
        if k > 1 {
            let rem = k - 1;
            self.bitwriter
                .write_bits(bits & ((1u64 << rem) - 1), rem)?;
        }
        Ok(())
    }

    #[inline(always)]
    fn normalize(&mut self, clow_local: u32, chigh_local: u32) -> Result<(), AriError> {
        debug_assert!(clow_local <= chigh_local && chigh_local < CODER_LIMIT100);
        if (chigh_local >> 29) - (clow_local >> 29) >= 2 {
            self.clow = clow_local;
            self.chigh = chigh_local;
            return Ok(());
        }
        self.normalize_slow(clow_local, chigh_local)
    }

    #[inline(never)]
    fn normalize_slow(&mut self, mut clow_local: u32, mut chigh_local: u32) -> Result<(), AriError> {
        debug_assert!(clow_local <= chigh_local && chigh_local < CODER_LIMIT100);
        let first_bit = u64::from((clow_local >> 30) & 1);
        let k = (((clow_local ^ chigh_local) << 1) | 1).leading_zeros();
        let bits = u64::from(clow_local >> (31 - k));
        let old_nr = self.nrbits;

        clow_local = (clow_local << k) & MASK100;
        chigh_local = (!((!chigh_local) << k)) & MASK100;

        let e3 = (((!clow_local) | chigh_local) << 2 | 3).leading_zeros();
        clow_local = (clow_local << e3) & (CODER_LIMIT050 - 1);
        chigh_local = (!((!chigh_local) << e3) & (CODER_LIMIT050 - 1)) | CODER_LIMIT050;

        self.clow = clow_local;
        self.chigh = chigh_local;

        let is_e12 = k != 0;
        let e12_mask = u64::from(is_e12).wrapping_neg();
        self.nrbits = (old_nr & !e12_mask) + u64::from(e3);

        if old_nr > 32 && is_e12 {
            return self.flush_nrbits_and_tail(old_nr, first_bit as u32, bits, k);
        }

        let nr = old_nr.min(32) as u32;
        let rem = k.wrapping_sub(1) & 31;
        let top_part = (1u64 << nr) - (first_bit ^ 1);
        let combined = (top_part << rem) | (bits ^ (first_bit << rem));
        let emit_n = (nr + k) & (e12_mask as u32);
        let emit_bits = combined & e12_mask;

        let used = u32::from(self.bitwriter.bits_used);
        let new_used = used + emit_n;
        if new_used < 64 {
            self.bitwriter.bit_buf = (self.bitwriter.bit_buf << emit_n) | emit_bits;
            self.bitwriter.bits_used = new_used as u8;
            return Ok(());
        }
        self.bitwriter.write_bits_flush(emit_bits, emit_n, used)
    }

    #[inline]
    pub fn encode(&mut self, s: Symbol) -> Result<(), AriError> {
        if s.scale == 0 || s.low_count >= s.high_count || s.high_count > s.scale {
            return Err(AriError::InvalidInterval);
        }
        self.encode_unchecked(s.low_count, s.high_count, s.scale)
    }

    #[inline(always)]
    pub(crate) fn encode_unchecked(
        &mut self,
        low_count: u32,
        high_count: u32,
        scale: u32,
    ) -> Result<(), AriError> {
        debug_assert!(scale > 0 && low_count < high_count && high_count <= scale);
        let clow_base = self.clow;
        let cstep = self.recip.div_u32(self.chigh - clow_base + 1, scale);
        if cstep == 0 {
            return Err(AriError::ScaleExceedsRange);
        }

        let chigh_local = clow_base + (cstep * high_count) - 1;
        let clow_local = clow_base + (cstep * low_count);
        self.normalize(clow_local, chigh_local)
    }

    #[inline(always)]
    pub(crate) fn encode_unchecked_small(
        &mut self,
        low_count: u32,
        high_count: u32,
        scale: u32,
    ) -> Result<(), AriError> {
        debug_assert!(
            scale > 0 && (scale as usize) < RECIP_LEN && low_count < high_count && high_count <= scale
        );
        let clow_base = self.clow;
        let cstep = self.recip.div_u32_small(self.chigh - clow_base + 1, scale);
        debug_assert!(cstep > 0);
        let chigh_local = clow_base + (cstep * high_count) - 1;
        let clow_local = clow_base + (cstep * low_count);
        self.normalize(clow_local, chigh_local)
    }

    #[inline]
    pub(crate) fn encode_binary(
        &mut self,
        counts0: u32,
        scale: u32,
        bit: u8,
    ) -> Result<(), AriError> {
        debug_assert!(scale > 0 && counts0 > 0 && counts0 < scale);
        let clow_base = self.clow;
        let cstep = self.recip.div_u32(self.chigh - clow_base + 1, scale);
        if cstep == 0 {
            return Err(AriError::ScaleExceedsRange);
        }
        let split = cstep * counts0;
        let span = cstep * scale;
        let is_one = bit != 0;
        let clow_local = clow_base + if is_one { split } else { 0 };
        let chigh_local = clow_base + if is_one { span } else { split } - 1;
        self.normalize(clow_local, chigh_local)
    }

    #[inline(always)]
    pub(crate) fn encode_binary_small(
        &mut self,
        counts0: u32,
        scale: u32,
        bit: u8,
    ) -> Result<(), AriError> {
        debug_assert!(
            scale > 0 && (scale as usize) < RECIP_LEN && counts0 > 0 && counts0 < scale
        );
        let clow_base = self.clow;
        let cstep = self.recip.div_u32_small(self.chigh - clow_base + 1, scale);
        debug_assert!(cstep > 0);
        let split = cstep * counts0;
        let span = cstep * scale;
        let is_one = bit != 0;
        let clow_local = clow_base + if is_one { split } else { 0 };
        let chigh_local = clow_base + if is_one { span } else { split } - 1;
        self.normalize(clow_local, chigh_local)
    }

    pub fn finalize(mut self) -> Result<Vec<u8>, AriError> {
        if self.clow < CODER_LIMIT025 {
            self.bitwriter.write_bit::<0>()?;
            self.bitwriter.write_bit::<1>()?;
            self.bitwriter.write_n_one_bits(self.nrbits)?;
            self.nrbits = 0;
        } else {
            self.bitwriter.write_bit::<1>()?;
            if self.nrbits > K_IMPLICIT_EOF_ZERO_BITS {
                self.bitwriter
                    .write_n_zero_bits(self.nrbits - K_IMPLICIT_EOF_ZERO_BITS)?;
            }
            self.nrbits = 0;
        }

        self.bitwriter.pad()?;
        Ok(self.bitwriter.into_data())
    }
}

pub struct ArithmeticDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bits_left: i32,
    eof_zero_bytes: usize,
    eof_e12_bits: u32,
    ccode: u32,
    clow: u32,
    chigh: u32,
    cstep: u32,
    cscale: u32,
    recip: &'static RecipTable,
}

impl<'a> ArithmeticDecoder<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self, AriError> {
        let mut dec = Self {
            data,
            pos: 0,
            bit_buf: 0,
            bits_left: 0,
            eof_zero_bytes: 0,
            eof_e12_bits: 0,
            ccode: 0,
            clow: 0,
            chigh: CODER_LIMIT100 - 1,
            cstep: 0,
            cscale: 0,
            recip: recip_table(),
        };
        dec.ccode = dec.read_bits(CODER_USE_BITS as i32)?;
        Ok(dec)
    }

    #[cold]
    #[inline(never)]
    fn fill_bit_reservoir(&mut self) -> Result<(), AriError> {
        if let Some(chunk) = self.data.get(self.pos..).and_then(|s| s.first_chunk::<8>()) {
            let word = u64::from_be_bytes(*chunk);
            if self.bits_left == 0 {
                self.bit_buf = word;
                self.pos += 8;
                self.bits_left = 64;
                return Ok(());
            } else if self.bits_left <= 56 {
                let add_bytes = ((64 - self.bits_left) >> 3) as usize;
                let add_bits = (add_bytes as u32) << 3;
                self.bit_buf |= (word & (!0u64 << (64 - add_bits))) >> (self.bits_left as u32);
                self.pos += add_bytes;
                self.bits_left += add_bits as i32;
                return Ok(());
            }
            return Ok(());
        }

        while self.bits_left <= 56 {
            let next_b = if let Some(&b) = self.data.get(self.pos) {
                self.pos += 1;
                b
            } else {
                self.eof_zero_bytes += 1;
                if self.eof_zero_bytes > 512 {
                    return Err(AriError::UnexpectedEof);
                }
                0
            };
            self.bit_buf |= u64::from(next_b) << (56 - (self.bits_left as u32));
            self.bits_left += 8;
        }
        Ok(())
    }

    #[inline(always)]
    fn read_bits(&mut self, k: i32) -> Result<u32, AriError> {
        debug_assert!((1..=31).contains(&k));
        if self.bits_left < k {
            self.fill_bit_reservoir()?;
        }
        let ku = k as u32;
        let val = (self.bit_buf >> (64 - ku)) as u32;
        self.bit_buf <<= ku;
        self.bits_left -= k;
        Ok(val)
    }

    #[inline(always)]
    fn normalize(&mut self, clow_local: u32, chigh_local: u32) -> Result<(), AriError> {
        debug_assert!(
            clow_local <= self.ccode
                && self.ccode <= chigh_local
                && chigh_local < CODER_LIMIT100
        );
        if (chigh_local >> 29) - (clow_local >> 29) >= 2 {
            self.clow = clow_local;
            self.chigh = chigh_local;
            return Ok(());
        }
        self.normalize_slow(clow_local, chigh_local)
    }

    #[inline(never)]
    fn normalize_slow(&mut self, clow_local: u32, chigh_local: u32) -> Result<(), AriError> {
        let k = (((clow_local ^ chigh_local) << 1) | 1).leading_zeros();
        let clow_k = (clow_local << k) & MASK100;
        let chigh_k = (!((!chigh_local) << k)) & MASK100;
        let e3 = (((!clow_k) | chigh_k) << 2 | 3).leading_zeros();
        let total_shift = k + e3;
        if (self.bits_left < total_shift as i32) | (self.eof_zero_bytes > 8) {
            return self.normalize_slow_guard(clow_local, chigh_local);
        }
        let bit_buf = self.bit_buf;
        let mut stream = (u64::from(self.ccode) << 31) | (bit_buf >> 33);
        stream <<= k;

        let clow_out = (clow_k << e3) & (CODER_LIMIT050 - 1);
        let chigh_out = (!((!chigh_k) << e3) & (CODER_LIMIT050 - 1)) | CODER_LIMIT050;
        let msb = stream & (1u64 << 61);
        let ccode_out = ((msb | ((stream << e3) & ((1u64 << 61) - 1))) >> 31) as u32;

        self.bit_buf = bit_buf << total_shift;
        self.bits_left -= total_shift as i32;
        self.chigh = chigh_out;
        self.clow = clow_out;
        self.ccode = ccode_out;
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn normalize_slow_guard(
        &mut self,
        clow_local: u32,
        chigh_local: u32,
    ) -> Result<(), AriError> {
        if ((clow_local ^ chigh_local) & CODER_LIMIT050) == 0 {
            return self.normalize_slow_refill(clow_local, chigh_local);
        }
        if ((clow_local & !chigh_local) & CODER_LIMIT025) != 0 {
            let ccode_local = self.ccode;
            return self.normalize_slow_e3_refill(clow_local, chigh_local, ccode_local);
        }
        self.clow = clow_local;
        self.chigh = chigh_local;
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn normalize_slow_refill(
        &mut self,
        mut clow_local: u32,
        mut chigh_local: u32,
    ) -> Result<(), AriError> {
        let mut ccode_local = self.ccode;
        let k = (((clow_local ^ chigh_local) << 1) | 1).leading_zeros();
        if self.eof_zero_bytes > 8 {
            self.eof_e12_bits = self.eof_e12_bits.saturating_add(k);
            if self.eof_e12_bits > 64 {
                return Err(AriError::UnexpectedEof);
            }
        }
        let bits = self.read_bits(k as i32)?;
        clow_local = (clow_local << k) & MASK100;
        chigh_local = (!((!chigh_local) << k)) & MASK100;
        ccode_local = ((ccode_local << k) | bits) & MASK100;

        if ((clow_local & !chigh_local) & CODER_LIMIT025) != 0 {
            return self.normalize_slow_e3_refill(clow_local, chigh_local, ccode_local);
        }
        self.chigh = chigh_local;
        self.clow = clow_local;
        self.ccode = ccode_local;
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn normalize_slow_e3_refill(
        &mut self,
        mut clow_local: u32,
        mut chigh_local: u32,
        mut ccode_local: u32,
    ) -> Result<(), AriError> {
        while clow_local >= CODER_LIMIT025 && chigh_local < CODER_LIMIT075 {
            clow_local &= CODER_LIMIT025 - 1;
            chigh_local ^= CODER_LIMIT025 + CODER_LIMIT050;
            ccode_local -= CODER_LIMIT025;
            clow_local <<= 1;
            chigh_local = (chigh_local << 1) + 1;
            ccode_local = (ccode_local << 1) | self.read_bits(1)?;
        }
        self.chigh = chigh_local;
        self.clow = clow_local;
        self.ccode = ccode_local;
        Ok(())
    }

    #[inline(always)]
    pub fn decode_count(&mut self, scale: u32) -> Result<u32, AriError> {
        if scale == 0 || self.chigh < self.clow || self.ccode < self.clow || self.ccode > self.chigh
        {
            self.cstep = 0;
            self.cscale = 0;
            return Err(AriError::Corrupted);
        }
        let cstep = self.recip.div_u32((self.chigh - self.clow) + 1, scale);
        if cstep == 0 {
            self.cstep = 0;
            self.cscale = 0;
            return Err(AriError::Corrupted);
        }
        self.cstep = cstep;
        self.cscale = scale;

        let count = (self.ccode - self.clow) / cstep;
        if count >= scale {
            self.cstep = 0;
            self.cscale = 0;
            return Err(AriError::Corrupted);
        }
        Ok(count)
    }

    #[inline(always)]
    pub fn decode(&mut self, dec_or_unused: Symbol) -> Result<(), AriError> {
        let s = dec_or_unused;
        if self.cstep == 0
            || s.scale == 0
            || s.scale != self.cscale
            || s.low_count >= s.high_count
            || s.high_count > s.scale
        {
            self.cstep = 0;
            self.cscale = 0;
            return Err(AriError::Corrupted);
        }

        let ccode_local = self.ccode;
        let clow_base = self.clow;
        if self.chigh < clow_base || self.chigh >= CODER_LIMIT100 {
            self.cstep = 0;
            self.cscale = 0;
            return Err(AriError::Corrupted);
        }
        let range = u64::from(self.chigh - clow_base) + 1;
        let hi_span = u64::from(self.cstep) * u64::from(s.high_count);
        if hi_span == 0 || hi_span > range {
            self.cstep = 0;
            self.cscale = 0;
            return Err(AriError::Corrupted);
        }
        let lo_span = u64::from(self.cstep) * u64::from(s.low_count);
        let chigh_local = (u64::from(clow_base) + hi_span - 1) as u32;
        let clow_local = (u64::from(clow_base) + lo_span) as u32;

        if ccode_local < clow_local || ccode_local > chigh_local {
            self.cstep = 0;
            self.cscale = 0;
            return Err(AriError::Corrupted);
        }

        self.cstep = 0;
        self.cscale = 0;
        self.normalize(clow_local, chigh_local)
    }

    #[inline(always)]
    pub(crate) fn prepare_step(&mut self, scale: u32) -> Result<(u32, u32), AriError> {
        debug_assert!(self.chigh >= self.clow && self.ccode >= self.clow && self.ccode <= self.chigh);
        if scale == 0 {
            return Err(AriError::Corrupted);
        }
        let cstep = self.recip.div_u32((self.chigh - self.clow) + 1, scale);
        if cstep == 0 {
            return Err(AriError::Corrupted);
        }
        let diff = self.ccode - self.clow;
        if diff >= cstep * scale {
            return Err(AriError::Corrupted);
        }
        Ok((cstep, diff))
    }

    #[inline(always)]
    pub(crate) fn prepare_step_small(&mut self, scale: u32) -> Result<(u32, u32), AriError> {
        debug_assert!(
            scale > 0
                && (scale as usize) < RECIP_LEN
                && self.chigh >= self.clow
                && self.ccode >= self.clow
                && self.ccode <= self.chigh
        );
        let cstep = self.recip.div_u32_small((self.chigh - self.clow) + 1, scale);
        debug_assert!(cstep > 0);
        let diff = self.ccode - self.clow;
        if diff >= cstep * scale {
            return Err(AriError::Corrupted);
        }
        Ok((cstep, diff))
    }

    #[inline(always)]
    pub(crate) fn finish_decode_offsets(&mut self, lo_off: u32, hi_off: u32) -> Result<(), AriError> {
        let clow_base = self.clow;
        let clow_local = clow_base + lo_off;
        let chigh_local = clow_base + hi_off - 1;
        let ccode_local = self.ccode;
        if ccode_local < clow_local || ccode_local > chigh_local {
            return Err(AriError::Corrupted);
        }
        self.normalize(clow_local, chigh_local)
    }

    #[inline(always)]
    pub(crate) fn finish_decode_offsets_unchecked(
        &mut self,
        lo_off: u32,
        hi_off: u32,
    ) -> Result<(), AriError> {
        let clow_base = self.clow;
        let clow_local = clow_base + lo_off;
        let chigh_local = clow_base + hi_off - 1;
        debug_assert!(self.ccode >= clow_local && self.ccode <= chigh_local);
        self.normalize(clow_local, chigh_local)
    }

    #[inline(always)]
    pub(crate) fn decode_binary(&mut self, counts0: u32, scale: u32) -> Result<u8, AriError> {
        debug_assert!(
            scale > 0
                && counts0 > 0
                && counts0 < scale
                && self.chigh >= self.clow
                && self.ccode >= self.clow
                && self.ccode <= self.chigh
        );
        let clow_base = self.clow;
        let cstep = self.recip.div_u32((self.chigh - clow_base) + 1, scale);
        if cstep == 0 {
            return Err(AriError::Corrupted);
        }
        let diff = self.ccode - clow_base;
        let scale_span = cstep * scale;
        if diff >= scale_span {
            return Err(AriError::Corrupted);
        }
        let split = cstep * counts0;
        let is_one = diff >= split;
        let bit = u8::from(is_one);
        let clow_local = clow_base + if is_one { split } else { 0 };
        let chigh_local = clow_base + if is_one { scale_span } else { split } - 1;
        self.normalize(clow_local, chigh_local)?;
        Ok(bit)
    }

    #[inline(always)]
    pub(crate) fn decode_binary_small(&mut self, counts0: u32, scale: u32) -> Result<u8, AriError> {
        debug_assert!(
            scale > 0
                && (scale as usize) < RECIP_LEN
                && counts0 > 0
                && counts0 < scale
                && self.chigh >= self.clow
                && self.ccode >= self.clow
                && self.ccode <= self.chigh
        );
        let clow_base = self.clow;
        let cstep = self.recip.div_u32_small((self.chigh - clow_base) + 1, scale);
        debug_assert!(cstep > 0);
        let diff = self.ccode - clow_base;
        let scale_span = cstep * scale;
        if diff >= scale_span {
            return Err(AriError::Corrupted);
        }
        let split = cstep * counts0;
        let is_one = diff >= split;
        let bit = u8::from(is_one);
        let clow_local = clow_base + if is_one { split } else { 0 };
        let chigh_local = clow_base + if is_one { scale_span } else { split } - 1;
        self.normalize(clow_local, chigh_local)?;
        Ok(bit)
    }
}

#[derive(Clone, Copy)]
struct SNode {
    counts_offset: u32,
    links_offset: u32,
    total_count: u32,
    max_count: u16,
    max_sym_or_nz: u16,
    nonzero_mask: u64,
}

impl Default for SNode {
    fn default() -> Self {
        Self {
            counts_offset: NONE,
            links_offset: NONE,
            total_count: 0,
            max_count: 0,
            max_sym_or_nz: 0,
            nonzero_mask: 0,
        }
    }
}

pub struct ModelS {
    max_symbol: usize,
    max_context: usize,
    max_order: usize,
    max_count: u16,
    use_bitmask: bool,
    flat_layout: bool,

    current_order: usize,
    sb0_count: usize,
    totals_end: usize,
    sb_mask: u64,

    totals_small: [u32; 66],
    totals_large: Vec<u32>,
    scoreboard: Vec<u8>,
    nodes: Vec<SNode>,
    counts_pool: Vec<u16>,
    links_pool: Vec<u32>,
    contexts: [u32; 8],
}

impl ModelS {
    pub fn new(max_s: i32, max_c: i32, max_o: i32, c_lim: i32) -> Result<Self, AriError> {
        if !(-1..=6).contains(&max_o)
            || max_s <= 0
            || max_s > 65535
            || max_c < 0
            || (max_o >= 1 && max_c == 0)
            || c_lim <= 1
            || c_lim > 65535
        {
            return Err(AriError::InvalidModelSConfig);
        }
        let max_order_i = max_o + 1;

        let max_symbol = max_s as usize;
        let max_context = max_c as usize;
        let max_order = max_order_i as usize;
        let max_count = c_lim as u16;
        let use_bitmask = max_symbol <= 64;
        let flat_layout = (max_order == 2 && max_context <= 256)
            || (max_order == 3 && max_context <= 16);

        let mut totals_large = Vec::new();
        let mut scoreboard = Vec::new();
        if !use_bitmask {
            totals_large
                .try_reserve_exact(max_symbol + 2)
                .map_err(|_| AriError::OutOfMemory)?;
            totals_large.resize(max_symbol + 2, 0);

            scoreboard
                .try_reserve_exact(max_symbol)
                .map_err(|_| AriError::OutOfMemory)?;
            scoreboard.resize(max_symbol, 0);
        }

        let flat_nodes = if flat_layout {
            if max_order == 2 {
                2 + max_context
            } else {
                2 + max_context + max_context * max_context
            }
        } else {
            64
        };
        let mut nodes = Vec::new();
        nodes
            .try_reserve(flat_nodes)
            .map_err(|_| AriError::OutOfMemory)?;

        let mut counts_pool = Vec::new();
        counts_pool
            .try_reserve(max_symbol.saturating_mul(16))
            .map_err(|_| AriError::OutOfMemory)?;

        let mut links_pool = Vec::new();
        if !flat_layout {
            links_pool
                .try_reserve(max_context.max(1).saturating_mul(16))
                .map_err(|_| AriError::OutOfMemory)?;
        }

        let mut m = Self {
            max_symbol,
            max_context,
            max_order,
            max_count,
            use_bitmask,
            flat_layout,
            current_order: max_order,
            sb0_count: max_symbol,
            totals_end: 1,
            sb_mask: 0,
            totals_small: [0; 66],
            totals_large,
            scoreboard,
            nodes,
            counts_pool,
            links_pool,
            contexts: [0; 8],
        };

        // Node 0: null table (uniform probability 1 for all symbols)
        let null_idx = m.alloc_node(false)?;
        let null_off = u32::try_from(m.counts_pool.len()).map_err(|_| AriError::OutOfMemory)?;
        m.counts_pool
            .try_reserve(max_symbol)
            .map_err(|_| AriError::OutOfMemory)?;
        m.counts_pool.resize(m.counts_pool.len() + max_symbol, 1);
        m.nodes[null_idx as usize].counts_offset = null_off;
        m.nodes[null_idx as usize].total_count = max_symbol as u32;
        m.nodes[null_idx as usize].max_count = 1;
        m.nodes[null_idx as usize].max_sym_or_nz = max_symbol as u16;
        m.nodes[null_idx as usize].nonzero_mask = if use_bitmask {
            u64::MAX >> (64 - max_symbol)
        } else {
            0
        };

        // Node 1: start table
        let start_idx = m.alloc_node(!flat_layout && max_context > 0)?;
        m.contexts[0] = null_idx;
        m.contexts[1] = start_idx;

        if flat_layout {
            m.nodes.resize(flat_nodes, SNode::default());
            m.contexts[2] = 2;
            if max_order == 3 {
                m.contexts[3] = (2 + max_context) as u32;
            }
        } else {
            for i in 2..=max_order {
                let created = m.alloc_node(i < max_order)?;
                m.contexts[i] = created;
                let parent_links = m.nodes[m.contexts[i - 1] as usize].links_offset as usize;
                m.links_pool[parent_links] = created;
            }
        }

        Ok(m)
    }

    #[inline(always)]
    fn totals_slice(&self) -> &[u32] {
        if self.use_bitmask {
            &self.totals_small[..=self.totals_end]
        } else {
            &self.totals_large[..=self.totals_end]
        }
    }

    fn alloc_node(&mut self, with_links: bool) -> Result<u32, AriError> {
        let idx = u32::try_from(self.nodes.len()).map_err(|_| AriError::OutOfMemory)?;
        if idx == NONE {
            return Err(AriError::OutOfMemory);
        }
        let mut node = SNode::default();
        if with_links && self.max_context > 0 {
            let off = u32::try_from(self.links_pool.len()).map_err(|_| AriError::OutOfMemory)?;
            if off == NONE {
                return Err(AriError::OutOfMemory);
            }
            self.links_pool
                .try_reserve(self.max_context)
                .map_err(|_| AriError::OutOfMemory)?;
            self.links_pool
                .resize(self.links_pool.len() + self.max_context, NONE);
            node.links_offset = off;
        }
        self.nodes.try_reserve(1).map_err(|_| AriError::OutOfMemory)?;
        self.nodes.push(node);
        Ok(idx)
    }

    #[cold]
    fn alloc_counts(&mut self, node_idx: usize) -> Result<(), AriError> {
        let off = u32::try_from(self.counts_pool.len()).map_err(|_| AriError::OutOfMemory)?;
        if off == NONE {
            return Err(AriError::OutOfMemory);
        }
        self.counts_pool
            .try_reserve(self.max_symbol)
            .map_err(|_| AriError::OutOfMemory)?;
        self.counts_pool
            .resize(self.counts_pool.len() + self.max_symbol, 0);
        self.nodes[node_idx].counts_offset = off;
        Ok(())
    }

    fn rescale_node(&mut self, node_idx: usize) {
        let node = &mut self.nodes[node_idx];
        if node.total_count == 0 {
            return;
        }
        let off = node.counts_offset as usize;
        if self.use_bitmask {
            let mut m = node.nonzero_mask;
            let mut new_total = 0u32;
            let mut new_mask = 0u64;
            let mut new_nz = 0u16;
            let counts = &mut self.counts_pool[off..off + self.max_symbol];
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let v = counts[i] >> 1;
                counts[i] = v;
                new_total += u32::from(v);
                let nz = u16::from(v != 0);
                new_mask |= u64::from(nz) << i;
                new_nz += nz;
            }
            node.total_count = new_total;
            node.nonzero_mask = new_mask;
            node.max_count >>= 1;
            node.max_sym_or_nz = new_nz;
        } else {
            let lst_symbol = node.max_sym_or_nz as usize;
            let counts = &mut self.counts_pool[off..off + lst_symbol];
            let mut new_total = 0u32;
            for c in counts.iter_mut() {
                let v = *c >> 1;
                *c = v;
                new_total += u32::from(v);
            }
            node.total_count = new_total;
            node.max_count >>= 1;
            let new_max_sym = counts
                .iter()
                .rposition(|&c| c > 0)
                .map_or(0, |idx| idx + 1);
            node.max_sym_or_nz = new_max_sym as u16;
        }
    }

    pub fn flush_model(&mut self) {
        for idx in 1..self.nodes.len() {
            self.rescale_node(idx);
        }
    }

    #[inline(always)]
    pub fn update_model(&mut self, symbol: i32) -> Result<(), AriError> {
        if symbol >= 0 {
            let sym = symbol as usize;
            if sym >= self.max_symbol {
                return Err(AriError::EncRange);
            }
            let start_order = if self.current_order < 1 {
                1
            } else {
                self.current_order
            };
            for local_order in start_order..=self.max_order {
                let node_idx = self.contexts[local_order] as usize;
                if self.nodes[node_idx].counts_offset == NONE {
                    self.alloc_counts(node_idx)?;
                }
                let off = self.nodes[node_idx].counts_offset as usize;
                let count = &mut self.counts_pool[off + sym];
                *count += 1;
                let updated = *count;
                let node = &mut self.nodes[node_idx];
                node.total_count += 1;
                if self.use_bitmask {
                    node.nonzero_mask |= 1u64 << sym;
                    if updated == 1 {
                        node.max_sym_or_nz += 1;
                    }
                } else {
                    let next_sym = (sym + 1) as u16;
                    if next_sym > node.max_sym_or_nz {
                        node.max_sym_or_nz = next_sym;
                    }
                }
                if updated > node.max_count {
                    node.max_count = updated;
                }
                if updated == self.max_count {
                    self.rescale_node(node_idx);
                }
            }
        }

        self.current_order = self.max_order;
        if self.use_bitmask {
            self.sb_mask = 0;
        } else {
            self.scoreboard.fill(0);
        }
        self.sb0_count = self.max_symbol;
        Ok(())
    }

    #[inline(always)]
    fn step_link(
        &mut self,
        parent_node: usize,
        sym: usize,
        with_links: bool,
    ) -> Result<u32, AriError> {
        let links = self.nodes[parent_node].links_offset as usize;
        let mut child = self.links_pool[links + sym];
        if child == NONE {
            child = self.alloc_node(with_links)?;
            self.links_pool[links + sym] = child;
        }
        Ok(child)
    }

    #[cold]
    #[inline(never)]
    fn shift_context_sparse(&mut self, cu: usize) -> Result<(), AriError> {
        let mut next = self.contexts;
        for i in (2..=self.max_order).rev() {
            let parent = self.contexts[i - 1] as usize;
            next[i] = self.step_link(parent, cu, i < self.max_order)?;
        }
        self.contexts = next;
        Ok(())
    }

    #[inline(always)]
    pub fn shift_context(&mut self, c: i32) -> Result<(), AriError> {
        if self.max_order < 2 || c < 0 {
            return Ok(());
        }
        let cu = c as usize;
        if cu >= self.max_context {
            return Err(AriError::Corrupted);
        }
        if self.flat_layout {
            if self.max_order == 2 {
                self.contexts[2] = (2 + cu) as u32;
            } else {
                let prev_c2 = (self.contexts[2] as usize) - 2;
                self.contexts[3] =
                    (2 + self.max_context + prev_c2 * self.max_context + cu) as u32;
                self.contexts[2] = (2 + cu) as u32;
            }
            return Ok(());
        }

        self.shift_context_sparse(cu)
    }

    #[inline(always)]
    pub fn select_context_2(&mut self, c1: i32, c2: i32) -> Result<(), AriError> {
        if self.max_order != 3
            || c1 < 0
            || (c1 as usize) >= self.max_context
            || c2 < 0
            || (c2 as usize) >= self.max_context
        {
            return Err(AriError::Corrupted);
        }
        let c1u = c1 as usize;
        let c2u = c2 as usize;
        if self.flat_layout {
            self.contexts[2] = (2 + c2u) as u32;
            self.contexts[3] = (2 + self.max_context + c1u * self.max_context + c2u) as u32;
            return Ok(());
        }
        let root = self.contexts[1] as usize;
        let n_c1 = self.step_link(root, c1u, true)?;
        self.contexts[3] = self.step_link(n_c1 as usize, c2u, false)?;
        self.contexts[2] = self.step_link(root, c2u, true)?;
        Ok(())
    }

    #[inline(always)]
    pub fn exclusion_mask(&self, c: i32) -> (u64, usize) {
        let start = c.saturating_add(1).max(0) as usize;
        if !self.use_bitmask || start >= self.max_symbol {
            return (0, self.max_symbol);
        }
        let valid_bits = u64::MAX >> (64 - self.max_symbol);
        (valid_bits & (u64::MAX << start), start)
    }

    #[inline(always)]
    pub fn set_exclusion_mask(&mut self, mask: u64, _sb0_count: usize) {
        if !self.use_bitmask {
            return;
        }
        let valid_bits = u64::MAX >> (64 - self.max_symbol);
        let masked = mask & valid_bits;
        self.sb_mask = masked;
        self.sb0_count = self.max_symbol - (masked.count_ones() as usize);
    }

    #[inline(always)]
    pub fn exclude_symbols(&mut self, c: i32) {
        let start = c.saturating_add(1).max(0) as usize;
        if start >= self.max_symbol {
            return;
        }

        if self.use_bitmask {
            let valid_bits = u64::MAX >> (64 - self.max_symbol);
            let range_mask = valid_bits & (u64::MAX << start);
            self.sb_mask |= range_mask;
            self.sb0_count = self.max_symbol - (self.sb_mask.count_ones() as usize);
        } else {
            for sb_entry in &mut self.scoreboard[start..self.max_symbol] {
                if *sb_entry == 0 {
                    *sb_entry = 1;
                    self.sb0_count -= 1;
                }
            }
        }
    }

    #[inline(always)]
    fn totalize_table(&mut self, node_idx: usize) -> Result<(), AriError> {
        let off = self.nodes[node_idx].counts_offset;
        if off == NONE {
            self.alloc_counts(node_idx)?;
            if self.use_bitmask {
                self.totals_small[0] = 1;
                self.totals_small[1] = 0;
            } else {
                self.totals_large[0] = 1;
                self.totals_large[1] = 0;
            }
            self.totals_end = 1;
            return Ok(());
        }

        let off = off as usize;
        let max_sym = if self.use_bitmask {
            let nz = self.nodes[node_idx].nonzero_mask;
            if nz == 0 {
                0
            } else {
                (64 - nz.leading_zeros()) as usize
            }
        } else {
            self.nodes[node_idx].max_sym_or_nz as usize
        };
        let node_max_count = self.nodes[node_idx].max_count;
        let local_symb = self.sb0_count;

        let end = max_sym + 1;
        self.totals_end = end;

        let counts = &self.counts_pool[off..off + max_sym];
        let mut curr_total = 0u32;

        if self.use_bitmask {
            self.totals_small[end] = 0;
            let tot = &mut self.totals_small[1..=max_sym];
            let mask = self.sb_mask;
            let mut new_nonzero = 0u64;
            if mask == 0 {
                for (i, (&c, t)) in counts.iter().zip(tot.iter_mut()).enumerate().rev() {
                    curr_total += u32::from(c);
                    new_nonzero |= u64::from(c != 0) << i;
                    *t = curr_total;
                }
            } else {
                for (i, (&c, t)) in counts.iter().zip(tot.iter_mut()).enumerate().rev() {
                    let allow = ((!mask >> i) & 1) as u32;
                    curr_total += u32::from(c) * allow;
                    new_nonzero |= u64::from(c != 0) << i;
                    *t = curr_total;
                }
            }
            self.sb_mask = mask | new_nonzero;
            self.sb0_count = self.max_symbol - (self.sb_mask.count_ones() as usize);
        } else {
            self.totals_large[end] = 0;
            let tot = &mut self.totals_large[1..=max_sym];
            let sb = &mut self.scoreboard[..max_sym];
            for ((&c, s), t) in counts.iter().zip(sb.iter_mut()).zip(tot.iter_mut()).rev() {
                if *s == 0 && c > 0 {
                    curr_total += u32::from(c);
                    *s = 1;
                    self.sb0_count -= 1;
                }
                *t = curr_total;
            }
        }

        let esc_prob = if local_symb == self.sb0_count {
            1u32
        } else if self.sb0_count == 0 {
            0u32
        } else {
            let num = (self.sb0_count as u32) * ((local_symb - self.sb0_count) as u32);
            let den = (local_symb as u32) * u32::from(node_max_count);
            if num < den {
                1u32
            } else {
                (num / den) + 1
            }
        };
        if self.use_bitmask {
            self.totals_small[0] = curr_total + esc_prob;
        } else {
            self.totals_large[0] = curr_total + esc_prob;
        }
        Ok(())
    }

    #[inline(always)]
    pub fn convert_int_to_symbol(&mut self, c: i32) -> Result<(bool, Symbol), AriError> {
        if c < 0 || (c as usize) >= self.max_symbol || self.current_order > self.max_order {
            return Err(AriError::EncRange);
        }

        let node_idx = self.contexts[self.current_order] as usize;
        self.totalize_table(node_idx)?;

        let cu = c as usize;
        let off = self.nodes[node_idx].counts_offset as usize;
        let tot = self.totals_slice();
        let scale = tot[0];

        if self.counts_pool[off + cu] > 0 {
            let low_count = tot[cu + 2];
            let high_count = tot[cu + 1];
            if high_count <= low_count {
                return Err(AriError::EncExcluded);
            }
            return Ok((
                false,
                Symbol {
                    low_count,
                    high_count,
                    scale,
                },
            ));
        }

        if self.current_order == 0 || tot[0] <= tot[1] {
            return Err(AriError::EncNullOrder);
        }
        let sym = Symbol {
            low_count: tot[1],
            high_count: tot[0],
            scale,
        };
        self.current_order -= 1;
        Ok((true, sym))
    }

    #[inline(always)]
    pub fn get_symbol_scale(&mut self) -> Result<u32, AriError> {
        if self.current_order > self.max_order {
            return Err(AriError::Corrupted);
        }
        let node_idx = self.contexts[self.current_order] as usize;
        self.totalize_table(node_idx)?;
        Ok(self.totals_slice()[0])
    }

    #[inline(always)]
    pub fn convert_symbol_to_int(
        &mut self,
        count: u32,
        scale: u32,
    ) -> Result<(DecodedSymbol, Symbol), AriError> {
        let tot = self.totals_slice();
        if tot[0] == 0 || scale != tot[0] || count >= tot[0] {
            return Err(AriError::Corrupted);
        }
        let c = if self.totals_end <= 16 {
            tot[1..self.totals_end]
                .iter()
                .position(|&t| count >= t)
                .map_or(self.totals_end, |p| p + 1)
        } else {
            tot[1..self.totals_end].partition_point(|&t| count < t) + 1
        };

        if c > self.totals_end || count < tot[c] || tot[c - 1] <= tot[c] {
            return Err(AriError::Corrupted);
        }

        let sym = Symbol {
            low_count: tot[c],
            high_count: tot[c - 1],
            scale,
        };

        if c == 1 {
            if self.current_order == 0 {
                return Err(AriError::Corrupted);
            }
            self.current_order -= 1;
            Ok((DecodedSymbol::Escape, sym))
        } else {
            Ok((DecodedSymbol::Symbol((c - 2) as u16), sym))
        }
    }

    #[inline(always)]
    fn calc_esc_prob(local_symb: usize, added: usize, node_max_count: u16) -> u32 {
        if added == 0 {
            1
        } else if added >= local_symb {
            0
        } else {
            let new_sb0 = (local_symb - added) as u32;
            let num = new_sb0 * (added as u32);
            let den = (local_symb as u32) * u32::from(node_max_count);
            if num < den {
                1
            } else {
                (num / den) + 1
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn encode_large(&mut self, enc: &mut ArithmeticEncoder, c: i32) -> Result<(), AriError> {
        let saved_order = self.current_order;
        let saved_sb0 = self.sb0_count;
        let saved_sb = (saved_sb0 != self.max_symbol).then(|| self.scoreboard.clone());
        let res = (|| -> Result<(), AriError> {
            loop {
                let (esc, sym) = self.convert_int_to_symbol(c)?;
                enc.encode(sym)?;
                if !esc {
                    break;
                }
            }
            self.update_model(c)
        })();
        if res.is_err() {
            self.current_order = saved_order;
            if let Some(sb) = saved_sb {
                self.scoreboard = sb;
                self.sb0_count = saved_sb0;
            } else {
                self.scoreboard.fill(0);
                self.sb0_count = self.max_symbol;
            }
        }
        res
    }

    #[inline(always)]
    fn update_hit_node(&mut self, node_idx: usize, off: usize, sym: usize) {
        let c_slot = &mut self.counts_pool[off + sym];
        let updated = *c_slot + 1;
        *c_slot = updated;
        let n = &mut self.nodes[node_idx];
        n.total_count += 1;
        if updated > n.max_count {
            n.max_count = updated;
        }
        if updated == self.max_count {
            self.rescale_node(node_idx);
        }
        self.sb_mask = 0;
        self.sb0_count = self.max_symbol;
    }

    #[inline]
    pub fn encode(&mut self, enc: &mut ArithmeticEncoder, c: i32) -> Result<(), AriError> {
        if !self.use_bitmask {
            return self.encode_large(enc, c);
        }
        if c < 0 || (c as usize) >= self.max_symbol || self.current_order > self.max_order {
            return Err(AriError::EncRange);
        }
        let saved_order = self.current_order;
        let saved_mask = self.sb_mask;
        let saved_sb0 = self.sb0_count;
        let cu = c as usize;
        let res = (|| -> Result<(), AriError> {
            loop {
                let node_idx = self.contexts[self.current_order] as usize;
                let node = self.nodes[node_idx];
                let node_nz = node.nonzero_mask;
                let mask = self.sb_mask;
                if ((node_nz >> cu) & 1) != 0 {
                    if ((mask >> cu) & 1) != 0 {
                        return Err(AriError::EncExcluded);
                    }
                    let off = node.counts_offset as usize;
                    let counts = &self.counts_pool[off..off + self.max_symbol];
                    let active_mask = node_nz & !mask;
                    let c_cnt = u32::from(counts[cu]);
                    let (added, curr_total, before) = if active_mask == node_nz {
                        let before = if cu == 0 {
                            0
                        } else {
                            let mut b = 0u32;
                            let mut m = active_mask & ((1u64 << cu) - 1);
                            while m != 0 {
                                let i = m.trailing_zeros() as usize;
                                m &= m - 1;
                                b += u32::from(counts[i]);
                            }
                            b
                        };
                        (usize::from(node.max_sym_or_nz), node.total_count, before)
                    } else {
                        let mut total = 0u32;
                        let mut before = 0u32;
                        let mut add = 0usize;
                        let mut m = active_mask;
                        while m != 0 {
                            let i = m.trailing_zeros() as usize;
                            m &= m - 1;
                            add += 1;
                            let v = u32::from(counts[i]);
                            total += v;
                            if i < cu {
                                before += v;
                            }
                        }
                        (add, total, before)
                    };
                    let esc_prob = Self::calc_esc_prob(self.sb0_count, added, node.max_count);
                    let high_count = curr_total - before;
                    let low_count = high_count - c_cnt;
                    enc.encode_unchecked(low_count, high_count, curr_total + esc_prob)?;
                    if self.current_order == self.max_order && node_idx != 0 {
                        self.update_hit_node(node_idx, off, cu);
                        return Ok(());
                    }
                    break;
                }
                if self.current_order == 0 {
                    return Err(AriError::EncNullOrder);
                }
                let active_mask = node_nz & !mask;
                if active_mask == 0 {
                    self.current_order -= 1;
                    continue;
                }
                let (added, curr_total) = if active_mask == node_nz {
                    (usize::from(node.max_sym_or_nz), node.total_count)
                } else {
                    let off = node.counts_offset as usize;
                    let counts = &self.counts_pool[off..off + self.max_symbol];
                    let mut total = 0u32;
                    let mut add = 0usize;
                    let mut m = active_mask;
                    while m != 0 {
                        let i = m.trailing_zeros() as usize;
                        m &= m - 1;
                        add += 1;
                        total += u32::from(counts[i]);
                    }
                    (add, total)
                };
                let esc_prob = Self::calc_esc_prob(self.sb0_count, added, node.max_count);
                if esc_prob == 0 {
                    return Err(AriError::EncNullOrder);
                }
                enc.encode_unchecked(curr_total, curr_total + esc_prob, curr_total + esc_prob)?;
                self.sb_mask = mask | node_nz;
                self.sb0_count -= added;
                self.current_order -= 1;
            }
            self.update_model(c)
        })();
        if res.is_err() {
            self.current_order = saved_order;
            self.sb_mask = saved_mask;
            self.sb0_count = saved_sb0;
        }
        res
    }

    #[cold]
    #[inline(never)]
    fn decode_large(&mut self, dec: &mut ArithmeticDecoder<'_>) -> Result<u16, AriError> {
        let saved_order = self.current_order;
        let saved_sb0 = self.sb0_count;
        let saved_sb = (saved_sb0 != self.max_symbol).then(|| self.scoreboard.clone());
        let res = (|| -> Result<u16, AriError> {
            let decoded = loop {
                if self.current_order > self.max_order {
                    return Err(AriError::Corrupted);
                }
                let node_idx = self.contexts[self.current_order] as usize;
                self.totalize_table(node_idx)?;
                let tot = self.totals_slice();
                let scale = tot[0];
                let (cstep, diff) = dec.prepare_step(scale)?;

                let c = if self.totals_end <= 16 {
                    tot[1..self.totals_end]
                        .iter()
                        .position(|&t| diff >= cstep * t)
                        .map_or(self.totals_end, |p| p + 1)
                } else {
                    tot[1..self.totals_end].partition_point(|&t| diff < cstep * t) + 1
                };

                if c > self.totals_end || diff < cstep * tot[c] || tot[c - 1] <= tot[c] {
                    return Err(AriError::Corrupted);
                }

                let lo_off = cstep * tot[c];
                let hi_off = cstep * tot[c - 1];
                dec.finish_decode_offsets(lo_off, hi_off)?;

                if c == 1 {
                    if self.current_order == 0 {
                        return Err(AriError::Corrupted);
                    }
                    self.current_order -= 1;
                } else {
                    break (c - 2) as u16;
                }
            };
            self.update_model(i32::from(decoded))?;
            Ok(decoded)
        })();
        if res.is_err() {
            self.current_order = saved_order;
            if let Some(sb) = saved_sb {
                self.scoreboard = sb;
                self.sb0_count = saved_sb0;
            } else {
                self.scoreboard.fill(0);
                self.sb0_count = self.max_symbol;
            }
        }
        res
    }

    #[inline]
    pub fn decode(&mut self, dec: &mut ArithmeticDecoder<'_>) -> Result<u16, AriError> {
        if !self.use_bitmask {
            return self.decode_large(dec);
        }
        let saved_order = self.current_order;
        let saved_mask = self.sb_mask;
        let saved_sb0 = self.sb0_count;
        let res = (|| -> Result<u16, AriError> {
            let decoded = loop {
                if self.current_order > self.max_order {
                    return Err(AriError::Corrupted);
                }
                let node_idx = self.contexts[self.current_order] as usize;
                let node = self.nodes[node_idx];
                let node_nz = node.nonzero_mask;
                let mask = self.sb_mask;
                let active_mask = node_nz & !mask;
                if active_mask == 0 {
                    if self.current_order == 0 {
                        return Err(AriError::Corrupted);
                    }
                    self.current_order -= 1;
                    continue;
                }
                let off = node.counts_offset as usize;
                let counts = &self.counts_pool[off..off + self.max_symbol];
                let (added, curr_total) = if active_mask == node_nz {
                    (usize::from(node.max_sym_or_nz), node.total_count)
                } else {
                    let mut total = 0u32;
                    let mut add = 0usize;
                    let mut m = active_mask;
                    while m != 0 {
                        let i = m.trailing_zeros() as usize;
                        m &= m - 1;
                        add += 1;
                        total += u32::from(counts[i]);
                    }
                    (add, total)
                };
                let esc_prob = Self::calc_esc_prob(self.sb0_count, added, node.max_count);
                let scale = curr_total + esc_prob;
                let (cstep, diff) = dec.prepare_step(scale)?;
                let total_off = cstep * curr_total;
                if diff >= total_off {
                    dec.finish_decode_offsets_unchecked(total_off, cstep * scale)?;
                    if self.current_order == 0 {
                        return Err(AriError::Corrupted);
                    }
                    self.sb_mask = mask | node_nz;
                    self.sb0_count -= added;
                    self.current_order -= 1;
                } else {
                    let mut hi = total_off;
                    let mut m = active_mask;
                    if (m & 1) != 0 {
                        let lo0 = hi - cstep * u32::from(counts[0]);
                        if diff >= lo0 {
                            dec.finish_decode_offsets_unchecked(lo0, hi)?;
                            if self.current_order == self.max_order && node_idx != 0 {
                                self.update_hit_node(node_idx, off, 0);
                                return Ok(0);
                            }
                            break 0;
                        }
                        hi = lo0;
                        m &= !1;
                    }
                    let mut sym_u = 0usize;
                    let mut lo_off = 0u32;
                    let mut hi_off = hi;
                    while m != 0 {
                        let i = m.trailing_zeros() as usize;
                        m &= m - 1;
                        let lo = hi - cstep * u32::from(counts[i]);
                        if diff >= lo {
                            sym_u = i;
                            lo_off = lo;
                            hi_off = hi;
                            break;
                        }
                        hi = lo;
                    }
                    dec.finish_decode_offsets_unchecked(lo_off, hi_off)?;
                    if self.current_order == self.max_order && node_idx != 0 {
                        self.update_hit_node(node_idx, off, sym_u);
                        return Ok(sym_u as u16);
                    }
                    break sym_u as u16;
                }
            };
            self.update_model(i32::from(decoded))?;
            Ok(decoded)
        })();
        if res.is_err() {
            self.current_order = saved_order;
            self.sb_mask = saved_mask;
            self.sb0_count = saved_sb0;
        }
        res
    }
}

#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct FlatSNode {
    counts: [u8; 16],
    total_count: u16,
    nonzero_mask: u16,
    max_count: u8,
    nonzero_count: u8,
}

impl FlatSNode {
    const ZERO: Self = Self {
        counts: [0; 16],
        total_count: 0,
        nonzero_mask: 0,
        max_count: 0,
        nonzero_count: 0,
    };

    #[cold]
    #[inline(never)]
    fn rescale(&mut self) {
        let mut m = self.nonzero_mask;
        let mut new_total = 0u16;
        let mut new_mask = 0u16;
        let mut new_nz = 0u8;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            let v = self.counts[i & 15] >> 1;
            self.counts[i & 15] = v;
            new_total += u16::from(v);
            let nz = u8::from(v != 0);
            new_mask |= u16::from(nz) << i;
            new_nz += nz;
        }
        self.total_count = new_total;
        self.nonzero_mask = new_mask;
        self.max_count >>= 1;
        self.nonzero_count = new_nz;
    }

    #[inline(always)]
    fn increment_existing(&mut self, sym: usize, max_count_limit: u8) {
        debug_assert!((self.nonzero_mask & (1u16 << (sym & 15))) != 0);
        let c = &mut self.counts[sym & 15];
        debug_assert!(*c < max_count_limit);
        let updated = *c + 1;
        *c = updated;
        self.total_count += 1;
        self.max_count = self.max_count.max(updated);
        if updated == max_count_limit {
            self.rescale();
        }
    }

    #[inline(always)]
    fn increment(&mut self, sym: usize, max_count_limit: u8) {
        let c = &mut self.counts[sym & 15];
        debug_assert!(*c < max_count_limit);
        let updated = *c + 1;
        *c = updated;
        self.total_count += 1;
        if updated == 1 {
            self.nonzero_mask |= 1u16 << (sym & 15);
            self.nonzero_count += 1;
        }
        self.max_count = self.max_count.max(updated);
        if updated == max_count_limit {
            self.rescale();
        }
    }
}

#[cold]
#[inline(never)]
fn calc_esc_prob_cold(local_symb: usize, added: usize, node_max_count: u16) -> u32 {
    ModelS::calc_esc_prob(local_symb, added, node_max_count)
}

#[inline(always)]
fn calc_esc_prob_flat(local_symb: usize, added: usize, node_max_count: u8) -> u32 {
    debug_assert!(added > 0 && added <= local_symb && local_symb <= 16);
    if local_symb == added {
        0
    } else if node_max_count >= 5 {
        1
    } else {
        calc_esc_prob_cold(local_symb, added, u16::from(node_max_count))
    }
}

pub struct FlatModelS2 {
    max_symbol: usize,
    max_context: usize,
    ctx_shift: u32,
    max_count: u8,
    null_node: FlatSNode,
    order1_root: FlatSNode,
    nodes_order1: Vec<FlatSNode>,
    nodes_order2: Vec<FlatSNode>,
}

impl FlatModelS2 {
    pub fn new(max_s: i32, max_c: i32, c_lim: i32) -> Result<Self, AriError> {
        if !(1..=16).contains(&max_s) || !(1..=64).contains(&max_c) || !(2..=255).contains(&c_lim)
        {
            return Err(AriError::InvalidModelSConfig);
        }
        let max_symbol = max_s as usize;
        let max_context = max_c as usize;
        let ctx_shift = max_context.next_power_of_two().trailing_zeros();
        let order2_len = 1usize << (2 * ctx_shift);

        let mut nodes_order1 = Vec::new();
        nodes_order1
            .try_reserve_exact(max_context)
            .map_err(|_| AriError::OutOfMemory)?;
        nodes_order1.resize(max_context, FlatSNode::ZERO);

        let mut nodes_order2 = Vec::new();
        nodes_order2
            .try_reserve_exact(order2_len)
            .map_err(|_| AriError::OutOfMemory)?;
        nodes_order2.resize(order2_len, FlatSNode::ZERO);

        let mut null_node = FlatSNode::ZERO;
        null_node.counts[..max_symbol].fill(1);
        null_node.total_count = max_symbol as u16;
        null_node.nonzero_mask = ((1u32 << max_symbol) - 1) as u16;
        null_node.max_count = 1;
        null_node.nonzero_count = max_symbol as u8;

        Ok(Self {
            max_symbol,
            max_context,
            ctx_shift,
            max_count: c_lim as u8,
            null_node,
            order1_root: FlatSNode::ZERO,
            nodes_order1,
            nodes_order2,
        })
    }

    #[inline(always)]
    pub fn exclusion_mask(&self, c: i32) -> (u16, usize) {
        let start = c.saturating_add(1).max(0) as usize;
        if start >= self.max_symbol {
            return (0, self.max_symbol);
        }
        let valid = ((1u32 << self.max_symbol) - 1) as u16;
        (valid & (u16::MAX << start), start)
    }

    #[cold]
    #[inline(never)]
    fn encode_ctx2_excluded(
        &mut self,
        enc: &mut ArithmeticEncoder,
        idx3: usize,
        excl_mask: u16,
        excl_sb0: usize,
        cu: usize,
    ) -> Result<(), AriError> {
        let node = &mut self.nodes_order2[idx3];
        let active_mask = node.nonzero_mask & !excl_mask;
        let c_cnt = u32::from(node.counts[cu & 15]);
        let mut total = 0u32;
        let mut before = 0u32;
        let mut added = 0usize;
        let mut m = active_mask;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            added += 1;
            let v = u32::from(node.counts[i & 15]);
            total += v;
            if i < cu {
                before += v;
            }
        }
        let esc_prob = ModelS::calc_esc_prob(excl_sb0, added, u16::from(node.max_count));
        let high_count = total - before;
        let low_count = high_count - c_cnt;
        enc.encode_unchecked_small(low_count, high_count, total + esc_prob)?;
        node.increment_existing(cu, self.max_count);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn encode_ctx2_fallback(
        &mut self,
        enc: &mut ArithmeticEncoder,
        c2u: usize,
        idx3: usize,
        excl_mask: u16,
        excl_sb0: usize,
        cu: usize,
    ) -> Result<(), AriError> {
        let mut mask = excl_mask;
        let mut sb0 = excl_sb0;
        {
            let node = self.nodes_order2[idx3];
            let node_nz = node.nonzero_mask;
            let active_mask = node_nz & !mask;
            if active_mask != 0 {
                let (added, curr_total) = if active_mask == node_nz {
                    (usize::from(node.nonzero_count), u32::from(node.total_count))
                } else {
                    let mut total = 0u32;
                    let mut add = 0usize;
                    let mut m = active_mask;
                    while m != 0 {
                        let i = m.trailing_zeros() as usize;
                        m &= m - 1;
                        add += 1;
                        total += u32::from(node.counts[i & 15]);
                    }
                    (add, total)
                };
                let esc_prob = ModelS::calc_esc_prob(sb0, added, u16::from(node.max_count));
                if esc_prob == 0 {
                    return Err(AriError::EncNullOrder);
                }
                enc.encode_unchecked_small(curr_total, curr_total + esc_prob, curr_total + esc_prob)?;
                mask |= node_nz;
                sb0 -= added;
            }
        }

        let mut hit_order = 0usize;
        for (order, node) in [
            (2usize, self.nodes_order1[c2u]),
            (1usize, self.order1_root),
            (0usize, self.null_node),
        ] {
            let node_nz = node.nonzero_mask;
            if ((node_nz >> cu) & 1) != 0 {
                if ((mask >> cu) & 1) != 0 {
                    return Err(AriError::EncExcluded);
                }
                let active_mask = node_nz & !mask;
                let c_cnt = u32::from(node.counts[cu & 15]);
                let (added, curr_total, before) = if active_mask == node_nz {
                    let before = if cu == 0 {
                        0
                    } else {
                        let mut b = 0u32;
                        let mut m = active_mask & ((1u16 << cu) - 1);
                        while m != 0 {
                            let i = m.trailing_zeros() as usize;
                            m &= m - 1;
                            b += u32::from(node.counts[i & 15]);
                        }
                        b
                    };
                    (
                        usize::from(node.nonzero_count),
                        u32::from(node.total_count),
                        before,
                    )
                } else {
                    let mut total = 0u32;
                    let mut before = 0u32;
                    let mut add = 0usize;
                    let mut m = active_mask;
                    while m != 0 {
                        let i = m.trailing_zeros() as usize;
                        m &= m - 1;
                        add += 1;
                        let v = u32::from(node.counts[i & 15]);
                        total += v;
                        if i < cu {
                            before += v;
                        }
                    }
                    (add, total, before)
                };
                let esc_prob = ModelS::calc_esc_prob(sb0, added, u16::from(node.max_count));
                let high_count = curr_total - before;
                let low_count = high_count - c_cnt;
                enc.encode_unchecked_small(low_count, high_count, curr_total + esc_prob)?;
                hit_order = order;
                break;
            }
            if order == 0 {
                return Err(AriError::EncNullOrder);
            }
            let active_mask = node_nz & !mask;
            if active_mask == 0 {
                continue;
            }
            let (added, curr_total) = if active_mask == node_nz {
                (usize::from(node.nonzero_count), u32::from(node.total_count))
            } else {
                let mut total = 0u32;
                let mut add = 0usize;
                let mut m = active_mask;
                while m != 0 {
                    let i = m.trailing_zeros() as usize;
                    m &= m - 1;
                    add += 1;
                    total += u32::from(node.counts[i & 15]);
                }
                (add, total)
            };
            let esc_prob = ModelS::calc_esc_prob(sb0, added, u16::from(node.max_count));
            if esc_prob == 0 {
                return Err(AriError::EncNullOrder);
            }
            enc.encode_unchecked_small(curr_total, curr_total + esc_prob, curr_total + esc_prob)?;
            mask |= node_nz;
            sb0 -= added;
        }

        if hit_order <= 1 {
            self.order1_root.increment(cu, self.max_count);
        }
        self.nodes_order1[c2u].increment(cu, self.max_count);
        self.nodes_order2[idx3].increment(cu, self.max_count);
        Ok(())
    }

    #[inline]
    pub fn encode_ctx2(
        &mut self,
        enc: &mut ArithmeticEncoder,
        c1: i32,
        c2: i32,
        excl_mask: u16,
        excl_sb0: usize,
        c: i32,
    ) -> Result<(), AriError> {
        let valid = ((1u32 << self.max_symbol) - 1) as u16;
        if (excl_mask & !valid) != 0
            || excl_sb0 == 0
            || excl_sb0 != self.max_symbol - (excl_mask.count_ones() as usize)
        {
            return Err(AriError::Corrupted);
        }
        self.encode_ctx2_fast(enc, c1, c2, excl_mask, excl_sb0, c)
    }

    #[inline(never)]
    pub(crate) fn encode_ctx2_fast(
        &mut self,
        enc: &mut ArithmeticEncoder,
        c1: i32,
        c2: i32,
        excl_mask: u16,
        excl_sb0: usize,
        c: i32,
    ) -> Result<(), AriError> {
        let valid = ((1u32 << self.max_symbol) - 1) as u16;
        debug_assert!(
            (excl_mask & !valid) == 0
                && excl_sb0 > 0
                && excl_sb0 == self.max_symbol - (excl_mask.count_ones() as usize)
        );
        let mc = self.max_context as u32;
        if ((c1 as u32) >= mc) | ((c2 as u32) >= mc) {
            return Err(AriError::Corrupted);
        }
        if (c as u32) >= (self.max_symbol as u32) {
            return Err(AriError::EncRange);
        }
        let cu = c as usize;
        let c1u = c1 as usize;
        let c2u = c2 as usize;
        let idx3 = (c1u << self.ctx_shift) | c2u;
        let Some(node) = self.nodes_order2.get_mut(idx3) else {
            return Err(AriError::Corrupted);
        };
        let node_nz = node.nonzero_mask;
        if ((node_nz >> cu) & 1) != 0 {
            if ((excl_mask >> cu) & 1) != 0 {
                return Err(AriError::EncExcluded);
            }
            if (node_nz & excl_mask) != 0 {
                return self.encode_ctx2_excluded(enc, idx3, excl_mask, excl_sb0, cu);
            }
            let curr_total = u32::from(node.total_count);
            let before = if cu <= 7 {
                let lo = u64::from_le_bytes([
                    node.counts[0],
                    node.counts[1],
                    node.counts[2],
                    node.counts[3],
                    node.counts[4],
                    node.counts[5],
                    node.counts[6],
                    node.counts[7],
                ]);
                let l = lo & ((1u64 << (cu << 3)) - 1);
                let s = (l & 0x00FF_00FF_00FF_00FF) + ((l >> 8) & 0x00FF_00FF_00FF_00FF);
                (s.wrapping_mul(0x0001_0001_0001_0001) >> 48) as u32
            } else {
                let mut sum = 0u32;
                for &v in &node.counts[..cu.min(16)] {
                    sum += u32::from(v);
                }
                sum
            };
            let esc_prob =
                calc_esc_prob_flat(excl_sb0, usize::from(node.nonzero_count), node.max_count);
            let high_count = curr_total - before;
            let low_count = high_count - u32::from(node.counts[cu & 15]);
            enc.encode_unchecked_small(low_count, high_count, curr_total + esc_prob)?;
            node.increment_existing(cu, self.max_count);
            return Ok(());
        }
        self.encode_ctx2_fallback(enc, c2u, idx3, excl_mask, excl_sb0, cu)
    }

    #[cold]
    #[inline(never)]
    fn decode_ctx2_excluded(
        &mut self,
        dec: &mut ArithmeticDecoder<'_>,
        c2u: usize,
        idx3: usize,
        excl_mask: u16,
        excl_sb0: usize,
    ) -> Result<u16, AriError> {
        let (node_nz, active_mask, node_max_count, added, curr_total) = {
            let node = &self.nodes_order2[idx3];
            let node_nz = node.nonzero_mask;
            let active_mask = node_nz & !excl_mask;
            let mut total = 0u32;
            let mut add = 0usize;
            let mut m = active_mask;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                add += 1;
                total += u32::from(node.counts[i & 15]);
            }
            (node_nz, active_mask, node.max_count, add, total)
        };
        let esc_prob = ModelS::calc_esc_prob(excl_sb0, added, u16::from(node_max_count));
        let scale = curr_total + esc_prob;
        let (cstep, diff) = dec.prepare_step_small(scale)?;
        let total_off = cstep * curr_total;
        if diff >= total_off {
            dec.finish_decode_offsets_unchecked(total_off, cstep * scale)?;
            return self.decode_ctx2_fallback(
                dec,
                c2u,
                idx3,
                excl_mask | node_nz,
                excl_sb0 - added,
            );
        }

        let node = &mut self.nodes_order2[idx3];
        let mut hi = total_off;
        let mut m = active_mask;
        let mut sym_u = 0usize;
        let mut lo_off = 0u32;
        let mut hi_off = hi;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            let lo = hi - cstep * u32::from(node.counts[i & 15]);
            if diff >= lo {
                sym_u = i;
                lo_off = lo;
                hi_off = hi;
                break;
            }
            hi = lo;
        }
        dec.finish_decode_offsets_unchecked(lo_off, hi_off)?;
        node.increment_existing(sym_u, self.max_count);
        Ok(sym_u as u16)
    }

    #[cold]
    #[inline(never)]
    fn decode_ctx2_fallback(
        &mut self,
        dec: &mut ArithmeticDecoder<'_>,
        c2u: usize,
        idx3: usize,
        mut mask: u16,
        mut sb0: usize,
    ) -> Result<u16, AriError> {
        let mut hit_order = 0usize;
        let mut decoded = 0u16;
        for (order, node) in [
            (2usize, self.nodes_order1[c2u]),
            (1usize, self.order1_root),
            (0usize, self.null_node),
        ] {
            let node_nz = node.nonzero_mask;
            let active_mask = node_nz & !mask;
            if active_mask == 0 {
                if order == 0 {
                    return Err(AriError::Corrupted);
                }
                continue;
            }
            let (added, curr_total) = if active_mask == node_nz {
                (usize::from(node.nonzero_count), u32::from(node.total_count))
            } else {
                let mut total = 0u32;
                let mut add = 0usize;
                let mut m = active_mask;
                while m != 0 {
                    let i = m.trailing_zeros() as usize;
                    m &= m - 1;
                    add += 1;
                    total += u32::from(node.counts[i & 15]);
                }
                (add, total)
            };
            let esc_prob = ModelS::calc_esc_prob(sb0, added, u16::from(node.max_count));
            let scale = curr_total + esc_prob;
            let (cstep, diff) = dec.prepare_step_small(scale)?;
            let total_off = cstep * curr_total;
            if diff >= total_off {
                dec.finish_decode_offsets_unchecked(total_off, cstep * scale)?;
                if order == 0 {
                    return Err(AriError::Corrupted);
                }
                mask |= node_nz;
                sb0 -= added;
            } else {
                let mut hi = total_off;
                let mut m = active_mask;
                let mut sym_u = 0usize;
                let mut lo_off = 0u32;
                let mut hi_off = hi;
                while m != 0 {
                    let i = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let lo = hi - cstep * u32::from(node.counts[i & 15]);
                    if diff >= lo {
                        sym_u = i;
                        lo_off = lo;
                        hi_off = hi;
                        break;
                    }
                    hi = lo;
                }
                dec.finish_decode_offsets_unchecked(lo_off, hi_off)?;
                hit_order = order;
                decoded = sym_u as u16;
                break;
            }
        }

        let sym_u = usize::from(decoded);
        if hit_order <= 1 {
            self.order1_root.increment(sym_u, self.max_count);
        }
        self.nodes_order1[c2u].increment(sym_u, self.max_count);
        self.nodes_order2[idx3].increment(sym_u, self.max_count);
        Ok(decoded)
    }

    #[inline]
    pub fn decode_ctx2(
        &mut self,
        dec: &mut ArithmeticDecoder<'_>,
        c1: i32,
        c2: i32,
        excl_mask: u16,
        excl_sb0: usize,
    ) -> Result<u16, AriError> {
        let valid = ((1u32 << self.max_symbol) - 1) as u16;
        if (excl_mask & !valid) != 0
            || excl_sb0 == 0
            || excl_sb0 != self.max_symbol - (excl_mask.count_ones() as usize)
        {
            return Err(AriError::Corrupted);
        }
        self.decode_ctx2_fast(dec, c1, c2, excl_mask, excl_sb0)
    }

    #[inline(never)]
    pub(crate) fn decode_ctx2_fast(
        &mut self,
        dec: &mut ArithmeticDecoder<'_>,
        c1: i32,
        c2: i32,
        excl_mask: u16,
        excl_sb0: usize,
    ) -> Result<u16, AriError> {
        let valid = ((1u32 << self.max_symbol) - 1) as u16;
        debug_assert!(
            (excl_mask & !valid) == 0
                && excl_sb0 > 0
                && excl_sb0 == self.max_symbol - (excl_mask.count_ones() as usize)
        );
        let mc = self.max_context as u32;
        if ((c1 as u32) >= mc) | ((c2 as u32) >= mc) {
            return Err(AriError::Corrupted);
        }
        let c1u = c1 as usize;
        let c2u = c2 as usize;
        let idx3 = (c1u << self.ctx_shift) | c2u;
        let Some(node) = self.nodes_order2.get_mut(idx3) else {
            return Err(AriError::Corrupted);
        };
        let node_nz = node.nonzero_mask;
        let active_mask = node_nz & !excl_mask;
        if active_mask == 0 {
            return self.decode_ctx2_fallback(dec, c2u, idx3, excl_mask, excl_sb0);
        }
        if (node_nz & excl_mask) != 0 {
            return self.decode_ctx2_excluded(dec, c2u, idx3, excl_mask, excl_sb0);
        }
        let added = usize::from(node.nonzero_count);
        let curr_total = u32::from(node.total_count);
        let esc_prob = calc_esc_prob_flat(excl_sb0, added, node.max_count);
        let scale = curr_total + esc_prob;
        let (cstep, diff) = dec.prepare_step_small(scale)?;
        let total_off = cstep * curr_total;
        if diff >= total_off {
            dec.finish_decode_offsets_unchecked(total_off, cstep * scale)?;
            return self.decode_ctx2_fallback(
                dec,
                c2u,
                idx3,
                excl_mask | node_nz,
                excl_sb0 - added,
            );
        }

        let d = total_off - diff;
        let p1 = u32::from(node.counts[0]);
        let p2 = p1 + u32::from(node.counts[1]);
        let p3 = p2 + u32::from(node.counts[2]);
        let p4 = p3 + u32::from(node.counts[3]);
        let cp4 = cstep * p4;
        let (sym_u, lo_off, hi_off) = if d <= cp4 {
            let cp1 = cstep * p1;
            let cp2 = cstep * p2;
            let cp3 = cstep * p3;
            let b1 = cp1 < d;
            let b2 = cp2 < d;
            let b3 = cp3 < d;
            let s = usize::from(b1) + usize::from(b2) + usize::from(b3);
            let mut hi_cp = 0u32;
            let mut lo_cp = cp1;
            if b1 {
                hi_cp = cp1;
                lo_cp = cp2;
            }
            if b2 {
                hi_cp = cp2;
                lo_cp = cp3;
            }
            if b3 {
                hi_cp = cp3;
                lo_cp = cp4;
            }
            (s, total_off - lo_cp, total_off - hi_cp)
        } else {
            let mut bp = p4;
            let mut sym = 4usize;
            for (off, &cnt) in node.counts[4..15].iter().enumerate() {
                let next_p = bp + u32::from(cnt);
                if d <= cstep * next_p {
                    sym = 4 + off;
                    break;
                }
                bp = next_p;
                sym = 5 + off;
            }
            let hi = total_off - cstep * bp;
            let lo = hi - cstep * u32::from(node.counts[sym & 15]);
            (sym, lo, hi)
        };
        dec.finish_decode_offsets_unchecked(lo_off, hi_off)?;
        node.increment_existing(sym_u, self.max_count);
        Ok(sym_u as u16)
    }

    pub fn flush_model(&mut self) {
        if self.order1_root.total_count != 0 {
            self.order1_root.rescale();
        }
        for node in &mut self.nodes_order1 {
            if node.total_count != 0 {
                node.rescale();
            }
        }
        for node in &mut self.nodes_order2 {
            if node.total_count != 0 {
                node.rescale();
            }
        }
    }
}

#[derive(Clone, Copy)]
struct FlatBNode {
    counts: [u16; 2],
}

impl FlatBNode {
    const ZERO: Self = Self { counts: [0, 0] };
    const INIT: Self = Self { counts: [1, 1] };

    #[inline(always)]
    fn scale(self) -> u32 {
        u32::from(self.counts[0]) + u32::from(self.counts[1])
    }

    #[inline(always)]
    fn rescale(&mut self) {
        self.counts[0] = (self.counts[0] >> 1).max(1);
        self.counts[1] = (self.counts[1] >> 1).max(1);
    }

    #[cold]
    #[inline(never)]
    fn rescale_cold(&mut self) {
        self.rescale();
    }

    #[inline(always)]
    fn update_and_rescale(&mut self, bit: u8, max_count: u16) {
        let idx = usize::from(bit != 0);
        let updated = self.counts[idx] + 1;
        self.counts[idx] = updated;
        if updated >= max_count {
            self.rescale_cold();
        }
    }

    #[inline(always)]
    fn update_and_rescale_01(&mut self, bit: u8, max_count: u16) {
        debug_assert!(bit <= 1);
        let idx = usize::from(bit & 1);
        let updated = self.counts[idx] + 1;
        self.counts[idx] = updated;
        if updated >= max_count {
            self.rescale_cold();
        }
    }
}

pub struct FlatModelB0 {
    node: FlatBNode,
    max_count: u16,
}

impl FlatModelB0 {
    #[inline]
    pub fn new(c_lim: i32) -> Result<Self, AriError> {
        if c_lim <= 1 || c_lim > 2047 {
            return Err(AriError::InvalidModelBConfig);
        }
        Ok(Self {
            node: FlatBNode::INIT,
            max_count: c_lim as u16,
        })
    }

    #[inline]
    pub fn encode(&mut self, enc: &mut ArithmeticEncoder, bit: u8) -> Result<(), AriError> {
        enc.encode_binary_small(u32::from(self.node.counts[0]), self.node.scale(), bit)?;
        self.node.update_and_rescale(bit, self.max_count);
        Ok(())
    }

    #[inline]
    pub fn decode(&mut self, dec: &mut ArithmeticDecoder<'_>) -> Result<u8, AriError> {
        let bit = dec.decode_binary_small(u32::from(self.node.counts[0]), self.node.scale())?;
        self.node.update_and_rescale_01(bit, self.max_count);
        Ok(bit)
    }

    #[inline]
    pub fn flush_model(&mut self) {
        self.node.rescale();
    }
}

pub struct FlatModelB1<const N: usize> {
    nodes: [FlatBNode; N],
    max_count: u16,
}

impl<const N: usize> FlatModelB1<N> {
    #[inline]
    pub fn new(c_lim: i32) -> Result<Self, AriError> {
        if c_lim <= 1 || c_lim > 2047 || N == 0 {
            return Err(AriError::InvalidModelBConfig);
        }
        Ok(Self {
            nodes: [FlatBNode::INIT; N],
            max_count: c_lim as u16,
        })
    }

    #[inline]
    pub fn encode_ctx(
        &mut self,
        enc: &mut ArithmeticEncoder,
        ctx: i32,
        bit: u8,
    ) -> Result<(), AriError> {
        if (ctx as u32) >= (N as u32) {
            return Err(AriError::Corrupted);
        }
        let node = &mut self.nodes[ctx as usize];
        enc.encode_binary_small(u32::from(node.counts[0]), node.scale(), bit)?;
        node.update_and_rescale(bit, self.max_count);
        Ok(())
    }

    #[inline]
    pub fn decode_ctx(
        &mut self,
        dec: &mut ArithmeticDecoder<'_>,
        ctx: i32,
    ) -> Result<u8, AriError> {
        if (ctx as u32) >= (N as u32) {
            return Err(AriError::Corrupted);
        }
        let node = &mut self.nodes[ctx as usize];
        let bit = dec.decode_binary_small(u32::from(node.counts[0]), node.scale())?;
        node.update_and_rescale_01(bit, self.max_count);
        Ok(bit)
    }

    pub fn flush_model(&mut self) {
        for node in &mut self.nodes {
            node.rescale();
        }
    }
}

pub struct FlatModelB2 {
    nodes: Vec<FlatBNode>,
    max_count: u16,
}

impl FlatModelB2 {
    pub fn new(dim0: usize, c_lim: i32) -> Result<Self, AriError> {
        const MAX_DIM0: usize = 65_536;
        if dim0 == 0 || dim0 > MAX_DIM0 || c_lim <= 1 || c_lim > 2047 {
            return Err(AriError::InvalidModelBConfig);
        }
        let total = dim0.checked_mul(16).ok_or(AriError::OutOfMemory)?;
        let mut nodes = Vec::new();
        nodes
            .try_reserve_exact(total)
            .map_err(|_| AriError::OutOfMemory)?;
        nodes.resize(total, FlatBNode::INIT);
        Ok(Self {
            nodes,
            max_count: c_lim as u16,
        })
    }

    #[inline]
    pub fn encode_ctx(
        &mut self,
        enc: &mut ArithmeticEncoder,
        c0: i32,
        c1: i32,
        bit: u8,
    ) -> Result<(), AriError> {
        let dim0 = (self.nodes.len() >> 4) as u32;
        if ((c0 as u32) >= dim0) | ((c1 as u32) >= 16) {
            return Err(AriError::Corrupted);
        }
        let idx = ((c0 as usize) << 4) | (c1 as usize);
        let Some(node) = self.nodes.get_mut(idx) else {
            return Err(AriError::Corrupted);
        };
        enc.encode_binary_small(u32::from(node.counts[0]), node.scale(), bit)?;
        node.update_and_rescale(bit, self.max_count);
        Ok(())
    }

    #[inline]
    pub fn decode_ctx(
        &mut self,
        dec: &mut ArithmeticDecoder<'_>,
        c0: i32,
        c1: i32,
    ) -> Result<u8, AriError> {
        let dim0 = (self.nodes.len() >> 4) as u32;
        if ((c0 as u32) >= dim0) | ((c1 as u32) >= 16) {
            return Err(AriError::Corrupted);
        }
        let idx = ((c0 as usize) << 4) | (c1 as usize);
        let Some(node) = self.nodes.get_mut(idx) else {
            return Err(AriError::Corrupted);
        };
        let bit = dec.decode_binary_small(u32::from(node.counts[0]), node.scale())?;
        node.update_and_rescale_01(bit, self.max_count);
        Ok(bit)
    }

    pub fn flush_model(&mut self) {
        for node in &mut self.nodes {
            node.rescale();
        }
    }
}

pub struct FlatModelB3 {
    nodes: Vec<FlatBNode>,
    dirty: Vec<u32>,
    dim_mask: usize,
    dim_bits: u32,
    max_count: u16,
}

impl FlatModelB3 {
    pub fn new(dim_bits: u32, c_lim: i32) -> Result<Self, AriError> {
        if dim_bits > 6 || !(2..=2047).contains(&c_lim) {
            return Err(AriError::InvalidModelBConfig);
        }
        let total = 1usize << (2 * dim_bits + 4);
        let mut nodes = Vec::new();
        nodes
            .try_reserve_exact(total)
            .map_err(|_| AriError::OutOfMemory)?;
        nodes.resize(total, FlatBNode::ZERO);
        Ok(Self {
            nodes,
            dirty: Vec::new(),
            dim_mask: (1usize << dim_bits) - 1,
            dim_bits,
            max_count: c_lim as u16,
        })
    }

    #[cold]
    #[inline(never)]
    fn init_node(&mut self, idx: usize) -> Result<(), AriError> {
        self.dirty.try_reserve(1).map_err(|_| AriError::OutOfMemory)?;
        self.dirty.push(idx as u32);
        self.nodes[idx] = FlatBNode::INIT;
        Ok(())
    }

    #[inline(never)]
    pub fn encode_ctx3(
        &mut self,
        enc: &mut ArithmeticEncoder,
        c1: i32,
        c2: i32,
        c3: i32,
        bit: u8,
    ) -> Result<(), AriError> {
        let dm = self.dim_mask as u32;
        if ((c1 as u32) > dm) | ((c2 as u32) > dm) | ((c3 as u32) >= 16) {
            return Err(AriError::Corrupted);
        }
        let idx = ((((c1 as usize) << self.dim_bits) | (c2 as usize)) << 4) | (c3 as usize);
        if self.nodes[idx].counts[0] == 0 {
            self.init_node(idx)?;
        }
        let node = &mut self.nodes[idx];
        enc.encode_binary_small(u32::from(node.counts[0]), node.scale(), bit)?;
        node.update_and_rescale(bit, self.max_count);
        Ok(())
    }

    #[inline(never)]
    pub fn decode_ctx3(
        &mut self,
        dec: &mut ArithmeticDecoder<'_>,
        c1: i32,
        c2: i32,
        c3: i32,
    ) -> Result<u8, AriError> {
        let dm = self.dim_mask as u32;
        if ((c1 as u32) > dm) | ((c2 as u32) > dm) | ((c3 as u32) >= 16) {
            return Err(AriError::Corrupted);
        }
        let idx = ((((c1 as usize) << self.dim_bits) | (c2 as usize)) << 4) | (c3 as usize);
        if self.nodes[idx].counts[0] == 0 {
            self.init_node(idx)?;
        }
        let node = &mut self.nodes[idx];
        let bit = dec.decode_binary_small(u32::from(node.counts[0]), node.scale())?;
        node.update_and_rescale_01(bit, self.max_count);
        Ok(bit)
    }

    pub fn flush_model(&mut self) {
        for &idx in &self.dirty {
            self.nodes[idx as usize].rescale();
        }
    }
}

#[derive(Clone, Copy)]
struct BNode {
    links_offset: u32,
    scale: u32,
    counts0: u16,
    counts1: u16,
}

impl Default for BNode {
    fn default() -> Self {
        Self {
            links_offset: NONE,
            scale: 0,
            counts0: 0,
            counts1: 0,
        }
    }
}

impl BNode {
    #[inline(always)]
    fn check_counts(&mut self) {
        if self.scale == 0 {
            self.counts0 = 1;
            self.counts1 = 1;
            self.scale = 2;
        }
    }

    #[inline(always)]
    fn rescale(&mut self) {
        if self.scale != 0 {
            self.counts0 = (self.counts0 >> 1).max(1);
            self.counts1 = (self.counts1 >> 1).max(1);
            self.scale = u32::from(self.counts0) + u32::from(self.counts1);
        }
    }
}

pub struct ModelB {
    max_context: usize,
    max_order: usize,
    max_count: u16,
    leaf_link_width: usize,
    nodes: Vec<BNode>,
    links_pool: Vec<u32>,
    contexts: [u32; 8],
}

impl ModelB {
    pub fn new(
        max_c: i32,
        max_o: i32,
        c_lim: i32,
        max_c_leaf: i32,
    ) -> Result<Self, AriError> {
        if !(-1..=6).contains(&max_o)
            || max_c < 0
            || (max_o >= 1 && max_c == 0)
            || c_lim <= 1
            || c_lim > 65535
        {
            return Err(AriError::InvalidModelBConfig);
        }
        let max_order_i = max_o + 1;

        let max_context = max_c as usize;
        let max_order = max_order_i as usize;
        let max_count = c_lim as u16;
        let leaf_link_width = if max_c_leaf > 0 && max_c_leaf < max_c {
            max_c_leaf as usize
        } else {
            max_context
        };

        let mut nodes = Vec::new();
        nodes.try_reserve(64).map_err(|_| AriError::OutOfMemory)?;

        let mut links_pool = Vec::new();
        links_pool
            .try_reserve(max_context.max(1).saturating_mul(8))
            .map_err(|_| AriError::OutOfMemory)?;

        let mut m = Self {
            max_context,
            max_order,
            max_count,
            leaf_link_width,
            nodes,
            links_pool,
            contexts: [0; 8],
        };

        // Node 0: null table
        let null_idx = m.alloc_node_sized(0)?;
        m.nodes[null_idx as usize].counts0 = 1;
        m.nodes[null_idx as usize].counts1 = 1;
        m.nodes[null_idx as usize].scale = 2;

        // Node 1: start table
        let root_width = if max_order == 2 {
            leaf_link_width
        } else if max_order > 1 {
            max_context
        } else {
            0
        };
        let start_idx = m.alloc_node_sized(root_width)?;
        m.contexts[0] = null_idx;
        m.contexts[1] = start_idx;

        for i in 2..=max_order {
            let child_width = if i < max_order {
                if i + 1 == max_order {
                    leaf_link_width
                } else {
                    max_context
                }
            } else {
                0
            };
            let created = m.alloc_node_sized(child_width)?;
            m.contexts[i] = created;
            let parent_links = m.nodes[m.contexts[i - 1] as usize].links_offset;
            if parent_links != NONE {
                m.links_pool[parent_links as usize] = created;
            }
        }

        Ok(m)
    }

    fn alloc_node_sized(&mut self, link_width: usize) -> Result<u32, AriError> {
        let idx = u32::try_from(self.nodes.len()).map_err(|_| AriError::OutOfMemory)?;
        if idx == NONE {
            return Err(AriError::OutOfMemory);
        }
        let mut node = BNode::default();
        if link_width > 0 {
            let off = u32::try_from(self.links_pool.len()).map_err(|_| AriError::OutOfMemory)?;
            if off == NONE {
                return Err(AriError::OutOfMemory);
            }
            self.links_pool
                .try_reserve(link_width)
                .map_err(|_| AriError::OutOfMemory)?;
            self.links_pool
                .resize(self.links_pool.len() + link_width, NONE);
            node.links_offset = off;
        }
        self.nodes.try_reserve(1).map_err(|_| AriError::OutOfMemory)?;
        self.nodes.push(node);
        Ok(idx)
    }

    pub fn flush_model(&mut self) {
        for node in self.nodes.iter_mut().skip(1) {
            node.rescale();
        }
    }

    #[inline(always)]
    pub fn shift_context(&mut self, c: i32) -> Result<(), AriError> {
        if self.max_order < 2 || c < 0 {
            return Ok(());
        }
        let cu = c as usize;
        if cu >= self.max_context {
            return Err(AriError::Corrupted);
        }

        let mut next = self.contexts;
        for i in (2..=self.max_order).rev() {
            let req_width = if i == self.max_order {
                self.leaf_link_width
            } else {
                self.max_context
            };
            if cu >= req_width {
                return Err(AriError::Corrupted);
            }
            let parent_links = self.nodes[self.contexts[i - 1] as usize].links_offset as usize;
            let mut child = self.links_pool[parent_links + cu];
            if child == NONE {
                let child_width = if i < self.max_order {
                    if i + 1 == self.max_order {
                        self.leaf_link_width
                    } else {
                        self.max_context
                    }
                } else {
                    0
                };
                child = self.alloc_node_sized(child_width)?;
                self.links_pool[parent_links + cu] = child;
            }
            next[i] = child;
        }
        self.contexts = next;
        Ok(())
    }

    #[inline(always)]
    fn step_link(
        &mut self,
        parent_node: usize,
        sym: usize,
        child_width: usize,
    ) -> Result<u32, AriError> {
        let links = self.nodes[parent_node].links_offset as usize;
        let mut child = self.links_pool[links + sym];
        if child == NONE {
            child = self.alloc_node_sized(child_width)?;
            self.links_pool[links + sym] = child;
        }
        Ok(child)
    }

    #[inline(always)]
    pub fn select_context_3(&mut self, c1: i32, c2: i32, c3: i32) -> Result<(), AriError> {
        if self.max_order != 4
            || c1 < 0
            || (c1 as usize) >= self.max_context
            || c2 < 0
            || (c2 as usize) >= self.max_context
            || c3 < 0
            || (c3 as usize) >= self.leaf_link_width
        {
            return Err(AriError::Corrupted);
        }
        let n2 = self.step_link(self.contexts[1] as usize, c1 as usize, self.max_context)?;
        let n3 = self.step_link(n2 as usize, c2 as usize, self.leaf_link_width)?;
        self.contexts[4] = self.step_link(n3 as usize, c3 as usize, 0)?;
        Ok(())
    }

    #[inline(always)]
    pub fn encode(&mut self, enc: &mut ArithmeticEncoder, bit: i32) -> Result<(), AriError> {
        let ctx_idx = self.contexts[self.max_order & 7] as usize;
        let node = &mut self.nodes[ctx_idx];
        node.check_counts();
        enc.encode_binary(u32::from(node.counts0), node.scale, u8::from(bit != 0))?;
        if bit >= 0 {
            let updated = if bit == 0 {
                node.counts0 += 1;
                node.counts0
            } else {
                node.counts1 += 1;
                node.counts1
            };
            node.scale += 1;
            if updated >= self.max_count {
                node.rescale();
            }
        }
        Ok(())
    }

    #[inline(always)]
    pub fn decode(&mut self, dec: &mut ArithmeticDecoder<'_>) -> Result<u8, AriError> {
        let ctx_idx = self.contexts[self.max_order & 7] as usize;
        let node = &mut self.nodes[ctx_idx];
        node.check_counts();
        let bit = dec.decode_binary(u32::from(node.counts0), node.scale)?;
        let updated = if bit == 0 {
            node.counts0 += 1;
            node.counts0
        } else {
            node.counts1 += 1;
            node.counts1
        };
        node.scale += 1;
        if updated >= self.max_count {
            node.rescale();
        }
        Ok(bit)
    }
}

#[inline]
pub fn encode_equiprobable_bit(enc: &mut ArithmeticEncoder, bit: u8) -> Result<(), AriError> {
    let clow_base = enc.clow;
    let cstep = ((enc.chigh - clow_base) + 1) >> 1;
    if cstep == 0 {
        return Err(AriError::ScaleExceedsRange);
    }
    let (clow_local, chigh_local) = if bit == 0 {
        (clow_base, clow_base + cstep - 1)
    } else {
        (clow_base + cstep, clow_base + (cstep << 1) - 1)
    };
    enc.normalize(clow_local, chigh_local)
}

#[inline(never)]
pub fn decode_equiprobable_bit(dec: &mut ArithmeticDecoder<'_>) -> Result<u8, AriError> {
    dec.cstep = 0;
    dec.cscale = 0;
    let clow_base = dec.clow;
    if dec.chigh < clow_base || dec.ccode < clow_base || dec.ccode > dec.chigh {
        return Err(AriError::Corrupted);
    }
    let cstep = ((dec.chigh - clow_base) + 1) >> 1;
    if cstep == 0 {
        return Err(AriError::Corrupted);
    }
    let diff = dec.ccode - clow_base;
    let scale_span = cstep << 1;
    if diff >= scale_span {
        return Err(AriError::Corrupted);
    }
    let (bit, clow_local, chigh_local) = if diff < cstep {
        (0u8, clow_base, clow_base + cstep - 1)
    } else {
        (1u8, clow_base + cstep, clow_base + scale_span - 1)
    };
    dec.normalize(clow_local, chigh_local)?;
    Ok(bit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitwriter_run_length_packing_and_rem8_edges() {
        let mut abw = ArithmeticBitWriter::new();
        abw.write_bit::<1>().unwrap();
        abw.write_n_zero_bits(19).unwrap();
        abw.write_n_one_bits(13).unwrap();
        abw.pad().unwrap();
        assert_eq!(abw.into_data(), vec![0x80, 0x00, 0x0F, 0xFF, 0x80]);

        // Test curr_bit == 0 + n >= 8 and n < 8 (regression for C++ u8 << 8 shift bug)
        let mut abw2 = ArithmeticBitWriter::new();
        abw2.write_n_one_bits(8).unwrap(); // curr_bit becomes 0 after emitting 0xFF
        abw2.write_n_zero_bits(8).unwrap(); // curr_bit == 0, n == 8
        abw2.write_n_zero_bits(3).unwrap(); // curr_bit == 0, n < 8
        abw2.write_n_one_bits(5).unwrap(); // finishes byte: 00011111 = 0x1F
        abw2.write_n_one_bits(15).unwrap(); // curr_bit == 0, n >= 8
        abw2.write_n_zero_bits(0).unwrap();
        abw2.write_n_one_bits(0).unwrap();
        abw2.pad().unwrap();
        assert_eq!(abw2.into_data(), vec![0xFF, 0x00, 0x1F, 0xFF, 0xFE]);
    }

    #[test]
    fn model_s_multi_order_exclusions_rescaling_roundtrip() {
        let mut seq = Vec::with_capacity(1500);
        for i in 0..1500 {
            seq.push(if i % 17 == 0 { i % 15 } else { i % 4 });
        }

        let mut enc = ArithmeticEncoder::new();
        let mut mod_s = ModelS::new(16, 8, 2, 32).unwrap();
        let mut prev1 = 0;
        let mut prev2 = 0;
        for &v in &seq {
            mod_s.shift_context(prev1 & 7).unwrap();
            mod_s.shift_context(prev2 & 7).unwrap();
            mod_s.exclude_symbols(14);
            mod_s.encode(&mut enc, v).unwrap();
            if v == 11 {
                mod_s.flush_model();
            }
            prev2 = prev1;
            prev1 = v;
        }
        let data = enc.finalize().unwrap();

        let mut dec = ArithmeticDecoder::new(&data).unwrap();
        let mut mod_d = ModelS::new(16, 8, 2, 32).unwrap();
        prev1 = 0;
        prev2 = 0;
        for &expected in &seq {
            mod_d.shift_context(prev1 & 7).unwrap();
            mod_d.shift_context(prev2 & 7).unwrap();
            mod_d.exclude_symbols(14);
            let got = i32::from(mod_d.decode(&mut dec).unwrap());
            assert_eq!(got, expected);
            if got == 11 {
                mod_d.flush_model();
            }
            prev2 = prev1;
            prev1 = got;
        }
    }

    #[test]
    fn model_b_binary_context_roundtrip() {
        let bits: Vec<i32> = (0..2000)
            .map(|i| if (i * 29 + (i >> 3)) % 7 == 0 { 1 } else { 0 })
            .collect();

        let mut enc = ArithmeticEncoder::new();
        let mut mb = ModelB::new(16, 2, 64, -1).unwrap();
        for (i, &b) in bits.iter().enumerate() {
            mb.shift_context((i & 15) as i32).unwrap();
            mb.shift_context(((i >> 2) & 15) as i32).unwrap();
            mb.encode(&mut enc, b).unwrap();
            if i == 999 {
                mb.flush_model();
            }
        }
        let data = enc.finalize().unwrap();

        let mut dec = ArithmeticDecoder::new(&data).unwrap();
        let mut md = ModelB::new(16, 2, 64, -1).unwrap();
        for (i, &expected) in bits.iter().enumerate() {
            md.shift_context((i & 15) as i32).unwrap();
            md.shift_context(((i >> 2) & 15) as i32).unwrap();
            let got = i32::from(md.decode(&mut dec).unwrap());
            assert_eq!(got, expected);
            if i == 999 {
                md.flush_model();
            }
        }
    }

    #[test]
    fn rejects_oob_shifts_and_invalid_configs() {
        let mut ms = ModelS::new(8, 4, 1, 256).unwrap();
        assert!(ms.shift_context(4).is_err());
        assert!(ms.shift_context(-1).is_ok());

        let mut mb = ModelB::new(4, 1, 256, -1).unwrap();
        assert!(mb.shift_context(4).is_err());
        assert!(mb.shift_context(-1).is_ok());

        let raw = [0u8; 4];
        let mut dec = ArithmeticDecoder::new(&raw).unwrap();
        assert!(dec.decode_count(0).is_err());

        assert!(ModelS::new(0, 1, 0, 255).is_err());
        assert!(ModelS::new(8, 0, 1, 255).is_err());
        assert!(ModelS::new(8, 1, -2, 255).is_err());
        assert!(ModelS::new(8, 1, 7, 255).is_err());
        assert!(ModelS::new(8, 1, 0, 1).is_err());
        assert!(ModelB::new(-1, 0, 255, -1).is_err());
        assert!(ModelB::new(0, 1, 255, -1).is_err());
        assert!(ModelB::new(4, -2, 255, -1).is_err());
        assert!(ModelB::new(4, 7, 255, -1).is_err());
        assert!(ModelB::new(4, 0, 1, -1).is_err());

        // 0-byte input constructs cleanly, then E3 or E1/E2 terminates cleanly
        let empty = [];
        let mut dec0 = ArithmeticDecoder::new(&empty).unwrap();
        assert!(dec0.decode_count(4).is_ok());
    }

    #[test]
    fn large_alphabet_model_s_and_large_stream() {
        const COUNT: usize = 90000;
        let data: Vec<i32> = (0..COUNT)
            .map(|i| {
                let mod_bound = if (i & 63) == 0 { 256 } else { 257 };
                ((i * 131 + (i >> 5)) % mod_bound) as i32
            })
            .collect();

        let mut enc = ArithmeticEncoder::new();
        let mut ms = ModelS::new(257, 4, 1, 255).unwrap();
        for (i, &v) in data.iter().enumerate() {
            ms.shift_context((i & 3) as i32).unwrap();
            if (i & 63) == 0 {
                ms.exclude_symbols(255);
            }
            ms.encode(&mut enc, v).unwrap();
        }
        let bytes = enc.finalize().unwrap();
        assert!(bytes.len() > 65536);

        let mut dec = ArithmeticDecoder::new(&bytes).unwrap();
        let mut md = ModelS::new(257, 4, 1, 255).unwrap();
        for (i, &expected) in data.iter().enumerate() {
            md.shift_context((i & 3) as i32).unwrap();
            if (i & 63) == 0 {
                md.exclude_symbols(255);
            }
            assert_eq!(i32::from(md.decode(&mut dec).unwrap()), expected);
        }
    }

    #[test]
    fn e3_underflow_implicit_eof_zeros_and_spin_guard() {
        // 1200 straddle + stay_high -> single 0x80 byte
        let straddle = Symbol {
            low_count: 1,
            high_count: 3,
            scale: 4,
        };
        let stay_high = Symbol {
            low_count: 3,
            high_count: 7,
            scale: 8,
        };

        let mut enc = ArithmeticEncoder::new();
        for _ in 0..1200 {
            enc.encode(straddle).unwrap();
        }
        enc.encode(stay_high).unwrap();
        let bytes = enc.finalize().unwrap();
        assert_eq!(bytes, vec![0x80]);

        let mut dec = ArithmeticDecoder::new(&bytes).unwrap();
        for _ in 0..1200 {
            let cnt = dec.decode_count(4).unwrap();
            assert!((1..3).contains(&cnt));
            dec.decode(straddle).unwrap();
        }
        let end_cnt = dec.decode_count(8).unwrap();
        assert!((3..7).contains(&end_cnt));
        dec.decode(stay_high).unwrap();

        // > 3072 true E3 underflow bits with stay_high (tests kImplicitEofZeroBits!)
        let mut enc2 = ArithmeticEncoder::new();
        for _ in 0..5200 {
            enc2.encode(straddle).unwrap();
        }
        enc2.encode(stay_high).unwrap();
        let bytes2 = enc2.finalize().unwrap();
        assert_eq!(bytes2.len(), 267);
        assert_eq!(bytes2[0], 0x80);
        assert!(bytes2[1..].iter().all(|&b| b == 0));

        let mut dec2 = ArithmeticDecoder::new(&bytes2).unwrap();
        for _ in 0..5200 {
            let cnt = dec2.decode_count(4).unwrap();
            assert!((1..3).contains(&cnt));
            dec2.decode(straddle).unwrap();
        }
        let end_cnt2 = dec2.decode_count(8).unwrap();
        assert!((3..7).contains(&end_cnt2));
        dec2.decode(stay_high).unwrap();

        // Exact boundary 3072 vs 3080
        let mut enc_3072 = ArithmeticEncoder::new();
        for _ in 0..3072 {
            enc_3072.encode(straddle).unwrap();
        }
        enc_3072.encode(stay_high).unwrap();
        assert_eq!(enc_3072.finalize().unwrap().len(), 1);

        let mut enc_3080 = ArithmeticEncoder::new();
        for _ in 0..3080 {
            enc_3080.encode(straddle).unwrap();
        }
        enc_3080.encode(stay_high).unwrap();
        assert_eq!(enc_3080.finalize().unwrap().len(), 2);

        // Finalize with clow < 0.25 and nrbits > 0
        let drop_low = Symbol {
            low_count: 1,
            high_count: 5,
            scale: 8,
        };
        let mut enc_low = ArithmeticEncoder::new();
        for _ in 0..500 {
            enc_low.encode(straddle).unwrap();
        }
        enc_low.encode(drop_low).unwrap();
        let bytes_low = enc_low.finalize().unwrap();
        let mut dec_low = ArithmeticDecoder::new(&bytes_low).unwrap();
        for _ in 0..500 {
            let cnt = dec_low.decode_count(4).unwrap();
            assert!((1..3).contains(&cnt));
            dec_low.decode(straddle).unwrap();
        }
        let end_low = dec_low.decode_count(8).unwrap();
        assert!((1..5).contains(&end_low));
        dec_low.decode(drop_low).unwrap();

        // Truncated E1/E2 spin terminates rapidly
        let truncated = [0u8; 4];
        let mut dec_spin = ArithmeticDecoder::new(&truncated).unwrap();
        let skewed = Symbol {
            low_count: 0,
            high_count: 254,
            scale: 255,
        };
        let mut iters = 0;
        let mut err = false;
        while iters < 200_000 {
            if dec_spin.decode_count(255).is_err() || dec_spin.decode(skewed).is_err() {
                err = true;
                break;
            }
            iters += 1;
        }
        assert!(err);
        assert!(iters < 50_000);

        // 512-byte EOF cap via E3 loop
        let single_80 = [0x80u8];
        let mut dec_e3cap = ArithmeticDecoder::new(&single_80).unwrap();
        let mut e3_iters = 0;
        let mut hit_cap = false;
        while e3_iters < 10_000 {
            match dec_e3cap.decode_count(4).and_then(|_| dec_e3cap.decode(straddle)) {
                Ok(()) => e3_iters += 1,
                Err(_) => {
                    hit_cap = true;
                    break;
                }
            }
        }
        assert!(hit_cap);
        assert!(e3_iters > 3000 && e3_iters < 5000);
    }

    #[test]
    fn decoder_k31_shift_and_select_context_3() {
        // Decoder k == 31 shift boundary (cstep == 1, high - low == 1, scale == CODER_MAXSCALE)
        let narrow = Symbol {
            low_count: 123_456_789,
            high_count: 123_456_790,
            scale: CODER_MAXSCALE,
        };
        let mut enc_k31 = ArithmeticEncoder::new();
        enc_k31.encode(narrow).unwrap();
        enc_k31.encode(Symbol {
            low_count: 1,
            high_count: 2,
            scale: 3,
        })
        .unwrap();
        let bytes_k31 = enc_k31.finalize().unwrap();
        let mut dec_k31 = ArithmeticDecoder::new(&bytes_k31).unwrap();
        assert_eq!(dec_k31.decode_count(CODER_MAXSCALE).unwrap(), 123_456_789);
        dec_k31.decode(narrow).unwrap();
        assert_eq!(dec_k31.decode_count(3).unwrap(), 1);

        // select_context_3 matches shift_context bit-for-bit
        const STEPS: usize = 4000;
        let mut enc_legacy = ArithmeticEncoder::new();
        let mut mod_old = ModelB::new(1024, 3, 255, -1).unwrap();
        for i in 0..STEPS {
            let c1 = (i * 73) & 1023;
            let c2 = (i * 197 + 11) & 1023;
            let c3 = 1 + (i % 10);
            let bit = i32::from((i * 31 + c1 + c3) % 5 == 0);
            mod_old.shift_context(c1 as i32).unwrap();
            mod_old.shift_context(c2 as i32).unwrap();
            mod_old.shift_context(c3 as i32).unwrap();
            mod_old.encode(&mut enc_legacy, bit).unwrap();
        }
        let legacy_bytes = enc_legacy.finalize().unwrap();

        let mut enc_fast = ArithmeticEncoder::new();
        let mut mod_new = ModelB::new(1024, 3, 255, 16).unwrap();
        for i in 0..STEPS {
            let c1 = (i * 73) & 1023;
            let c2 = (i * 197 + 11) & 1023;
            let c3 = 1 + (i % 10);
            let bit = i32::from((i * 31 + c1 + c3) % 5 == 0);
            mod_new
                .select_context_3(c1 as i32, c2 as i32, c3 as i32)
                .unwrap();
            mod_new.encode(&mut enc_fast, bit).unwrap();
        }
        let fast_bytes = enc_fast.finalize().unwrap();
        assert_eq!(fast_bytes, legacy_bytes);
        assert!(ModelB::new(1024, 3, 255, 16)
            .unwrap()
            .select_context_3(0, 0, 16)
            .is_err());

        let mut dec = ArithmeticDecoder::new(&fast_bytes).unwrap();
        let mut mod_dec = ModelB::new(1024, 3, 255, 16).unwrap();
        for i in 0..STEPS {
            let c1 = (i * 73) & 1023;
            let c2 = (i * 197 + 11) & 1023;
            let c3 = 1 + (i % 10);
            let bit = ((i * 31 + c1 + c3) % 5 == 0) as u8;
            mod_dec
                .select_context_3(c1 as i32, c2 as i32, c3 as i32)
                .unwrap();
            assert_eq!(mod_dec.decode(&mut dec).unwrap(), bit);
        }

        // Leaf rescaling (>2048 updates)
        let mut enc_r = ArithmeticEncoder::new();
        let mut mod_r = ModelB::new(4, 3, 255, 4).unwrap();
        for i in 0..2600 {
            mod_r.select_context_3(1, 2, 3).unwrap();
            mod_r.encode(&mut enc_r, i & 1).unwrap();
        }
        let r_bytes = enc_r.finalize().unwrap();
        let mut dec_r = ArithmeticDecoder::new(&r_bytes).unwrap();
        let mut mod_dr = ModelB::new(4, 3, 255, 4).unwrap();
        for i in 0..2600 {
            mod_dr.select_context_3(1, 2, 3).unwrap();
            assert_eq!(i32::from(mod_dr.decode(&mut dec_r).unwrap()), i & 1);
        }
    }

    #[test]
    fn max_symbol_64_bitmask_parity_and_order_edge_cases() {
        // Verify bitmask (64) and scoreboard (65) produce identical bytes on 0..64 symbols,
        // and totals_end 16 vs 17 boundary.
        let mut enc64 = ArithmeticEncoder::new();
        let mut m64 = ModelS::new(64, 64, 1, 255).unwrap();
        let mut enc65 = ArithmeticEncoder::new();
        let mut m65 = ModelS::new(65, 64, 1, 255).unwrap();
        for i in 0..500 {
            let sym = (i * 19) % 64;
            let c = (i * 7) % 64;
            m64.shift_context(c).unwrap();
            m65.shift_context(c).unwrap();
            if i % 5 == 0 {
                m64.exclude_symbols(63);
                m65.exclude_symbols(63);
            } else if i % 7 == 0 {
                m64.exclude_symbols(30);
                m65.exclude_symbols(30);
            }
            let s_val = if i % 7 == 0 { sym % 31 } else { sym };
            m64.encode(&mut enc64, s_val).unwrap();
            m65.encode(&mut enc65, s_val).unwrap();
        }
        // Note: initial sb0_count differs (64 vs 65) on esc_prob, so check independent decode for both
        // and test exclude_symbols(-1, 0, 63, 64) safety on max_symbol == 64.
        let b64 = enc64.finalize().unwrap();
        let b65 = enc65.finalize().unwrap();
        let mut d64 = ArithmeticDecoder::new(&b64).unwrap();
        let mut md64 = ModelS::new(64, 64, 1, 255).unwrap();
        let mut d65 = ArithmeticDecoder::new(&b65).unwrap();
        let mut md65 = ModelS::new(65, 64, 1, 255).unwrap();
        for i in 0..500 {
            let sym = (i * 19) % 64;
            let c = (i * 7) % 64;
            md64.shift_context(c).unwrap();
            md65.shift_context(c).unwrap();
            if i % 5 == 0 {
                md64.exclude_symbols(63);
                md65.exclude_symbols(63);
            } else if i % 7 == 0 {
                md64.exclude_symbols(30);
                md65.exclude_symbols(30);
            }
            let expected = (if i % 7 == 0 { sym % 31 } else { sym }) as u16;
            assert_eq!(md64.decode(&mut d64).unwrap(), expected);
            assert_eq!(md65.decode(&mut d65).unwrap(), expected);
        }

        // max_symbol == 64 exclude_symbols boundaries
        let mut mx = ModelS::new(64, 64, 1, 255).unwrap();
        let mut enc_mx = ArithmeticEncoder::new();
        mx.exclude_symbols(64);
        mx.exclude_symbols(63);
        mx.exclude_symbols(0);
        assert!(mx.encode(&mut enc_mx, 1).is_err()); // excluded symbol after escaping to null order

        let mut mx0 = ModelS::new(64, 1, -1, 255).unwrap();
        mx0.exclude_symbols(-1);
        assert!(mx0.convert_int_to_symbol(0).is_err()); // all symbols excluded at null order

        // totals_end 16 vs 17 boundary round-trip
        let mut enc_t = ArithmeticEncoder::new();
        let mut mt = ModelS::new(17, 1, 0, 255).unwrap();
        for sym in 0..17 {
            mt.encode(&mut enc_t, sym).unwrap();
        }
        let bt = enc_t.finalize().unwrap();
        let mut dec_t = ArithmeticDecoder::new(&bt).unwrap();
        let mut mtd = ModelS::new(17, 1, 0, 255).unwrap();
        for sym in 0..17 {
            assert_eq!(mtd.decode(&mut dec_t).unwrap(), sym as u16);
        }

        // ModelB max_o == -1 vs max_o == 0, plus flush_model skips Node 0
        let mut eb = ArithmeticEncoder::new();
        let mut mb_neg1 = ModelB::new(1, -1, 255, -1).unwrap();
        let mut mb_0 = ModelB::new(1, 0, 255, -1).unwrap();
        for i in 0..10 {
            mb_neg1.encode(&mut eb, i & 1).unwrap();
            mb_0.encode(&mut eb, (i >> 1) & 1).unwrap();
            if i == 5 {
                mb_neg1.flush_model();
                mb_0.flush_model();
            }
        }
        let ebb = eb.finalize().unwrap();
        let mut db = ArithmeticDecoder::new(&ebb).unwrap();
        let mut mb_neg1_d = ModelB::new(1, -1, 255, -1).unwrap();
        let mut mb_0_d = ModelB::new(1, 0, 255, -1).unwrap();
        for i in 0..10 {
            assert_eq!(mb_neg1_d.decode(&mut db).unwrap(), (i & 1) as u8);
            assert_eq!(mb_0_d.decode(&mut db).unwrap(), ((i >> 1) & 1) as u8);
            if i == 5 {
                mb_neg1_d.flush_model();
                mb_0_d.flush_model();
            }
        }

        // ModelS empty-after-rescale (max_symbol == 0) + Node 0 preservation
        let mut er = ArithmeticEncoder::new();
        let mut mr = ModelS::new(8, 2, 1, 255).unwrap();
        mr.shift_context(1).unwrap();
        mr.encode(&mut er, 3).unwrap();
        mr.flush_model(); // halves count 1 -> 0, shrinking max_symbol -> 0!
        mr.shift_context(1).unwrap();
        mr.encode(&mut er, 5).unwrap();
        let erb = er.finalize().unwrap();
        let mut dr = ArithmeticDecoder::new(&erb).unwrap();
        let mut mrd = ModelS::new(8, 2, 1, 255).unwrap();
        mrd.shift_context(1).unwrap();
        assert_eq!(mrd.decode(&mut dr).unwrap(), 3);
        mrd.flush_model();
        mrd.shift_context(1).unwrap();
        assert_eq!(mrd.decode(&mut dr).unwrap(), 5);
    }

    #[test]
    fn recip_table_exact_and_wave1_models_parity() {
        let rt = recip_table();
        for d in 1..(RECIP_LEN as u32) {
            let max_n = 1u32 << 31;
            let boundaries = [0, 1, d.saturating_sub(1), d, d + 1, max_n - d, max_n - 1, max_n];
            for &n in &boundaries {
                assert_eq!(rt.div_u32(n, d), n / d, "n={n}, d={d}");
            }
            for step in 0..16u32 {
                let n = step.wrapping_mul(134_217_727).wrapping_add(d) & ((1u32 << 31) - 1);
                assert_eq!(rt.div_u32(n, d), n / d, "stride n={n}, d={d}");
            }
        }
        // Fallback >= RECIP_LEN
        assert_eq!(rt.div_u32(1u32 << 31, 4099), (1u32 << 31) / 4099);

        // 64-bit ArithmeticBitWriter across 64-bit word boundaries and large runs
        let mut abw = ArithmeticBitWriter::new();
        for i in 0..70u32 {
            if (i & 1) == 0 {
                abw.write_bit::<1>().unwrap();
            } else {
                abw.write_bit::<0>().unwrap();
            }
        }
        abw.write_bits(0x5A5A5, 20).unwrap();
        abw.write_n_zero_bits(75).unwrap();
        abw.write_n_one_bits(91).unwrap();
        abw.pad().unwrap();
        let abw_bytes = abw.into_data();
        assert!(!abw_bytes.is_empty());

        // ModelS::select_context_2 matches sequential shift_context(c1); shift_context(c2)
        let mut enc_ref = ArithmeticEncoder::new();
        let mut m_ref = ModelS::new(11, 16, 2, 255).unwrap();
        let mut enc_fast = ArithmeticEncoder::new();
        let mut m_fast = ModelS::new(11, 16, 2, 255).unwrap();
        for i in 0i32..3000 {
            let c1 = (i * 13 + (i >> 4)) % 16;
            let c2 = (i * 7 + (i >> 2)) % 16;
            let sym = (i * 5 + c1 + c2) % 9;
            m_ref.shift_context(c1).unwrap();
            m_ref.shift_context(c2).unwrap();
            m_ref.exclude_symbols(8);
            m_ref.encode(&mut enc_ref, sym).unwrap();

            m_fast.select_context_2(c1, c2).unwrap();
            m_fast.exclude_symbols(8);
            m_fast.encode(&mut enc_fast, sym).unwrap();

            if i % 700 == 699 {
                m_ref.flush_model();
                m_fast.flush_model();
            }
        }
        let bytes_ref = enc_ref.finalize().unwrap();
        let bytes_fast = enc_fast.finalize().unwrap();
        assert_eq!(bytes_fast, bytes_ref);

        let mut dec = ArithmeticDecoder::new(&bytes_fast).unwrap();
        let mut m_dec = ModelS::new(11, 16, 2, 255).unwrap();
        for i in 0i32..3000 {
            let c1 = (i * 13 + (i >> 4)) % 16;
            let c2 = (i * 7 + (i >> 2)) % 16;
            let expected = ((i * 5 + c1 + c2) % 9) as u16;
            m_dec.select_context_2(c1, c2).unwrap();
            m_dec.exclude_symbols(8);
            assert_eq!(m_dec.decode(&mut dec).unwrap(), expected);
            if i % 700 == 699 {
                m_dec.flush_model();
            }
        }

        // FlatModelB0 / FlatModelB1 / FlatModelB2 match sparse ModelB bit-for-bit + equiprobable
        let mut enc_mb = ArithmeticEncoder::new();
        let mut enc_fb = ArithmeticEncoder::new();
        let mut mb0 = ModelB::new(1, 0, 255, -1).unwrap();
        let mut fb0 = FlatModelB0::new(255).unwrap();
        let mut mb1 = ModelB::new(9, 1, 255, -1).unwrap();
        let mut fb1 = FlatModelB1::<9>::new(255).unwrap();
        let mut mb2 = ModelB::new(16, 2, 255, -1).unwrap();
        let mut fb2 = FlatModelB2::new(16, 255).unwrap();
        for i in 0i32..2500 {
            let b0 = ((i * 3 + 1) & 1) as u8;
            let b1 = (((i >> 2) + i) % 3 == 0) as u8;
            let b2 = ((i * 11) % 5 == 0) as u8;
            let c1 = (i * 5) % 9;
            let x0 = (i * 3) % 16;
            let x1 = (i * 7) % 16;

            mb0.encode(&mut enc_mb, i32::from(b0)).unwrap();
            fb0.encode(&mut enc_fb, b0).unwrap();

            mb1.shift_context(c1).unwrap();
            mb1.encode(&mut enc_mb, i32::from(b1)).unwrap();
            fb1.encode_ctx(&mut enc_fb, c1, b1).unwrap();

            mb2.shift_context(x0).unwrap();
            mb2.shift_context(x1).unwrap();
            mb2.encode(&mut enc_mb, i32::from(b2)).unwrap();
            fb2.encode_ctx(&mut enc_fb, x0, x1, b2).unwrap();

            encode_equiprobable_bit(&mut enc_mb, b0 ^ b1).unwrap();
            encode_equiprobable_bit(&mut enc_fb, b0 ^ b1).unwrap();

            if i == 1200 {
                mb0.flush_model();
                fb0.flush_model();
                mb1.flush_model();
                fb1.flush_model();
                mb2.flush_model();
                fb2.flush_model();
            }
        }
        let out_mb = enc_mb.finalize().unwrap();
        let out_fb = enc_fb.finalize().unwrap();
        assert_eq!(out_fb, out_mb);

        let mut dec_fb = ArithmeticDecoder::new(&out_fb).unwrap();
        let mut fd0 = FlatModelB0::new(255).unwrap();
        let mut fd1 = FlatModelB1::<9>::new(255).unwrap();
        let mut fd2 = FlatModelB2::new(16, 255).unwrap();
        for i in 0i32..2500 {
            let b0 = ((i * 3 + 1) & 1) as u8;
            let b1 = (((i >> 2) + i) % 3 == 0) as u8;
            let b2 = ((i * 11) % 5 == 0) as u8;
            let c1 = (i * 5) % 9;
            let x0 = (i * 3) % 16;
            let x1 = (i * 7) % 16;

            assert_eq!(fd0.decode(&mut dec_fb).unwrap(), b0);
            assert_eq!(fd1.decode_ctx(&mut dec_fb, c1).unwrap(), b1);
            assert_eq!(fd2.decode_ctx(&mut dec_fb, x0, x1).unwrap(), b2);
            assert_eq!(decode_equiprobable_bit(&mut dec_fb).unwrap(), b0 ^ b1);
            if i == 1200 {
                fd0.flush_model();
                fd1.flush_model();
                fd2.flush_model();
            }
        }
    }

    #[test]
    fn wave4_recip_table_packed_and_nrbits_fast_path() {
        let rt = recip_table();
        let test_ns = [0u32, 1, 2, 15, 16, 17, 255, 256, 2047, 2048, 2049, 1 << 20, (1 << 31) - 1, 1 << 31];
        for d in 1..(RECIP_LEN as u32) {
            let entry = rt.packed_entry(d).expect("d in 1..RECIP_LEN must have packed entry");
            for &n in &test_ns {
                assert_eq!(rt.div_u32(n, d), n / d, "div_u32 mismatch n={n} d={d}");
                assert_eq!(
                    RecipTable::div_u32_packed(n, entry),
                    n / d,
                    "div_u32_packed mismatch n={n} d={d}"
                );
            }
            assert_eq!(rt.div_u32(d - 1, d), 0);
            assert_eq!(rt.div_u32(d, d), 1);
            assert_eq!(rt.div_u32(d + 1, d), if d == 1 { 2 } else { 1 });
        }
        assert!(rt.packed_entry(RECIP_LEN as u32).is_none());

        // Exercise unified nrbits <= 32 and cold > 32 paths across k = 1..=31.
        for nr in 0..=40u64 {
            let mut enc = ArithmeticEncoder::new();
            let mut expected = Vec::new();
            // Force E3 hold loop nr times around 0x2000_0000..0x6000_0000, then flush with k bits
            for _ in 0..nr {
                // [0.25, 0.75) half step pushes E3 bit
                enc.encode(Symbol {
                    low_count: 1,
                    high_count: 3,
                    scale: 4,
                })
                .unwrap();
                expected.push(Symbol {
                    low_count: 1,
                    high_count: 3,
                    scale: 4,
                });
            }
            for step in 0..64u32 {
                let s = if step % 3 == 0 {
                    Symbol {
                        low_count: 0,
                        high_count: 1,
                        scale: 8,
                    }
                } else {
                    Symbol {
                        low_count: 3,
                        high_count: 8,
                        scale: 8,
                    }
                };
                enc.encode(s).unwrap();
                expected.push(s);
            }
            let data = enc.finalize().unwrap();
            let mut dec = ArithmeticDecoder::new(&data).unwrap();
            for s in expected {
                let cnt = dec.decode_count(s.scale).unwrap();
                assert!(cnt >= s.low_count && cnt < s.high_count, "nr={nr} cnt={cnt}");
                dec.decode(s).unwrap();
            }
        }
    }

    #[test]
    fn wave4_models_bitmask_flat_and_exclusions_parity() {
        fn encode_reference_step(
            m: &mut ModelS,
            enc: &mut ArithmeticEncoder,
            c: i32,
        ) -> Result<(), AriError> {
            loop {
                let (esc, sym) = m.convert_int_to_symbol(c)?;
                enc.encode(sym)?;
                if !esc {
                    break;
                }
            }
            m.update_model(c)
        }

        for &(max_s, max_c, max_o, excl_lim) in &[
            (8i32, 8i32, 2i32, 7i32),
            (11, 12, 2, 9),
            (50, 26, 1, 45),
            (64, 64, 1, 58),
        ] {
            let mut m_ref = ModelS::new(max_s, max_c, max_o, 255).unwrap();
            let mut m_fast = ModelS::new(max_s, max_c, max_o, 255).unwrap();
            let mut enc_ref = ArithmeticEncoder::new();
            let mut enc_fast = ArithmeticEncoder::new();
            let (excl_mask, excl_sb0) = m_fast.exclusion_mask(excl_lim);

            let mut seq = Vec::with_capacity(1800);
            for i in 0i32..1800 {
                let sym = if i < 20 {
                    i % (excl_lim + 1)
                } else if i % 29 == 0 {
                    (i * 13) % (excl_lim + 1)
                } else if i % 7 == 0 {
                    ((i * 5) % 4).min(excl_lim)
                } else {
                    0
                };
                seq.push(sym);

                let c1 = (i * 7 + (i >> 3)) % max_c;
                let c2 = (i * 11 + sym) % max_c;
                if max_o == 2 {
                    m_ref.select_context_2(c1, c2).unwrap();
                    m_fast.select_context_2(c1, c2).unwrap();
                } else {
                    m_ref.shift_context(c1).unwrap();
                    m_fast.shift_context(c1).unwrap();
                }
                if i % 3 != 0 {
                    m_ref.exclude_symbols(excl_lim);
                    if excl_mask != 0 {
                        m_fast.set_exclusion_mask(excl_mask, excl_sb0);
                    } else {
                        m_fast.exclude_symbols(excl_lim);
                    }
                }

                encode_reference_step(&mut m_ref, &mut enc_ref, sym).unwrap();
                m_fast.encode(&mut enc_fast, sym).unwrap();

                if i == 900 {
                    m_ref.flush_model();
                    m_fast.flush_model();
                }
            }

            // Error parity on EncExcluded & EncNullOrder against reference path
            let mut m_err_ref = ModelS::new(max_s, max_c, max_o, 255).unwrap();
            let mut m_err_fast = ModelS::new(max_s, max_c, max_o, 255).unwrap();
            let mut e_ref = ArithmeticEncoder::new();
            let mut e_fast = ArithmeticEncoder::new();
            m_err_ref.exclude_symbols(0);
            m_err_fast.exclude_symbols(0);
            assert_eq!(encode_reference_step(&mut m_err_ref, &mut e_ref, 1), Err(AriError::EncExcluded));
            assert_eq!(m_err_fast.encode(&mut e_fast, 1), Err(AriError::EncExcluded));

            let mut m_null_ref = ModelS::new(4, 2, 1, 32).unwrap();
            let mut m_null_fast = ModelS::new(4, 2, 1, 32).unwrap();
            let mut e1 = ArithmeticEncoder::new();
            let mut e2 = ArithmeticEncoder::new();
            m_null_ref.exclude_symbols(-1);
            m_null_fast.exclude_symbols(-1);
            assert_eq!(encode_reference_step(&mut m_null_ref, &mut e1, 0), Err(AriError::EncExcluded));
            assert_eq!(m_null_fast.encode(&mut e2, 0), Err(AriError::EncExcluded));

            // Train symbol 3 in order 2 so added == sb0_count (with only sym 3 unexcluded via exclude_symbols? no, exclude 0..=2 via convert or train 0..=2 and exclude_symbols(2)!)
            let mut m_e_ref = ModelS::new(4, 2, 1, 32).unwrap();
            let mut m_e_fast = ModelS::new(4, 2, 1, 32).unwrap();
            let mut e3 = ArithmeticEncoder::new();
            let mut e4 = ArithmeticEncoder::new();
            for s in 0..3 {
                m_e_ref.shift_context(0).unwrap();
                m_e_fast.shift_context(0).unwrap();
                encode_reference_step(&mut m_e_ref, &mut e3, s).unwrap();
                m_e_fast.encode(&mut e4, s).unwrap();
            }
            m_e_ref.shift_context(0).unwrap();
            m_e_fast.shift_context(0).unwrap();
            m_e_ref.exclude_symbols(2); // sym 3 excluded -> unexcluded={0,1,2} == node_nz
            m_e_fast.exclude_symbols(2);
            assert_eq!(encode_reference_step(&mut m_e_ref, &mut e3, 3), Err(AriError::EncNullOrder));
            assert_eq!(m_e_fast.encode(&mut e4, 3), Err(AriError::EncNullOrder));

            let b_ref = enc_ref.finalize().unwrap();
            let b_fast = enc_fast.finalize().unwrap();
            assert_eq!(b_fast, b_ref, "byte mismatch for max_s={max_s}");

            let mut dec = ArithmeticDecoder::new(&b_fast).unwrap();
            let mut m_dec = ModelS::new(max_s, max_c, max_o, 255).unwrap();
            let (d_mask, d_sb0) = m_dec.exclusion_mask(excl_lim);
            for (i, &expected) in seq.iter().enumerate() {
                let ii = i as i32;
                let c1 = (ii * 7 + (ii >> 3)) % max_c;
                let c2 = (ii * 11 + expected) % max_c;
                if max_o == 2 {
                    m_dec.select_context_2(c1, c2).unwrap();
                } else {
                    m_dec.shift_context(c1).unwrap();
                }
                if ii % 3 != 0 && d_mask != 0 {
                    m_dec.set_exclusion_mask(d_mask, d_sb0);
                }
                let got = i32::from(m_dec.decode(&mut dec).unwrap());
                assert_eq!(got, expected, "decode mismatch at i={i} max_s={max_s}");
                if ii == 900 {
                    m_dec.flush_model();
                }
            }
        }
    }

    #[test]
    fn e3_o1_matches_reference_loop() {
        let mut ref_data = [0u8; 64];
        for (idx, slot) in ref_data.iter_mut().enumerate() {
            *slot = ((idx as u32 * 73 + 41) & 0xFF) as u8;
        }

        for e3 in [1u32, 2, 15, 29, 30] {
            let low_ones = (((1u64 << e3) - 1) << (30 - e3)) as u32;
            let low_tails: &[u32] = if e3 < 30 {
                &[0, 1, (1u32 << (29 - e3)) - 1]
            } else {
                &[0]
            };
            for &lt in low_tails {
                let clow_init = low_ones | (lt & ((1u32 << (29 - e3.min(29))) - 1));
                let high_one = if e3 < 30 { 1u32 << (29 - e3) } else { 0 };
                let chigh_init = CODER_LIMIT050 | high_one | (lt & high_one.saturating_sub(1));

                // Encoder check
                let mut enc = ArithmeticEncoder::new();
                enc.nrbits = 7;
                enc.normalize(clow_init, chigh_init).unwrap();

                let mut ref_lo = clow_init;
                let mut ref_hi = chigh_init;
                let mut ref_nr = 7u64;
                while ref_lo >= CODER_LIMIT025 && ref_hi < CODER_LIMIT075 {
                    ref_nr += 1;
                    ref_lo = (ref_lo - CODER_LIMIT025) << 1;
                    ref_hi = ((ref_hi - CODER_LIMIT025) << 1) + 1;
                }
                assert_eq!(enc.clow, ref_lo, "enc clow mismatch e3={e3}");
                assert_eq!(enc.chigh, ref_hi, "enc chigh mismatch e3={e3}");
                assert_eq!(enc.nrbits, ref_nr, "enc nrbits mismatch e3={e3}");

                // Decoder check across both Case A (< 0x4000_0000) and Case B (>= 0x4000_0000)
                let case_a_mid = low_ones | (lt & ((1u32 << (29 - e3.min(29))) - 1));
                let case_b_mid = CODER_LIMIT050 | (lt & high_one.saturating_sub(1));
                for ccode_init in [clow_init, case_a_mid, 0x3FFF_FFFF.min(chigh_init), CODER_LIMIT050, case_b_mid, chigh_init] {
                    if ccode_init < clow_init || ccode_init > chigh_init {
                        continue;
                    }
                    let mut dec = ArithmeticDecoder::new(&ref_data).unwrap();
                    dec.ccode = ccode_init;
                    dec.normalize(clow_init, chigh_init).unwrap();

                    let mut ref_dec = ArithmeticDecoder::new(&ref_data).unwrap();
                    let mut r_lo = clow_init;
                    let mut r_hi = chigh_init;
                    let mut r_code = ccode_init;
                    while r_lo >= CODER_LIMIT025 && r_hi < CODER_LIMIT075 {
                        r_lo = (r_lo - CODER_LIMIT025) << 1;
                        r_hi = ((r_hi - CODER_LIMIT025) << 1) + 1;
                        r_code = ((r_code - CODER_LIMIT025) << 1) | ref_dec.read_bits(1).unwrap();
                    }
                    assert_eq!(dec.clow, r_lo, "dec clow mismatch e3={e3} ccode={ccode_init:#x}");
                    assert_eq!(dec.chigh, r_hi, "dec chigh mismatch e3={e3} ccode={ccode_init:#x}");
                    assert_eq!(dec.ccode, r_code, "dec ccode mismatch e3={e3} ccode={ccode_init:#x}");
                }
            }
        }
    }

    #[test]
    fn flat_model_s2_matches_model_s() {
        assert!(FlatModelS2::new(0, 8, 255).is_err());
        assert!(FlatModelS2::new(17, 8, 255).is_err());
        assert!(FlatModelS2::new(8, 0, 255).is_err());
        assert!(FlatModelS2::new(8, 65, 255).is_err());
        assert!(FlatModelS2::new(8, 8, 1).is_err());
        assert!(FlatModelS2::new(8, 8, 256).is_err());

        for &(max_s, max_c, c_lim, excl_lim) in &[
            (8i32, 8i32, 255i32, 7i32),
            (11, 11, 255, 8),
            (12, 16, 15, 9),
            (16, 49, 255, 11),
        ] {
            let mut m_ref = ModelS::new(max_s, max_c, 2, c_lim).unwrap();
            let mut m_flat = FlatModelS2::new(max_s, max_c, c_lim).unwrap();
            let mut enc_ref = ArithmeticEncoder::new();
            let mut enc_flat = ArithmeticEncoder::new();

            let (ref_mask, ref_sb0) = m_ref.exclusion_mask(excl_lim);
            let (flat_mask, flat_sb0) = m_flat.exclusion_mask(excl_lim);
            assert_eq!(ref_mask as u16, flat_mask);
            assert_eq!(ref_sb0, flat_sb0);

            let mut seq = Vec::with_capacity(2400);
            let mut state = 0x9E37_79B9u32;
            for i in 0i32..2400 {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let c1 = ((state >> 16) as i32) % max_c;
                let c2 = ((state >> 8) as i32) % max_c;
                let use_excl = i % 3 != 0;
                let lim = if use_excl { excl_lim + 1 } else { max_s };
                let sym = if i < 64 {
                    (i * 5) % lim
                } else {
                    (((state >> 24) as i32) % lim).min(lim - 1)
                };
                seq.push((c1, c2, use_excl, sym));

                m_ref.select_context_2(c1, c2).unwrap();
                let (em, sb0) = if use_excl {
                    m_ref.set_exclusion_mask(ref_mask, ref_sb0);
                    (flat_mask, flat_sb0)
                } else {
                    (0, max_s as usize)
                };
                m_ref.encode(&mut enc_ref, sym).unwrap();
                m_flat.encode_ctx2(&mut enc_flat, c1, c2, em, sb0, sym).unwrap();

                if i == 700 || i == 1500 {
                    m_ref.flush_model();
                    m_flat.flush_model();
                }
            }

            // Error code parity: OOB context, OOB symbol, EncExcluded, EncNullOrder
            let mut e_tmp = ArithmeticEncoder::new();
            assert_eq!(
                m_flat.encode_ctx2(&mut e_tmp, -1, 0, 0, max_s as usize, 0),
                Err(AriError::Corrupted)
            );
            assert_eq!(
                m_flat.encode_ctx2(&mut e_tmp, 0, max_c, 0, max_s as usize, 0),
                Err(AriError::Corrupted)
            );
            assert_eq!(
                m_flat.encode_ctx2(&mut e_tmp, 0, 0, 0, max_s as usize, max_s),
                Err(AriError::EncRange)
            );

            let (em0, sb0_0) = m_flat.exclusion_mask(0);
            assert_eq!(
                m_flat.encode_ctx2(&mut e_tmp, 0, 0, em0, sb0_0, 1),
                Err(AriError::EncExcluded)
            );

            let mut m_null = FlatModelS2::new(4, 2, 32).unwrap();
            let mut e1 = ArithmeticEncoder::new();
            let mut e2 = ArithmeticEncoder::new();
            let mut m_null_ref = ModelS::new(4, 2, 2, 32).unwrap();
            for s in 0..3 {
                m_null_ref.select_context_2(0, 1).unwrap();
                m_null_ref.encode(&mut e1, s).unwrap();
                m_null.encode_ctx2(&mut e2, 0, 1, 0, 4, s).unwrap();
            }
            m_null_ref.select_context_2(0, 1).unwrap();
            m_null_ref.exclude_symbols(2);
            let (em2, sb0_2) = m_null.exclusion_mask(2);
            assert_eq!(
                m_null_ref.encode(&mut e1, 3),
                Err(AriError::EncNullOrder)
            );
            assert_eq!(
                m_null.encode_ctx2(&mut e2, 0, 1, em2, sb0_2, 3),
                Err(AriError::EncNullOrder)
            );

            let b_ref = enc_ref.finalize().unwrap();
            let b_flat = enc_flat.finalize().unwrap();
            assert_eq!(b_flat, b_ref, "FlatModelS2 byte mismatch for max_s={max_s} max_c={max_c}");

            let mut dec = ArithmeticDecoder::new(&b_flat).unwrap();
            let mut d_flat = FlatModelS2::new(max_s, max_c, c_lim).unwrap();
            for (i, &(c1, c2, use_excl, expected)) in seq.iter().enumerate() {
                let (em, sb0) = if use_excl {
                    (flat_mask, flat_sb0)
                } else {
                    (0, max_s as usize)
                };
                let got = i32::from(d_flat.decode_ctx2(&mut dec, c1, c2, em, sb0).unwrap());
                assert_eq!(got, expected, "decode mismatch at i={i} max_s={max_s}");
                if i == 700 || i == 1500 {
                    d_flat.flush_model();
                }
            }
        }
    }

    #[test]
    fn flat_model_b3_matches_model_b() {
        assert!(FlatModelB3::new(7, 255).is_err());
        assert!(FlatModelB3::new(4, 1).is_err());
        assert!(FlatModelB3::new(4, 2048).is_err());

        for &dim_bits in &[4u32, 6] {
            let dim = 1i32 << dim_bits;
            for &c_lim in &[15i32, 255] {
                let mut m_ref = ModelB::new(dim, 3, c_lim, 16).unwrap();
                let mut m_flat = FlatModelB3::new(dim_bits, c_lim).unwrap();
                let mut enc_ref = ArithmeticEncoder::new();
                let mut enc_flat = ArithmeticEncoder::new();

                let mut seq = Vec::with_capacity(2000);
                let mut state = 0x1234_5678u32;
                for i in 0..2000 {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    let c1 = ((state >> 20) as i32) & (dim - 1);
                    let c2 = ((state >> 12) as i32) & (dim - 1);
                    let c3 = (((state >> 8) as i32) & 15).min(15);
                    let bit = ((state >> 31) & 1) as u8;
                    seq.push((c1, c2, c3, bit));

                    m_ref.select_context_3(c1, c2, c3).unwrap();
                    m_ref.encode(&mut enc_ref, i32::from(bit)).unwrap();
                    m_flat.encode_ctx3(&mut enc_flat, c1, c2, c3, bit).unwrap();

                    if i == 600 || i == 1300 {
                        m_ref.flush_model();
                        m_flat.flush_model();
                    }
                }

                let mut e_tmp = ArithmeticEncoder::new();
                assert_eq!(m_flat.encode_ctx3(&mut e_tmp, -1, 0, 0, 0), Err(AriError::Corrupted));
                assert_eq!(m_flat.encode_ctx3(&mut e_tmp, dim, 0, 0, 0), Err(AriError::Corrupted));
                assert_eq!(m_flat.encode_ctx3(&mut e_tmp, 0, dim, 0, 0), Err(AriError::Corrupted));
                assert_eq!(m_flat.encode_ctx3(&mut e_tmp, 0, 0, 16, 0), Err(AriError::Corrupted));

                let b_ref = enc_ref.finalize().unwrap();
                let b_flat = enc_flat.finalize().unwrap();
                assert_eq!(b_flat, b_ref, "FlatModelB3 mismatch dim_bits={dim_bits} c_lim={c_lim}");

                let mut dec = ArithmeticDecoder::new(&b_flat).unwrap();
                let mut d_flat = FlatModelB3::new(dim_bits, c_lim).unwrap();
                for (i, &(c1, c2, c3, expected)) in seq.iter().enumerate() {
                    let got = d_flat.decode_ctx3(&mut dec, c1, c2, c3).unwrap();
                    assert_eq!(got, expected, "decode mismatch i={i} dim_bits={dim_bits}");
                    if i == 600 || i == 1300 {
                        d_flat.flush_model();
                    }
                }
            }
        }
    }

    #[test]
    fn recip_table_exact_across_all_d() {
        let rt = recip_table();
        let max_n = 1u32 << 31;
        for d in 1..(RECIP_LEN as u32) {
            let mut ns = [0u32, 1, d.saturating_sub(1), d, d + 1, max_n - d, max_n - 1, max_n];
            for &n in &ns {
                assert_eq!(rt.div_u32_small(n, d), n / d, "small n={n} d={d}");
                assert_eq!(rt.div_u32(n, d), n / d, "div_u32 n={n} d={d}");
            }
            for step in 1..=8u32 {
                let n = step.wrapping_mul(268_435_399) & (max_n - 1);
                ns[0] = n;
                assert_eq!(rt.div_u32_small(ns[0], d), n / d, "stride small n={n} d={d}");
                assert_eq!(rt.div_u32(n, d), n / d, "stride div_u32 n={n} d={d}");
            }
        }
    }

    #[test]
    fn normalize_fast_path_guard_exhaustive() {
        let quarter = CODER_LIMIT025;
        let offsets = [0u32, 1, quarter / 2, quarter - 2, quarter - 1];
        for l in 0u32..4 {
            for h in l..4 {
                for &lo_off in &offsets {
                    for &hi_off in &offsets {
                        let clow = l * quarter + lo_off;
                        let chigh = h * quarter + hi_off;
                        if clow > chigh {
                            continue;
                        }
                        let old_guard = ((clow ^ chigh) & CODER_LIMIT050) != 0
                            && ((clow & !chigh) & CODER_LIMIT025) == 0;
                        let new_guard = (chigh >> 29) - (clow >> 29) >= 2;
                        assert_eq!(
                            new_guard, old_guard,
                            "guard mismatch for clow={clow:#x} chigh={chigh:#x}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn normalize_large_nrbits_followed_by_e3() {
        fn ref_normalize_encode(
            mut lo: u32,
            mut hi: u32,
            nr: &mut u64,
            bw: &mut ArithmeticBitWriter,
        ) {
            loop {
                if ((lo ^ hi) & CODER_LIMIT050) == 0 {
                    let b = ((lo >> 30) & 1) as u8;
                    if b == 0 {
                        bw.write_bit::<0>().unwrap();
                        bw.write_n_one_bits(*nr).unwrap();
                    } else {
                        bw.write_bit::<1>().unwrap();
                        bw.write_n_zero_bits(*nr).unwrap();
                    }
                    *nr = 0;
                    lo = (lo << 1) & MASK100;
                    hi = ((hi << 1) | 1) & MASK100;
                } else if lo >= CODER_LIMIT025 && hi < CODER_LIMIT075 {
                    *nr += 1;
                    lo = (lo - CODER_LIMIT025) << 1;
                    hi = ((hi - CODER_LIMIT025) << 1) + 1;
                } else {
                    break;
                }
            }
        }

        // Case 1: old_nr = 40 (> 32), k = 2 E1/E2 shifts followed immediately by E3 shifts (01 and 10 straddling).
        for &(lo, hi) in &[
            // Top 2 bits = 00 -> shifted into 01.. (bit 29=1) and 10.. (bit 29=0) => E3 triggers after k=2!
            (0x0E00_0000u32, 0x11FF_FFFFu32),
            // Top 2 bits = 11 -> E2 followed by E3
            (0x6E00_0000u32, 0x71FF_FFFFu32),
            // Single E1 shift followed by 4 E3 shifts
            (0x1E00_0000u32, 0x21FF_FFFFu32),
        ] {
            let mut enc = ArithmeticEncoder::new();
            enc.nrbits = 40;
            enc.normalize(lo, hi).unwrap();

            let mut ref_bw = ArithmeticBitWriter::new();
            let mut ref_nr = 40u64;
            ref_normalize_encode(lo, hi, &mut ref_nr, &mut ref_bw);

            assert_eq!(enc.nrbits, ref_nr, "nrbits mismatch for lo={lo:#x} hi={hi:#x}");
            assert_ne!(ref_nr, 0, "expected follow-up E3 shifts for lo={lo:#x} hi={hi:#x}");
            let (c_lo, c_hi) = (enc.clow, enc.chigh);
            let b_fast = enc.finalize().unwrap();
            let mut enc_ref = ArithmeticEncoder::new();
            enc_ref.clow = c_lo;
            enc_ref.chigh = c_hi;
            enc_ref.nrbits = ref_nr;
            enc_ref.bitwriter = ref_bw;
            let b_ref = enc_ref.finalize().unwrap();
            assert_eq!(b_fast, b_ref, "byte mismatch for lo={lo:#x} hi={hi:#x}");

            // Round-trip a following symbol with decoder starting from reset after reading encoded stream
            let mut enc2 = ArithmeticEncoder::new();
            enc2.encode_unchecked(0, 1, 2).unwrap(); // narrow
            for _ in 0..40 {
                enc2.encode_unchecked(1, 3, 4).unwrap(); // 40 E3 holds
            }
            enc2.encode_unchecked(14, 18, 128).unwrap();
            enc2.encode_unchecked(3, 5, 16).unwrap();
            let stream = enc2.finalize().unwrap();

            let mut dec = ArithmeticDecoder::new(&stream).unwrap();
            let check = |d: &mut ArithmeticDecoder<'_>, lo_c: u32, hi_c: u32, sc: u32| {
                let (cstep, diff) = d.prepare_step_small(sc).unwrap();
                assert!(diff >= cstep * lo_c && diff < cstep * hi_c);
                d.finish_decode_offsets_unchecked(cstep * lo_c, cstep * hi_c).unwrap();
            };
            check(&mut dec, 0, 1, 2);
            for _ in 0..40 {
                check(&mut dec, 1, 3, 4);
            }
            check(&mut dec, 14, 18, 128);
            check(&mut dec, 3, 5, 16);
        }
    }

    #[test]
    fn decoder_normalize_slow_refill_and_k_plus_e3_edges() {
        // 1. Exhaustive check that k + e3 <= 31 for all boundary normalization intervals
        for k_bits in 0u32..=30 {
            let lead_pat = ((k_bits & 1) * (CODER_LIMIT100 - 1)) & !((1u32 << (31 - k_bits)) - 1);
            let sub = 1u32 << (30 - k_bits);
            // Inside bit position (30 - k_bits): put 0 at lo, 1 at hi so E1/E2 shifts exactly k_bits
            // then put maximal E3 pattern below that if k_bits < 30.
            let mut lo = lead_pat & !(sub);
            let mut hi = (lead_pat | sub) - 1;
            if k_bits < 30 {
                // Make after shifting by k_bits: bit30(lo)=0, bit29..=..=1 -> bit29(hi)=0
                let e3_mask = sub - 1;
                let lo2 = (lead_pat & !((sub << 1) - 1)) | (e3_mask >> 1);
                let hi2 = (lead_pat & !((sub << 1) - 1)) | sub;
                lo = lo2;
                hi = hi2;
            }
            lo &= MASK100;
            hi &= MASK100;
            if lo <= hi && hi < CODER_LIMIT100 && ((lo ^ hi) & CODER_LIMIT050) == 0 {
                let k = (((lo ^ hi) << 1) | 1).leading_zeros();
                let lo_s = (lo << k) & MASK100;
                let hi_s = (!((!hi) << k)) & MASK100;
                let e3 = if ((lo_s & !hi_s) & CODER_LIMIT025) != 0 {
                    (((!lo_s) | hi_s) << 2 | 3).leading_zeros()
                } else {
                    0
                };
                assert!(
                    k + e3 <= 31,
                    "k + e3 exceeded 31: lo={lo:#x} hi={hi:#x} k={k} e3={e3}"
                );
            }
        }
        // Degenerate equality clow == chigh -> k == 31, e3 == 0
        for &v in &[0u32, 1, CODER_LIMIT025, CODER_LIMIT050 - 1, CODER_LIMIT050, MASK100] {
            let k = (((v ^ v) << 1) | 1).leading_zeros();
            assert_eq!(k, 31);
            let lo_s = (v << k) & MASK100;
            let hi_s = (!((!v) << k)) & MASK100;
            assert_eq!(lo_s, 0);
            assert_eq!(hi_s, MASK100);
            assert_eq!((lo_s & !hi_s) & CODER_LIMIT025, 0);
        }

        // Pure E3 interval edge cases up to e3 = 30
        for e3_target in 1u32..=30 {
            let delta = 1u32 << (30 - e3_target);
            let lo = CODER_LIMIT050 - delta;
            let hi = (CODER_LIMIT050 - 1) + delta;
            assert_ne!((lo ^ hi) & CODER_LIMIT050, 0);
            assert_ne!((lo & !hi) & CODER_LIMIT025, 0);
            let e3 = (((!lo) | hi) << 2 | 3).leading_zeros();
            assert_eq!(e3, e3_target);
            assert!(e3 <= 30);
        }

        // 2. Force normalize_slow_refill across bits_left = 0..=64 alignments with mixed E1/E2 + long E3
        for phase in 0u32..33 {
            let mut enc = ArithmeticEncoder::new();
            let mut ops: Vec<(u32, u32, u32)> = Vec::new();
            for p in 0..phase {
                let lo = if (p & 1) == 0 { 0 } else { 1 };
                enc.encode_unchecked(lo, lo + 1, 2).unwrap();
                ops.push((lo, lo + 1, 2));
            }
            // Mixed narrow intervals, long E3 holds, and 1..15 bit normalizations spanning refill boundaries
            for step in 0..240u32 {
                let (lo, hi, sc) = match step % 19 {
                    0..=9 => (1, 3, 4), // E3 hold
                    10 => (0, 1, 1024), // k ~ 10 + refill cross
                    11 => (2047, 2048, 2048), // k ~ 11
                    12 => (0, 3, 64),
                    13 => (60, 64, 64),
                    _ => ((step * 17) % 31, ((step * 17) % 31) + 1, 31),
                };
                enc.encode_unchecked_small(lo, hi, sc).unwrap();
                ops.push((lo, hi, sc));
            }
            let stream = enc.finalize().unwrap();
            let mut dec = ArithmeticDecoder::new(&stream).unwrap();
            for (idx, &(lo, hi, sc)) in ops.iter().enumerate() {
                let (cstep, diff) = dec.prepare_step_small(sc).unwrap();
                assert!(
                    diff >= cstep * lo && diff < cstep * hi,
                    "phase={phase} idx={idx} sc={sc} diff={diff} not in [{}, {})",
                    cstep * lo,
                    cstep * hi
                );
                dec.finish_decode_offsets_unchecked(cstep * lo, cstep * hi)
                    .unwrap();
            }
        }

        // 3. Truncated / adversarial short streams must cleanly Ok or Err without panic or spin
        let patterns: [u8; 5] = [0x00, 0xFF, 0x80, 0x55, 0xAA];
        for len in 0..=16usize {
            for &pat in &patterns {
                let mut buf = vec![pat; len];
                if pat == 0x80 && len > 1 {
                    buf[1..].fill(0x00);
                }
                if let Ok(mut dec) = ArithmeticDecoder::new(&buf) {
                    let mut m = FlatModelS2::new(12, 8, 255).unwrap();
                    let mut b = FlatModelB0::new(255).unwrap();
                    for step in 0..256u32 {
                        let res = if (step & 1) == 0 {
                            m.decode_ctx2(&mut dec, (step % 8) as i32, ((step >> 2) % 8) as i32, 0, 12)
                                .map(|v| v as u8)
                        } else if (step & 3) == 1 {
                            b.decode(&mut dec)
                        } else {
                            decode_equiprobable_bit(&mut dec)
                        };
                        if res.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn flat_models_stress_exclusions_rescaling_and_boundaries() {
        let mut seed = 0x517C_C1B7_2722_0A95u64;
        let mut next = || -> u64 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        // 1. FlatModelS2 vs ModelS across max_s, max_c, c_lim, heavy exclusions, fallbacks & flushes
        for &max_s in &[2usize, 4, 8, 12, 16] {
            for &max_c in &[2usize, 8, 16, 49] {
                for &c_lim in &[2i32, 15, 255] {
                    let mut enc_ref = ArithmeticEncoder::new();
                    let mut enc_flat = ArithmeticEncoder::new();
                    let mut m_ref = ModelS::new(max_s as i32, max_c as i32, 2, c_lim).unwrap();
                    let mut m_flat = FlatModelS2::new(max_s as i32, max_c as i32, c_lim).unwrap();

                    let n_steps = 450usize;
                    let mut trace = Vec::with_capacity(n_steps);
                    let full_mask = ((1u32 << max_s) - 1) as u16;
                    for step in 0..n_steps {
                        let c1 = (next() as usize % max_c) as i32;
                        let c2 = (next() as usize % max_c) as i32;
                        let sb0 = 1 + (next() as usize % max_s);
                        let em = if sb0 == max_s {
                            0u16
                        } else {
                            full_mask & !((1u16 << sb0) - 1)
                        };
                        let sym = (next() as usize % sb0) as i32;

                        m_ref.select_context_2(c1, c2).unwrap();
                        if sb0 < max_s {
                            m_ref.exclude_symbols((sb0 as i32) - 1);
                        }
                        m_ref.encode(&mut enc_ref, sym).unwrap();
                        m_flat.encode_ctx2(&mut enc_flat, c1, c2, em, sb0, sym).unwrap();

                        let flush = step == 180 || step == 360;
                        if flush {
                            m_ref.flush_model();
                            m_flat.flush_model();
                        }
                        trace.push((c1, c2, em, sb0, sym as u16, flush));
                    }

                    let b_ref = enc_ref.finalize().unwrap();
                    let b_flat = enc_flat.finalize().unwrap();
                    assert_eq!(
                        b_flat, b_ref,
                        "FlatModelS2/ModelS mismatch max_s={max_s} max_c={max_c} c_lim={c_lim}"
                    );

                    let mut dec = ArithmeticDecoder::new(&b_flat).unwrap();
                    let mut d_flat = FlatModelS2::new(max_s as i32, max_c as i32, c_lim).unwrap();
                    for (idx, &(c1, c2, em, sb0, sym, flush)) in trace.iter().enumerate() {
                        let got = d_flat.decode_ctx2(&mut dec, c1, c2, em, sb0).unwrap();
                        assert_eq!(
                            got, sym,
                            "decode mismatch idx={idx} max_s={max_s} max_c={max_c} c_lim={c_lim}"
                        );
                        if flush {
                            d_flat.flush_model();
                        }
                    }
                }
            }
        }

        // 2. FlatModelB0/B1/B2/B3 at boundary c_lim values [2, 255, 2047] vs ModelB
        for &c_lim in &[2i32, 255, 2047] {
            let mut enc_ref = ArithmeticEncoder::new();
            let mut enc_flat = ArithmeticEncoder::new();

            let mut mb0 = ModelB::new(1, 0, c_lim, -1).unwrap();
            let mut fb0 = FlatModelB0::new(c_lim).unwrap();
            let mut mb1 = ModelB::new(16, 1, c_lim, -1).unwrap();
            let mut fb1 = FlatModelB1::<16>::new(c_lim).unwrap();
            let mut mb2 = ModelB::new(16, 2, c_lim, -1).unwrap();
            let mut fb2 = FlatModelB2::new(16, c_lim).unwrap();
            let mut mb3 = ModelB::new(16, 3, c_lim, 16).unwrap();
            let mut fb3 = FlatModelB3::new(4, c_lim).unwrap();

            let mut trace = Vec::with_capacity(600);
            for step in 0..600usize {
                let c1 = (next() as usize % 16) as i32;
                let c2 = (next() as usize % 16) as i32;
                let c3 = (next() as usize % 16) as i32;
                let b0 = (next() & 1) as u8;
                let b1 = ((next() % 3) == 0) as u8;
                let b2 = ((next() % 5) == 0) as u8;
                let b3 = ((next() % 7) == 0) as u8;

                mb0.encode(&mut enc_ref, i32::from(b0)).unwrap();
                fb0.encode(&mut enc_flat, b0).unwrap();

                mb1.shift_context(c1).unwrap();
                mb1.encode(&mut enc_ref, i32::from(b1)).unwrap();
                fb1.encode_ctx(&mut enc_flat, c1, b1).unwrap();

                mb2.shift_context(c1).unwrap();
                mb2.shift_context(c2).unwrap();
                mb2.encode(&mut enc_ref, i32::from(b2)).unwrap();
                fb2.encode_ctx(&mut enc_flat, c1, c2, b2).unwrap();

                mb3.select_context_3(c1, c2, c3).unwrap();
                mb3.encode(&mut enc_ref, i32::from(b3)).unwrap();
                fb3.encode_ctx3(&mut enc_flat, c1, c2, c3, b3).unwrap();

                let flush = step == 250 || step == 500;
                if flush {
                    mb0.flush_model();
                    fb0.flush_model();
                    mb1.flush_model();
                    fb1.flush_model();
                    mb2.flush_model();
                    fb2.flush_model();
                    mb3.flush_model();
                    fb3.flush_model();
                }
                trace.push((c1, c2, c3, b0, b1, b2, b3, flush));
            }

            let out_ref = enc_ref.finalize().unwrap();
            let out_flat = enc_flat.finalize().unwrap();
            assert_eq!(out_flat, out_ref, "FlatModelB mismatch c_lim={c_lim}");

            let mut dec = ArithmeticDecoder::new(&out_flat).unwrap();
            let mut db0 = FlatModelB0::new(c_lim).unwrap();
            let mut db1 = FlatModelB1::<16>::new(c_lim).unwrap();
            let mut db2 = FlatModelB2::new(16, c_lim).unwrap();
            let mut db3 = FlatModelB3::new(4, c_lim).unwrap();
            for &(c1, c2, c3, b0, b1, b2, b3, flush) in &trace {
                assert_eq!(db0.decode(&mut dec).unwrap(), b0);
                assert_eq!(db1.decode_ctx(&mut dec, c1).unwrap(), b1);
                assert_eq!(db2.decode_ctx(&mut dec, c1, c2).unwrap(), b2);
                assert_eq!(db3.decode_ctx3(&mut dec, c1, c2, c3).unwrap(), b3);
                if flush {
                    db0.flush_model();
                    db1.flush_model();
                    db2.flush_model();
                    db3.flush_model();
                }
            }
        }
    }

    #[test]
    fn batch2_public_api_safety_hardening() {
        // 1. FlatBNode handles nonzero even u8 values (e.g. 2, 4) identically to ModelB
        let mut enc_flat = ArithmeticEncoder::new();
        let mut enc_ref = ArithmeticEncoder::new();
        let mut fb0 = FlatModelB0::new(255).unwrap();
        let mut mb0 = ModelB::new(1, 0, 255, -1).unwrap();
        for &b in &[2u8, 1, 4, 0, 254, 1, 0] {
            fb0.encode(&mut enc_flat, b).unwrap();
            mb0.encode(&mut enc_ref, i32::from(b)).unwrap();
        }
        let out_flat = enc_flat.finalize().unwrap();
        let out_ref = enc_ref.finalize().unwrap();
        assert_eq!(out_flat, out_ref);
        let mut dec = ArithmeticDecoder::new(&out_flat).unwrap();
        let mut dfb0 = FlatModelB0::new(255).unwrap();
        for &expected in &[1u8, 1, 1, 0, 1, 1, 0] {
            assert_eq!(dfb0.decode(&mut dec).unwrap(), expected);
        }

        // 2. FlatModelB2 guards c0 overflow cleanly (including wasm32 wrap values)
        let mut fb2 = FlatModelB2::new(16, 255).unwrap();
        let mut enc = ArithmeticEncoder::new();
        assert!(fb2.encode_ctx(&mut enc, 0x1000_0000, 0, 1).is_err());
        let mut dec2 = ArithmeticDecoder::new(&[0u8; 8]).unwrap();
        assert!(fb2.decode_ctx(&mut dec2, 0x1000_0000, 0).is_err());

        // 3. FlatModelS2 and ModelS reject invalid exclusion masks/counts without div-by-zero
        let mut fs2 = FlatModelS2::new(8, 8, 255).unwrap();
        assert!(fs2.encode_ctx2(&mut enc, 0, 0, 0, 0, 0).is_err());
        assert!(fs2.encode_ctx2(&mut enc, 0, 0, 0, 99, 0).is_err());
        assert!(fs2.encode_ctx2(&mut enc, 0, 0, 0xFF00, 8, 0).is_err());
        assert!(fs2.decode_ctx2(&mut dec2, 0, 0, 0, 0).is_err());
        assert!(fs2.decode_ctx2(&mut dec2, 0, 0, 0xFF, 0).is_err());

        let mut ms_excl = ModelS::new(8, 8, 1, 255).unwrap();
        ms_excl.set_exclusion_mask(u64::MAX, 0); // clamped to 0..8, sb0_count becomes 0
        assert!(ms_excl.encode(&mut enc, 0).is_err());
        assert!(ms_excl.decode(&mut dec2).is_err());

        let mut ms_mismatch = ModelS::new(8, 8, 1, 255).unwrap();
        ms_mismatch.set_exclusion_mask(0, 0); // sb0_count corrected to 8, encodes cleanly
        assert!(ms_mismatch.encode(&mut enc, 0).is_ok());

        // 4. ArithmeticDecoder::decode validates interval bounds & clears cstep
        let mut dec_bounds = ArithmeticDecoder::new(&[0u8; 8]).unwrap();
        dec_bounds.decode_count(2).unwrap();
        assert!(dec_bounds
            .decode(Symbol {
                low_count: 0,
                high_count: 4,
                scale: 4,
            })
            .is_err());
        assert!(dec_bounds
            .decode(Symbol {
                low_count: 0,
                high_count: 3,
                scale: 3,
            })
            .is_err());
        dec_bounds.decode_count(2).unwrap();
        dec_bounds
            .decode(Symbol {
                low_count: 0,
                high_count: 1,
                scale: 2,
            })
            .unwrap();
        // Second decode without decode_count fails because cstep was cleared
        assert!(dec_bounds
            .decode(Symbol {
                low_count: 0,
                high_count: 1,
                scale: 2,
            })
            .is_err());

        // 5. ModelS::update_model rejects out-of-range symbols cleanly
        let mut ms_upd = ModelS::new(16, 16, 1, 255).unwrap();
        assert!(ms_upd.update_model(16).is_err());
        assert!(ms_upd.update_model(64).is_err());

        // 6. ModelS::new and ModelB::new reject max_o == i32::MAX without debug overflow
        assert!(ModelS::new(16, 16, i32::MAX, 255).is_err());
        assert!(ModelB::new(16, i32::MAX, 255, -1).is_err());

        // 7. Continuing after normalize_slow_e3_refill UnexpectedEof preserves clow <= ccode <= chigh
        let mut dec_eof = ArithmeticDecoder::new(&[]).unwrap();
        let clow_init = CODER_LIMIT050 + 0x1000_0000;
        let chigh_init = CODER_LIMIT075 + 0x0FFF_FFFF;
        dec_eof.clow = clow_init;
        dec_eof.chigh = chigh_init;
        dec_eof.ccode = clow_init;
        dec_eof.bits_left = 1;
        dec_eof.bit_buf = 0;
        dec_eof.eof_zero_bytes = 512;
        assert_eq!(
            dec_eof.normalize(clow_init, chigh_init),
            Err(AriError::UnexpectedEof)
        );
        assert!(dec_eof.clow <= dec_eof.ccode && dec_eof.ccode <= dec_eof.chigh);
        let _ = decode_equiprobable_bit(&mut dec_eof);

        // 8. R5: ArithmeticDecoder::decode rejects scale mismatch and clears cstep
        let mut dec_scale = ArithmeticDecoder::new(&[0u8; 8]).unwrap();
        dec_scale.decode_count(2).unwrap();
        assert!(dec_scale
            .decode(Symbol {
                low_count: 0,
                high_count: 1,
                scale: 999,
            })
            .is_err());
        assert!(dec_scale
            .decode(Symbol {
                low_count: 0,
                high_count: 1,
                scale: 2,
            })
            .is_err());

        // 9. R6: ModelS::set_exclusion_mask overwrites cleanly without panicking
        let mut ms_reexcl = ModelS::new(8, 8, 1, 255).unwrap();
        ms_reexcl.exclude_symbols(3);
        ms_reexcl.set_exclusion_mask(0, 8);
        assert_eq!(ms_reexcl.sb_mask, 0);
        assert_eq!(ms_reexcl.sb0_count, 8);

        // 10. R7: ModelS::encode restores state on mid-escape error
        let mut ms_err = ModelS::new(8, 8, 1, 255).unwrap();
        let mut enc_err = ArithmeticEncoder::new();
        ms_err.encode(&mut enc_err, 2).unwrap();
        ms_err.shift_context(1).unwrap();
        ms_err.exclude_symbols(1);
        let saved = (ms_err.current_order, ms_err.sb_mask, ms_err.sb0_count);
        assert!(ms_err.encode(&mut enc_err, 99).is_err());
        assert_eq!(
            (ms_err.current_order, ms_err.sb_mask, ms_err.sb0_count),
            saved
        );
        let mut ms_err2 = ModelS::new(8, 8, 1, 255).unwrap();
        ms_err2.exclude_symbols(1);
        let saved2 = (ms_err2.current_order, ms_err2.sb_mask, ms_err2.sb0_count);
        assert_eq!(ms_err2.encode(&mut enc_err, 2), Err(AriError::EncExcluded));
        assert_eq!(
            (ms_err2.current_order, ms_err2.sb_mask, ms_err2.sb0_count),
            saved2
        );

        // 11. D2: ModelS encode_large / decode_large preserve prior exclusion state on error
        let mut ms_lg = ModelS::new(128, 8, 1, 255).unwrap();
        let mut enc_lg = ArithmeticEncoder::new();
        ms_lg.encode(&mut enc_lg, 5).unwrap();
        ms_lg.shift_context(1).unwrap();
        ms_lg.exclude_symbols(10);
        let saved_lg = (ms_lg.current_order, ms_lg.sb0_count, ms_lg.scoreboard.clone());
        assert_eq!(ms_lg.encode(&mut enc_lg, 20), Err(AriError::EncExcluded));
        assert_eq!(
            (ms_lg.current_order, ms_lg.sb0_count, ms_lg.scoreboard.clone()),
            saved_lg
        );
        let mut dec_lg_eof = ArithmeticDecoder::new(&[]).unwrap();
        dec_lg_eof.clow = 0;
        dec_lg_eof.chigh = 0;
        dec_lg_eof.ccode = 0;
        dec_lg_eof.eof_zero_bytes = 512;
        dec_lg_eof.eof_e12_bits = 40;
        assert_eq!(ms_lg.decode(&mut dec_lg_eof), Err(AriError::UnexpectedEof));
        assert_eq!(
            (ms_lg.current_order, ms_lg.sb0_count, ms_lg.scoreboard.clone()),
            saved_lg
        );

        // 12. PA-1: decode_equiprobable_bit clears cstep/cscale and rejects bad decoder bounds
        let mut enc_eq = ArithmeticEncoder::new();
        encode_equiprobable_bit(&mut enc_eq, 0).unwrap();
        enc_eq
            .encode(Symbol {
                low_count: 0,
                high_count: 1,
                scale: 2,
            })
            .unwrap();
        let eq_bytes = enc_eq.finalize().unwrap();
        let mut dec_eq = ArithmeticDecoder::new(&eq_bytes).unwrap();
        dec_eq.decode_count(2).unwrap();
        assert_eq!(decode_equiprobable_bit(&mut dec_eq), Ok(0));
        assert_eq!(
            dec_eq.decode(Symbol {
                low_count: 0,
                high_count: 1,
                scale: 2,
            }),
            Err(AriError::Corrupted)
        );
        dec_eq.clow = 10;
        dec_eq.chigh = 5;
        assert_eq!(decode_equiprobable_bit(&mut dec_eq), Err(AriError::Corrupted));

        // 13. PA-2: ModelS::convert_symbol_to_int rejects uninitialized totals, bad scale, and count >= scale
        let mut ms_pa2 = ModelS::new(4, 2, 1, 255).unwrap();
        assert_eq!(ms_pa2.convert_symbol_to_int(0, 1), Err(AriError::Corrupted));
        let sc_pa2 = ms_pa2.get_symbol_scale().unwrap();
        assert_eq!(
            ms_pa2.convert_symbol_to_int(sc_pa2, sc_pa2),
            Err(AriError::Corrupted)
        );
        assert_eq!(
            ms_pa2.convert_symbol_to_int(0, sc_pa2 + 1),
            Err(AriError::Corrupted)
        );
        assert_eq!(ms_pa2.current_order, ms_pa2.max_order);
        let mut enc_pa2 = ArithmeticEncoder::new();
        ms_pa2.encode(&mut enc_pa2, 2).unwrap();
        let sc_pa2_ne = ms_pa2.get_symbol_scale().unwrap();
        assert_eq!(
            ms_pa2.convert_symbol_to_int(sc_pa2_ne + 100, sc_pa2_ne + 200),
            Err(AriError::Corrupted)
        );
        assert_eq!(
            ms_pa2.convert_symbol_to_int(sc_pa2_ne, sc_pa2_ne),
            Err(AriError::Corrupted)
        );
        assert_eq!(ms_pa2.current_order, ms_pa2.max_order);
    }

    #[test]
    fn lazy_eof_and_wave2_encoder_invariants() {
        // 1. fill_bit_reservoir enforces exact C++ eof_zero_bytes > 512 even when bits_left > 0.
        let mut dec_eof = ArithmeticDecoder::new(&[]).unwrap();
        dec_eof.bits_left = 40;
        dec_eof.bit_buf = 0;
        dec_eof.eof_zero_bytes = 512;
        assert_eq!(dec_eof.fill_bit_reservoir(), Err(AriError::UnexpectedEof));
        assert_eq!(dec_eof.eof_zero_bytes, 513);

        // 2. normalize_slow stays strictly lazy when bits_left >= k + e3 (does not pull from data).
        let data = [0xA5u8; 32];
        let mut dec_lazy = ArithmeticDecoder::new(&data).unwrap();
        let clow = 0x1000_0000u32;
        let chigh = 0x1FFF_FFFFu32;
        let k = (((clow ^ chigh) << 1) | 1).leading_zeros();
        let clow_k = (clow << k) & MASK100;
        let chigh_k = (!((!chigh) << k)) & MASK100;
        let e3 = (((!clow_k) | chigh_k) << 2 | 3).leading_zeros();
        let total = (k + e3) as i32;
        assert!(total < 31);
        dec_lazy.clow = clow;
        dec_lazy.chigh = chigh;
        dec_lazy.ccode = 0x1234_5678;
        dec_lazy.bit_buf = 0xF0E1_D2C3_B4A5_9687;
        dec_lazy.bits_left = total;
        dec_lazy.pos = 8;
        dec_lazy.eof_zero_bytes = 0;
        dec_lazy.normalize_slow(clow, chigh).unwrap();
        assert_eq!(dec_lazy.pos, 8);
        assert_eq!(dec_lazy.eof_zero_bytes, 0);
        assert_eq!(dec_lazy.bits_left, 0);

        // 3. ArithmeticEncoder::normalize_slow simplified packing matches explicit reference.
        for &nr in &[0u32, 1, 31, 32] {
            for &k in &[0u32, 1, 2, 15, 31] {
                for &first_bit in &[0u64, 1] {
                    let rem = k.wrapping_sub(1) & 31;
                    let tail_patterns: &[u64] = if rem == 0 {
                        &[0]
                    } else {
                        let max_tail = (1u64 << rem) - 1;
                        if max_tail > 1 {
                            &[0, 1, 0x2AAA_AAAA]
                        } else {
                            &[0, 1]
                        }
                    };
                    for &raw_tail in tail_patterns {
                        let tail = raw_tail & ((1u64 << rem) - 1);
                        let bits = (first_bit << rem) | tail;
                        let top_part = (1u64 << nr) - (first_bit ^ 1);
                        let fast = (top_part << rem) | (bits ^ (first_bit << rem));
                        let nr_fill = ((1u64 << nr) - 1) & first_bit.wrapping_sub(1);
                        let reference = (((first_bit << nr) | nr_fill) << rem) | tail;
                        assert_eq!(fast, reference, "nr={nr} k={k} first_bit={first_bit}");
                    }
                }
            }
        }

        // 4. FlatModelS2::encode_ctx2_fast matches ModelS across cu = 0..=15 (incl. 7->8 split).
        let mut flat = FlatModelS2::new(16, 4, 255).unwrap();
        let mut ref_m = ModelS::new(16, 4, 2, 255).unwrap();
        let mut enc_f = ArithmeticEncoder::new();
        let mut enc_r = ArithmeticEncoder::new();
        for &sym in &[0i32, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15] {
            for rep in 0..(if sym < 8 { 20 } else { 15 }) {
                let s = (sym + (rep & 1)) & 15;
                flat.encode_ctx2_fast(&mut enc_f, 1, 2, 0, 16, s).unwrap();
                ref_m.shift_context(1).unwrap();
                ref_m.shift_context(2).unwrap();
                ref_m.encode(&mut enc_r, s).unwrap();
            }
        }
        assert_eq!(enc_f.finalize().unwrap(), enc_r.finalize().unwrap());

        // Stress high lane counts near 254 for lo-only SWAR (cu <= 7) and fallback (cu >= 8).
        let mut flat_hi = FlatModelS2::new(16, 2, 255).unwrap();
        let mut ref_hi = ModelS::new(16, 2, 2, 255).unwrap();
        let mut enc_fh = ArithmeticEncoder::new();
        let mut enc_rh = ArithmeticEncoder::new();
        for round in 0..240 {
            let s = round % 16;
            flat_hi.encode_ctx2_fast(&mut enc_fh, 0, 0, 0, 16, s).unwrap();
            ref_hi.shift_context(0).unwrap();
            ref_hi.shift_context(0).unwrap();
            ref_hi.encode(&mut enc_rh, s).unwrap();
        }
        assert_eq!(enc_fh.finalize().unwrap(), enc_rh.finalize().unwrap());

        // Directly saturate counts[0..16] to 250 so 4*500 approaches the u16 SWAR lane bound safely.
        let mut flat_sat = FlatModelS2::new(16, 2, 255).unwrap();
        let mut ref_sat = ModelS::new(16, 2, 2, 255).unwrap();
        for s in 0..16i32 {
            let node = &mut flat_sat.nodes_order2[0];
            node.counts[s as usize] = 250;
            node.total_count += 250;
            node.nonzero_mask |= 1u16 << s;
            node.nonzero_count += 1;
            node.max_count = 250;
            ref_sat.shift_context(0).unwrap();
            ref_sat.shift_context(0).unwrap();
            for _ in 0..250 {
                ref_sat.update_model(s).unwrap();
            }
        }
        let mut enc_fs = ArithmeticEncoder::new();
        let mut enc_rs = ArithmeticEncoder::new();
        for s in 0..16i32 {
            flat_sat.encode_ctx2_fast(&mut enc_fs, 0, 0, 0, 16, s).unwrap();
            ref_sat.shift_context(0).unwrap();
            ref_sat.shift_context(0).unwrap();
            ref_sat.encode(&mut enc_rs, s).unwrap();
        }
        assert_eq!(enc_fs.finalize().unwrap(), enc_rs.finalize().unwrap());
    }
}

