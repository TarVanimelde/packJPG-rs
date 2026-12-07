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
pub(crate) const RECIP_MAX: usize = 2048;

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
    packed: [u64; RECIP_MAX + 1],
}

impl RecipTable {
    fn new() -> Self {
        let mut packed = [0u64; RECIP_MAX + 1];
        for (d, slot) in packed.iter_mut().enumerate().skip(1) {
            let k = 31 - (d as u32).leading_zeros();
            let sh = 32 + k;
            let m = (1u64 << sh).div_ceil(d as u64);
            *slot = (m << 6) | u64::from(sh as u8);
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
        ((u64::from(n) * (entry >> 6)) >> (entry & 63)) as u32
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

    #[inline(always)]
    pub fn write_bits(&mut self, val: u64, count: u32) -> Result<(), AriError> {
        debug_assert!((1..=63).contains(&count));
        debug_assert!(val < (1u64 << count));
        let used = u32::from(self.bits_used);
        if used + count < 64 {
            self.bit_buf = (self.bit_buf << count) | val;
            self.bits_used = (used + count) as u8;
        } else {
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
        }
        Ok(())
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
        clow_local: u32,
        bits: u64,
        k: u32,
    ) -> Result<(), AriError> {
        let first = (clow_local >> 30) & 1;
        if first == 0 {
            self.bitwriter.write_bit::<0>()?;
            self.bitwriter.write_n_one_bits(self.nrbits)?;
        } else {
            self.bitwriter.write_bit::<1>()?;
            self.bitwriter.write_n_zero_bits(self.nrbits)?;
        }
        self.nrbits = 0;
        if k > 1 {
            let rem = k - 1;
            self.bitwriter
                .write_bits(bits & ((1u64 << rem) - 1), rem)?;
        }
        Ok(())
    }

    #[inline(always)]
    fn normalize(&mut self, clow_local: u32, chigh_local: u32) -> Result<(), AriError> {
        if ((clow_local ^ chigh_local) & CODER_LIMIT050) != 0
            && ((clow_local & !chigh_local) & CODER_LIMIT025) == 0
        {
            self.clow = clow_local;
            self.chigh = chigh_local;
            return Ok(());
        }
        self.normalize_slow(clow_local, chigh_local)
    }

    #[inline(never)]
    fn normalize_slow(&mut self, mut clow_local: u32, mut chigh_local: u32) -> Result<(), AriError> {
        if ((clow_local ^ chigh_local) & CODER_LIMIT050) == 0 {
            let k = (((clow_local ^ chigh_local) << 1) | 1).leading_zeros();
            let bits = u64::from(clow_local >> (31 - k));
            if self.nrbits == 0 {
                self.bitwriter.write_bits(bits, k)?;
            } else if self.nrbits <= 32 {
                let nr = self.nrbits as u32;
                let rem = k - 1;
                let tail = bits & ((1u64 << rem) - 1);
                let combined = if ((clow_local >> 30) & 1) == 0 {
                    (((1u64 << nr) - 1) << rem) | tail
                } else {
                    (1u64 << (nr + rem)) | tail
                };
                self.nrbits = 0;
                self.bitwriter.write_bits(combined, nr + k)?;
            } else {
                self.flush_nrbits_and_tail(clow_local, bits, k)?;
            }
            clow_local = (clow_local << k) & MASK100;
            chigh_local = ((chigh_local << k) | ((1u32 << k) - 1)) & MASK100;
        }

        if ((clow_local & !chigh_local) & CODER_LIMIT025) != 0 {
            let e3 = (((!clow_local) | chigh_local) << 2 | 3).leading_zeros();
            self.nrbits += u64::from(e3);
            clow_local = (clow_local << e3) & (CODER_LIMIT050 - 1);
            chigh_local = ((chigh_local << e3) | ((1u32 << e3) - 1) | CODER_LIMIT050) & MASK100;
        }

        self.clow = clow_local;
        self.chigh = chigh_local;
        Ok(())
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
        let (clow_local, chigh_local) = if bit == 0 {
            (clow_base, clow_base + split - 1)
        } else {
            (clow_base + split, clow_base + (cstep * scale) - 1)
        };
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
            recip: recip_table(),
        };
        dec.ccode = dec.read_bits(CODER_USE_BITS as i32)?;
        Ok(dec)
    }

    #[cold]
    #[inline(never)]
    fn fill_bit_reservoir(&mut self) -> Result<(), AriError> {
        let rem = &self.data[self.pos..];
        if rem.len() >= 8 {
            let n = ((64 - self.bits_left) / 8) as usize;
            for &b in &rem[..n] {
                self.bit_buf = (self.bit_buf << 8) | u64::from(b);
            }
            self.pos += n;
            self.bits_left += (n as i32) * 8;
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
            self.bit_buf = (self.bit_buf << 8) | u64::from(next_b);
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
        self.bits_left -= k;
        let mask = (1u32 << (k as u32)) - 1;
        Ok(((self.bit_buf >> (self.bits_left as u32)) as u32) & mask)
    }

    #[inline(always)]
    fn normalize(
        &mut self,
        mut clow_local: u32,
        mut chigh_local: u32,
        mut ccode_local: u32,
    ) -> Result<(), AriError> {
        if ((clow_local ^ chigh_local) & CODER_LIMIT050) == 0 {
            let k = (((clow_local ^ chigh_local) << 1) | 1).leading_zeros();
            if self.eof_zero_bytes > 8 {
                self.eof_e12_bits = self.eof_e12_bits.saturating_add(k);
                if self.eof_e12_bits > 64 {
                    return Err(AriError::UnexpectedEof);
                }
            }
            clow_local = (clow_local << k) & MASK100;
            chigh_local = ((chigh_local << k) | ((1u32 << k) - 1)) & MASK100;
            ccode_local = ((ccode_local << k) | self.read_bits(k as i32)?) & MASK100;
        }

        if ((clow_local & !chigh_local) & CODER_LIMIT025) != 0 {
            debug_assert!(clow_local <= ccode_local && ccode_local <= chigh_local);
            let e3 = (((!clow_local) | chigh_local) << 2 | 3).leading_zeros();
            let bits = self.read_bits(e3 as i32)?;
            clow_local = (clow_local << e3) & (CODER_LIMIT050 - 1);
            chigh_local = ((chigh_local << e3) | ((1u32 << e3) - 1) | CODER_LIMIT050) & MASK100;
            ccode_local =
                (ccode_local & CODER_LIMIT050) | ((ccode_local << e3) & (CODER_LIMIT050 - 1)) | bits;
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
            return Err(AriError::Corrupted);
        }
        let cstep = self.recip.div_u32((self.chigh - self.clow) + 1, scale);
        if cstep == 0 {
            return Err(AriError::Corrupted);
        }
        self.cstep = cstep;

        let count = (self.ccode - self.clow) / cstep;
        if count >= scale {
            return Err(AriError::Corrupted);
        }
        Ok(count)
    }

    #[inline(always)]
    pub fn decode(&mut self, dec_or_unused: Symbol) -> Result<(), AriError> {
        let s = dec_or_unused;
        if self.cstep == 0 || s.low_count >= s.high_count || s.high_count > s.scale {
            return Err(AriError::Corrupted);
        }

        let ccode_local = self.ccode;
        let clow_base = self.clow;
        let chigh_local = clow_base + (self.cstep * s.high_count) - 1;
        let clow_local = clow_base + (self.cstep * s.low_count);

        if ccode_local < clow_local || ccode_local > chigh_local {
            return Err(AriError::Corrupted);
        }

        self.normalize(clow_local, chigh_local, ccode_local)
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
    pub(crate) fn finish_decode_offsets(&mut self, lo_off: u32, hi_off: u32) -> Result<(), AriError> {
        let clow_base = self.clow;
        let clow_local = clow_base + lo_off;
        let chigh_local = clow_base + hi_off - 1;
        let ccode_local = self.ccode;
        if ccode_local < clow_local || ccode_local > chigh_local {
            return Err(AriError::Corrupted);
        }
        self.normalize(clow_local, chigh_local, ccode_local)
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
        let ccode_local = self.ccode;
        debug_assert!(ccode_local >= clow_local && ccode_local <= chigh_local);
        self.normalize(clow_local, chigh_local, ccode_local)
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
        let (bit, clow_local, chigh_local) = if diff < split {
            (0u8, clow_base, clow_base + split - 1)
        } else {
            (1u8, clow_base + split, clow_base + scale_span - 1)
        };
        self.normalize(clow_local, chigh_local, self.ccode)?;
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
        let max_order_i = max_o + 1;
        if !(0..8).contains(&max_order_i)
            || max_s <= 0
            || max_s > 65535
            || max_c < 0
            || (max_order_i >= 2 && max_c == 0)
            || c_lim <= 1
            || c_lim > 65535
        {
            return Err(AriError::InvalidModelSConfig);
        }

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

        for i in (2..=self.max_order).rev() {
            let parent = self.contexts[i - 1] as usize;
            self.contexts[i] = self.step_link(parent, cu, i < self.max_order)?;
        }
        Ok(())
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
    pub fn set_exclusion_mask(&mut self, mask: u64, sb0_count: usize) {
        debug_assert!(self.use_bitmask);
        debug_assert!(self.sb_mask == 0);
        self.sb_mask = mask;
        self.sb0_count = sb0_count;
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
        } else if local_symb == added {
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
        loop {
            let (esc, sym) = self.convert_int_to_symbol(c)?;
            enc.encode(sym)?;
            if !esc {
                break;
            }
        }
        self.update_model(c)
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
        let cu = c as usize;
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
    }

    #[cold]
    #[inline(never)]
    fn decode_large(&mut self, dec: &mut ArithmeticDecoder<'_>) -> Result<u16, AriError> {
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
    }

    #[inline]
    pub fn decode(&mut self, dec: &mut ArithmeticDecoder<'_>) -> Result<u16, AriError> {
        if !self.use_bitmask {
            return self.decode_large(dec);
        }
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
    }
}

#[derive(Clone, Copy)]
struct FlatSNode {
    counts: [u16; 16],
    total_count: u32,
    nonzero_mask: u16,
    max_count: u16,
    nonzero_count: u16,
}

impl FlatSNode {
    const ZERO: Self = Self {
        counts: [0; 16],
        total_count: 0,
        nonzero_mask: 0,
        max_count: 0,
        nonzero_count: 0,
    };

    #[inline(never)]
    fn rescale(&mut self) {
        let mut m = self.nonzero_mask;
        let mut new_total = 0u32;
        let mut new_mask = 0u16;
        let mut new_nz = 0u16;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            let v = self.counts[i & 15] >> 1;
            self.counts[i & 15] = v;
            new_total += u32::from(v);
            let nz = u16::from(v != 0);
            new_mask |= nz << i;
            new_nz += nz;
        }
        self.total_count = new_total;
        self.nonzero_mask = new_mask;
        self.max_count >>= 1;
        self.nonzero_count = new_nz;
    }

    #[inline(always)]
    fn increment(&mut self, sym: usize, max_count_limit: u16) {
        let c = &mut self.counts[sym & 15];
        *c += 1;
        let updated = *c;
        self.total_count += 1;
        if updated == 1 {
            self.nonzero_mask |= 1u16 << (sym & 15);
            self.nonzero_count += 1;
        }
        if updated > self.max_count {
            self.max_count = updated;
        }
        if updated == max_count_limit {
            self.rescale();
        }
    }
}

pub struct FlatModelS2 {
    max_symbol: usize,
    max_context: usize,
    max_count: u16,
    nodes: Vec<FlatSNode>,
}

impl FlatModelS2 {
    pub fn new(max_s: i32, max_c: i32, c_lim: i32) -> Result<Self, AriError> {
        if !(1..=16).contains(&max_s) || !(1..=64).contains(&max_c) || !(2..=65535).contains(&c_lim)
        {
            return Err(AriError::InvalidModelSConfig);
        }
        let max_symbol = max_s as usize;
        let max_context = max_c as usize;
        let total = 2 + max_context + max_context * max_context;
        let mut nodes = Vec::new();
        nodes
            .try_reserve_exact(total)
            .map_err(|_| AriError::OutOfMemory)?;
        nodes.resize(total, FlatSNode::ZERO);

        let null_node = &mut nodes[0];
        null_node.counts[..max_symbol].fill(1);
        null_node.total_count = max_symbol as u32;
        null_node.nonzero_mask = ((1u32 << max_symbol) - 1) as u16;
        null_node.max_count = 1;
        null_node.nonzero_count = max_symbol as u16;

        Ok(Self {
            max_symbol,
            max_context,
            max_count: c_lim as u16,
            nodes,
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
            let node = self.nodes[idx3];
            let node_nz = node.nonzero_mask;
            let active_mask = node_nz & !mask;
            if active_mask != 0 {
                let (added, curr_total) = if active_mask == node_nz {
                    (usize::from(node.nonzero_count), node.total_count)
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
                let esc_prob = ModelS::calc_esc_prob(sb0, added, node.max_count);
                if esc_prob == 0 {
                    return Err(AriError::EncNullOrder);
                }
                enc.encode_unchecked(curr_total, curr_total + esc_prob, curr_total + esc_prob)?;
                mask |= node_nz;
                sb0 -= added;
            }
        }

        let idx2 = 2 + c2u;
        let mut hit_order = 0usize;
        for (order, node_idx) in [(2usize, idx2), (1usize, 1usize), (0usize, 0usize)] {
            let node = self.nodes[node_idx];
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
                    (usize::from(node.nonzero_count), node.total_count, before)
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
                let esc_prob = ModelS::calc_esc_prob(sb0, added, node.max_count);
                let high_count = curr_total - before;
                let low_count = high_count - c_cnt;
                enc.encode_unchecked(low_count, high_count, curr_total + esc_prob)?;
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
                (usize::from(node.nonzero_count), node.total_count)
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
            let esc_prob = ModelS::calc_esc_prob(sb0, added, node.max_count);
            if esc_prob == 0 {
                return Err(AriError::EncNullOrder);
            }
            enc.encode_unchecked(curr_total, curr_total + esc_prob, curr_total + esc_prob)?;
            mask |= node_nz;
            sb0 -= added;
        }

        if hit_order <= 1 {
            self.nodes[1].increment(cu, self.max_count);
        }
        self.nodes[idx2].increment(cu, self.max_count);
        self.nodes[idx3].increment(cu, self.max_count);
        Ok(())
    }

    #[inline(never)]
    pub fn encode_ctx2(
        &mut self,
        enc: &mut ArithmeticEncoder,
        c1: i32,
        c2: i32,
        excl_mask: u16,
        excl_sb0: usize,
        c: i32,
    ) -> Result<(), AriError> {
        if c1 < 0 || (c1 as usize) >= self.max_context || c2 < 0 || (c2 as usize) >= self.max_context
        {
            return Err(AriError::Corrupted);
        }
        if c < 0 || (c as usize) >= self.max_symbol {
            return Err(AriError::EncRange);
        }
        let cu = c as usize;
        let c1u = c1 as usize;
        let c2u = c2 as usize;
        let idx3 = 2 + self.max_context + c1u * self.max_context + c2u;
        let node = &mut self.nodes[idx3];
        let node_nz = node.nonzero_mask;
        if ((node_nz >> cu) & 1) != 0 {
            if ((excl_mask >> cu) & 1) != 0 {
                return Err(AriError::EncExcluded);
            }
            let active_mask = node_nz & !excl_mask;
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
                (usize::from(node.nonzero_count), node.total_count, before)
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
            let esc_prob = ModelS::calc_esc_prob(excl_sb0, added, node.max_count);
            let high_count = curr_total - before;
            let low_count = high_count - c_cnt;
            enc.encode_unchecked(low_count, high_count, curr_total + esc_prob)?;
            node.increment(cu, self.max_count);
            return Ok(());
        }
        self.encode_ctx2_fallback(enc, c2u, idx3, excl_mask, excl_sb0, cu)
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
        let idx2 = 2 + c2u;
        let mut hit_order = 0usize;
        let mut decoded = 0u16;
        for (order, node_idx) in [(2usize, idx2), (1usize, 1usize), (0usize, 0usize)] {
            let node = self.nodes[node_idx];
            let node_nz = node.nonzero_mask;
            let active_mask = node_nz & !mask;
            if active_mask == 0 {
                if order == 0 {
                    return Err(AriError::Corrupted);
                }
                continue;
            }
            let (added, curr_total) = if active_mask == node_nz {
                (usize::from(node.nonzero_count), node.total_count)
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
            let esc_prob = ModelS::calc_esc_prob(sb0, added, node.max_count);
            let scale = curr_total + esc_prob;
            let (cstep, diff) = dec.prepare_step(scale)?;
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
            self.nodes[1].increment(sym_u, self.max_count);
        }
        self.nodes[idx2].increment(sym_u, self.max_count);
        self.nodes[idx3].increment(sym_u, self.max_count);
        Ok(decoded)
    }

    #[inline(never)]
    pub fn decode_ctx2(
        &mut self,
        dec: &mut ArithmeticDecoder<'_>,
        c1: i32,
        c2: i32,
        excl_mask: u16,
        excl_sb0: usize,
    ) -> Result<u16, AriError> {
        if c1 < 0 || (c1 as usize) >= self.max_context || c2 < 0 || (c2 as usize) >= self.max_context
        {
            return Err(AriError::Corrupted);
        }
        let c1u = c1 as usize;
        let c2u = c2 as usize;
        let idx3 = 2 + self.max_context + c1u * self.max_context + c2u;
        let node = &mut self.nodes[idx3];
        let node_nz = node.nonzero_mask;
        let active_mask = node_nz & !excl_mask;
        if active_mask == 0 {
            return self.decode_ctx2_fallback(dec, c2u, idx3, excl_mask, excl_sb0);
        }
        let (added, curr_total) = if active_mask == node_nz {
            (usize::from(node.nonzero_count), node.total_count)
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
        let esc_prob = ModelS::calc_esc_prob(excl_sb0, added, node.max_count);
        let scale = curr_total + esc_prob;
        let (cstep, diff) = dec.prepare_step(scale)?;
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

        let mut hi = total_off;
        let mut m = active_mask;
        if (m & 1) != 0 {
            let lo0 = hi - cstep * u32::from(node.counts[0]);
            if diff >= lo0 {
                dec.finish_decode_offsets_unchecked(lo0, hi)?;
                node.increment(0, self.max_count);
                return Ok(0);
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
        node.increment(sym_u, self.max_count);
        Ok(sym_u as u16)
    }

    pub fn flush_model(&mut self) {
        for node in &mut self.nodes[1..] {
            if node.total_count != 0 {
                node.rescale();
            }
        }
    }
}

#[derive(Clone, Copy)]
struct FlatBNode {
    counts0: u16,
    counts1: u16,
}

impl FlatBNode {
    const ZERO: Self = Self {
        counts0: 0,
        counts1: 0,
    };
    const INIT: Self = Self {
        counts0: 1,
        counts1: 1,
    };

    #[inline(always)]
    fn scale(self) -> u32 {
        u32::from(self.counts0) + u32::from(self.counts1)
    }

    #[inline(always)]
    fn rescale(&mut self) {
        self.counts0 = (self.counts0 >> 1).max(1);
        self.counts1 = (self.counts1 >> 1).max(1);
    }

    #[inline(always)]
    fn update_and_rescale(&mut self, bit: u8, max_count: u16) {
        let updated = if bit == 0 {
            self.counts0 += 1;
            self.counts0
        } else {
            self.counts1 += 1;
            self.counts1
        };
        if updated >= max_count {
            self.rescale();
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
        if c_lim <= 1 || c_lim > 65535 {
            return Err(AriError::InvalidModelBConfig);
        }
        Ok(Self {
            node: FlatBNode::INIT,
            max_count: c_lim as u16,
        })
    }

    #[inline]
    pub fn encode(&mut self, enc: &mut ArithmeticEncoder, bit: u8) -> Result<(), AriError> {
        enc.encode_binary(u32::from(self.node.counts0), self.node.scale(), bit)?;
        self.node.update_and_rescale(bit, self.max_count);
        Ok(())
    }

    #[inline]
    pub fn decode(&mut self, dec: &mut ArithmeticDecoder<'_>) -> Result<u8, AriError> {
        let bit = dec.decode_binary(u32::from(self.node.counts0), self.node.scale())?;
        self.node.update_and_rescale(bit, self.max_count);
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
        if c_lim <= 1 || c_lim > 65535 || N == 0 {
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
        if ctx < 0 || (ctx as usize) >= N {
            return Err(AriError::Corrupted);
        }
        let node = &mut self.nodes[ctx as usize];
        enc.encode_binary(u32::from(node.counts0), node.scale(), bit)?;
        node.update_and_rescale(bit, self.max_count);
        Ok(())
    }

    #[inline]
    pub fn decode_ctx(
        &mut self,
        dec: &mut ArithmeticDecoder<'_>,
        ctx: i32,
    ) -> Result<u8, AriError> {
        if ctx < 0 || (ctx as usize) >= N {
            return Err(AriError::Corrupted);
        }
        let node = &mut self.nodes[ctx as usize];
        let bit = dec.decode_binary(u32::from(node.counts0), node.scale())?;
        node.update_and_rescale(bit, self.max_count);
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
        if dim0 == 0 || c_lim <= 1 || c_lim > 65535 {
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
        if c0 < 0 || c1 < 0 || (c1 as usize) >= 16 {
            return Err(AriError::Corrupted);
        }
        let idx = ((c0 as usize) << 4) | (c1 as usize);
        let Some(node) = self.nodes.get_mut(idx) else {
            return Err(AriError::Corrupted);
        };
        enc.encode_binary(u32::from(node.counts0), node.scale(), bit)?;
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
        if c0 < 0 || c1 < 0 || (c1 as usize) >= 16 {
            return Err(AriError::Corrupted);
        }
        let idx = ((c0 as usize) << 4) | (c1 as usize);
        let Some(node) = self.nodes.get_mut(idx) else {
            return Err(AriError::Corrupted);
        };
        let bit = dec.decode_binary(u32::from(node.counts0), node.scale())?;
        node.update_and_rescale(bit, self.max_count);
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
        if dim_bits > 6 || !(2..=65535).contains(&c_lim) {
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
        if c1 < 0
            || (c1 as usize) > self.dim_mask
            || c2 < 0
            || (c2 as usize) > self.dim_mask
            || c3 < 0
            || (c3 as usize) >= 16
        {
            return Err(AriError::Corrupted);
        }
        let idx = ((((c1 as usize) << self.dim_bits) | (c2 as usize)) << 4) | (c3 as usize);
        if self.nodes[idx].counts0 == 0 {
            self.init_node(idx)?;
        }
        let node = &mut self.nodes[idx];
        enc.encode_binary(u32::from(node.counts0), node.scale(), bit)?;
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
        if c1 < 0
            || (c1 as usize) > self.dim_mask
            || c2 < 0
            || (c2 as usize) > self.dim_mask
            || c3 < 0
            || (c3 as usize) >= 16
        {
            return Err(AriError::Corrupted);
        }
        let idx = ((((c1 as usize) << self.dim_bits) | (c2 as usize)) << 4) | (c3 as usize);
        if self.nodes[idx].counts0 == 0 {
            self.init_node(idx)?;
        }
        let node = &mut self.nodes[idx];
        let bit = dec.decode_binary(u32::from(node.counts0), node.scale())?;
        node.update_and_rescale(bit, self.max_count);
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
        let max_order_i = max_o + 1;
        if !(0..8).contains(&max_order_i)
            || max_c < 0
            || (max_order_i >= 2 && max_c == 0)
            || c_lim <= 1
            || c_lim > 65535
        {
            return Err(AriError::InvalidModelBConfig);
        }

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
            self.contexts[i] = child;
        }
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

#[inline]
pub fn decode_equiprobable_bit(dec: &mut ArithmeticDecoder<'_>) -> Result<u8, AriError> {
    debug_assert!(dec.chigh >= dec.clow && dec.ccode >= dec.clow && dec.ccode <= dec.chigh);
    let clow_base = dec.clow;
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
    dec.normalize(clow_local, chigh_local, dec.ccode)?;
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
        for d in 1..=(RECIP_MAX as u32) {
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
        // Fallback > RECIP_MAX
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
        for d in 1..=(RECIP_MAX as u32) {
            let entry = rt.packed_entry(d).expect("d in 1..=RECIP_MAX must have packed entry");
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
        assert!(rt.packed_entry((RECIP_MAX as u32) + 1).is_none());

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
                    dec.normalize(clow_init, chigh_init, ccode_init).unwrap();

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
}
