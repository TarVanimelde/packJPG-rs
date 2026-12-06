use crate::error::{CodecError, StageId};

pub const CODER_USE_BITS: u32 = 31;
pub const CODER_LIMIT100: u32 = 1u32 << CODER_USE_BITS;
pub const CODER_LIMIT025: u32 = CODER_LIMIT100 / 4;
pub const CODER_LIMIT050: u32 = (CODER_LIMIT100 / 4) * 2;
pub const CODER_LIMIT075: u32 = (CODER_LIMIT100 / 4) * 3;
pub const CODER_MAXSCALE: u32 = CODER_LIMIT025 - 1;

const NONE: u32 = u32::MAX;
const K_IMPLICIT_EOF_ZERO_BITS: u64 = 3072;

#[cold]
#[inline(never)]
fn err_corrupted() -> CodecError {
    CodecError::fatal(StageId::None, "corrupted arithmetic stream")
}

#[cold]
#[inline(never)]
fn err_eof() -> CodecError {
    CodecError::fatal(StageId::None, "unexpected end of arithmetic stream")
}

#[cold]
#[inline(never)]
fn err_enc_range() -> CodecError {
    CodecError::fatal(StageId::None, "symbol out of range in arithmetic encoder")
}

#[cold]
#[inline(never)]
fn err_enc_excluded() -> CodecError {
    CodecError::fatal(StageId::None, "excluded symbol in arithmetic encoder")
}

#[cold]
#[inline(never)]
fn err_enc_null_order() -> CodecError {
    CodecError::fatal(StageId::None, "cannot escape null order in arithmetic encoder")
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
    curr_byte: u8,
    curr_bit: u8,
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
            curr_byte: 0,
            curr_bit: 0,
        }
    }

    #[inline]
    pub fn with_buffer(data: Vec<u8>) -> Self {
        Self {
            data,
            curr_byte: 0,
            curr_bit: 0,
        }
    }

    #[inline(always)]
    fn emit_byte(&mut self, b: u8) -> Result<(), CodecError> {
        if self.data.len() == self.data.capacity() {
            let grow = self.data.capacity().max(256);
            self.data
                .try_reserve(grow)
                .map_err(|_| CodecError::OutOfMemory)?;
        }
        self.data.push(b);
        Ok(())
    }

    #[inline(always)]
    pub fn write_bit<const BIT: u8>(&mut self) -> Result<(), CodecError> {
        self.curr_byte = (self.curr_byte << 1) | (BIT & 1);
        self.curr_bit += 1;
        if self.curr_bit == 8 {
            let b = self.curr_byte;
            self.curr_byte = 0;
            self.curr_bit = 0;
            self.emit_byte(b)?;
        }
        Ok(())
    }

    pub fn write_n_zero_bits(&mut self, mut n: u64) -> Result<(), CodecError> {
        if n == 0 {
            return Ok(());
        }
        if self.curr_bit > 0 {
            let rem = u64::from(8 - self.curr_bit);
            if n >= rem {
                self.curr_byte <<= rem as u8;
                let b = self.curr_byte;
                self.curr_byte = 0;
                self.curr_bit = 0;
                self.emit_byte(b)?;
                n -= rem;
            } else {
                self.curr_byte <<= n as u8;
                self.curr_bit += n as u8;
                return Ok(());
            }
        }
        let full = usize::try_from(n / 8).map_err(|_| CodecError::OutOfMemory)?;
        if full > 0 {
            self.data
                .try_reserve(full)
                .map_err(|_| CodecError::OutOfMemory)?;
            self.data.resize(self.data.len() + full, 0);
        }
        self.curr_bit = (n % 8) as u8;
        // curr_byte is already 0, so curr_bit trailing zeros are represented cleanly.
        Ok(())
    }

    pub fn write_n_one_bits(&mut self, mut n: u64) -> Result<(), CodecError> {
        if n == 0 {
            return Ok(());
        }
        if self.curr_bit > 0 {
            let rem = u64::from(8 - self.curr_bit);
            if n >= rem {
                let r = rem as u8;
                self.curr_byte = (self.curr_byte << r) | (0xFFu8 >> (8 - r));
                let b = self.curr_byte;
                self.curr_byte = 0;
                self.curr_bit = 0;
                self.emit_byte(b)?;
                n -= rem;
            } else {
                let nu = n as u8;
                self.curr_byte = (self.curr_byte << nu) | (0xFFu8 >> (8 - nu));
                self.curr_bit += nu;
                return Ok(());
            }
        }
        let full = usize::try_from(n / 8).map_err(|_| CodecError::OutOfMemory)?;
        if full > 0 {
            self.data
                .try_reserve(full)
                .map_err(|_| CodecError::OutOfMemory)?;
            self.data.resize(self.data.len() + full, 0xFF);
        }
        let tail = (n % 8) as u8;
        if tail > 0 {
            self.curr_byte = 0xFFu8 >> (8 - tail);
            self.curr_bit = tail;
        }
        Ok(())
    }

    pub fn pad(&mut self) -> Result<(), CodecError> {
        if self.curr_bit > 0 {
            let shift = 8 - self.curr_bit;
            let b = self.curr_byte << shift;
            self.curr_byte = 0;
            self.curr_bit = 0;
            self.emit_byte(b)?;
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
        }
    }

    #[inline]
    pub fn with_buffer(buf: Vec<u8>) -> Self {
        Self {
            bitwriter: ArithmeticBitWriter::with_buffer(buf),
            clow: 0,
            chigh: CODER_LIMIT100 - 1,
            nrbits: 0,
        }
    }

    #[inline(always)]
    pub fn encode(&mut self, s: Symbol) -> Result<(), CodecError> {
        if s.scale == 0 || s.low_count >= s.high_count || s.high_count > s.scale {
            return Err(CodecError::fatal(
                StageId::None,
                "invalid symbol interval in arithmetic encoder",
            ));
        }

        let mut clow_local = self.clow;
        let mut chigh_local = self.chigh;
        let cstep = (chigh_local - clow_local + 1) / s.scale;
        if cstep == 0 {
            return Err(CodecError::fatal(
                StageId::None,
                "symbol scale exceeds arithmetic encoder range",
            ));
        }

        chigh_local = clow_local + (cstep * s.high_count) - 1;
        clow_local += cstep * s.low_count;

        while clow_local >= CODER_LIMIT050 || chigh_local < CODER_LIMIT050 {
            if chigh_local < CODER_LIMIT050 {
                self.bitwriter.write_bit::<0>()?;
                if self.nrbits > 0 {
                    self.bitwriter.write_n_one_bits(self.nrbits)?;
                    self.nrbits = 0;
                }
            } else {
                self.bitwriter.write_bit::<1>()?;
                clow_local -= CODER_LIMIT050;
                chigh_local -= CODER_LIMIT050;
                if self.nrbits > 0 {
                    self.bitwriter.write_n_zero_bits(self.nrbits)?;
                    self.nrbits = 0;
                }
            }
            clow_local <<= 1;
            chigh_local = (chigh_local << 1) + 1;
        }

        while clow_local >= CODER_LIMIT025 && chigh_local < CODER_LIMIT075 {
            self.nrbits += 1;
            clow_local -= CODER_LIMIT025;
            chigh_local -= CODER_LIMIT025;
            clow_local <<= 1;
            chigh_local = (chigh_local << 1) + 1;
        }

        self.clow = clow_local;
        self.chigh = chigh_local;
        Ok(())
    }

    pub fn finalize(mut self) -> Result<Vec<u8>, CodecError> {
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
}

impl<'a> ArithmeticDecoder<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self, CodecError> {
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
        };
        dec.ccode = dec.read_bits(CODER_USE_BITS as i32)?;
        Ok(dec)
    }

    #[cold]
    #[inline(never)]
    fn fill_bit_reservoir(&mut self) -> Result<(), CodecError> {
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
                    return Err(CodecError::fatal(
                        StageId::None,
                        "unexpected end of arithmetic stream",
                    ));
                }
                0
            };
            self.bit_buf = (self.bit_buf << 8) | u64::from(next_b);
            self.bits_left += 8;
        }
        Ok(())
    }

    #[inline(always)]
    fn read_bits(&mut self, k: i32) -> Result<u32, CodecError> {
        debug_assert!((1..=31).contains(&k));
        if self.bits_left < k {
            self.fill_bit_reservoir()?;
        }
        self.bits_left -= k;
        let mask = (1u32 << (k as u32)) - 1;
        Ok(((self.bit_buf >> (self.bits_left as u32)) as u32) & mask)
    }

    #[inline(always)]
    pub fn decode_count(&mut self, scale: u32) -> Result<u32, CodecError> {
        if scale == 0 || self.chigh < self.clow || self.ccode < self.clow || self.ccode > self.chigh
        {
            return Err(err_corrupted());
        }
        let cstep = ((self.chigh - self.clow) + 1) / scale;
        if cstep == 0 {
            return Err(err_corrupted());
        }
        self.cstep = cstep;

        let count = (self.ccode - self.clow) / cstep;
        if count >= scale {
            return Err(err_corrupted());
        }
        Ok(count)
    }

    #[inline(always)]
    pub fn decode(&mut self, dec_or_unused: Symbol) -> Result<(), CodecError> {
        let s = dec_or_unused;
        const MASK100: u32 = CODER_LIMIT100 - 1;
        if self.cstep == 0 || s.low_count >= s.high_count || s.high_count > s.scale {
            return Err(err_corrupted());
        }

        let mut ccode_local = self.ccode;
        let mut clow_local = self.clow;
        let mut chigh_local = clow_local + (self.cstep * s.high_count) - 1;
        clow_local += self.cstep * s.low_count;

        if ccode_local < clow_local || ccode_local > chigh_local {
            return Err(err_corrupted());
        }

        if ((clow_local ^ chigh_local) & CODER_LIMIT050) == 0 {
            let k = (((clow_local ^ chigh_local) << 1) | 1).leading_zeros();
            if self.eof_zero_bytes > 8 {
                self.eof_e12_bits = self.eof_e12_bits.saturating_add(k);
                if self.eof_e12_bits > 64 {
                    return Err(err_eof());
                }
            }
            clow_local = (clow_local << k) & MASK100;
            chigh_local = ((chigh_local << k) | ((1u32 << k) - 1)) & MASK100;
            ccode_local = ((ccode_local << k) | self.read_bits(k as i32)?) & MASK100;
        }

        while clow_local >= CODER_LIMIT025 && chigh_local < CODER_LIMIT075 {
            clow_local -= CODER_LIMIT025;
            chigh_local -= CODER_LIMIT025;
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
}

#[derive(Clone, Copy)]
struct SNode {
    counts_offset: u32,
    links_offset: u32,
    max_count: u16,
    max_symbol: u16,
}

impl Default for SNode {
    fn default() -> Self {
        Self {
            counts_offset: NONE,
            links_offset: NONE,
            max_count: 0,
            max_symbol: 0,
        }
    }
}

pub struct ModelS {
    max_symbol: usize,
    max_context: usize,
    max_order: usize,
    max_count: u16,
    use_bitmask: bool,

    current_order: usize,
    sb0_count: usize,
    totals_end: usize,
    sb_mask: u64,

    totals: Vec<u32>,
    scoreboard: Vec<u8>,
    nodes: Vec<SNode>,
    counts_pool: Vec<u16>,
    links_pool: Vec<u32>,
    contexts: [u32; 8],
}

impl ModelS {
    pub fn new(max_s: i32, max_c: i32, max_o: i32, c_lim: i32) -> Result<Self, CodecError> {
        let max_order_i = max_o + 1;
        if !(0..8).contains(&max_order_i)
            || max_s <= 0
            || max_s > 65535
            || max_c < 0
            || (max_order_i >= 2 && max_c == 0)
            || c_lim <= 1
            || c_lim > 65535
        {
            return Err(CodecError::fatal(
                StageId::None,
                "invalid model_s configuration",
            ));
        }

        let max_symbol = max_s as usize;
        let max_context = max_c as usize;
        let max_order = max_order_i as usize;
        let max_count = c_lim as u16;
        let use_bitmask = max_symbol <= 64;

        let mut totals = Vec::new();
        totals
            .try_reserve_exact(max_symbol + 2)
            .map_err(|_| CodecError::OutOfMemory)?;
        totals.resize(max_symbol + 2, 0);

        let mut scoreboard = Vec::new();
        if !use_bitmask {
            scoreboard
                .try_reserve_exact(max_symbol)
                .map_err(|_| CodecError::OutOfMemory)?;
            scoreboard.resize(max_symbol, 0);
        }

        let mut nodes = Vec::new();
        nodes
            .try_reserve(64)
            .map_err(|_| CodecError::OutOfMemory)?;

        let mut counts_pool = Vec::new();
        counts_pool
            .try_reserve(max_symbol.saturating_mul(16))
            .map_err(|_| CodecError::OutOfMemory)?;

        let mut links_pool = Vec::new();
        links_pool
            .try_reserve(max_context.max(1).saturating_mul(16))
            .map_err(|_| CodecError::OutOfMemory)?;

        let mut m = Self {
            max_symbol,
            max_context,
            max_order,
            max_count,
            use_bitmask,
            current_order: max_order,
            sb0_count: max_symbol,
            totals_end: 1,
            sb_mask: 0,
            totals,
            scoreboard,
            nodes,
            counts_pool,
            links_pool,
            contexts: [0; 8],
        };

        // Node 0: null table (uniform probability 1 for all symbols)
        let null_idx = m.alloc_node(false)?;
        let null_off = u32::try_from(m.counts_pool.len()).map_err(|_| CodecError::OutOfMemory)?;
        m.counts_pool
            .try_reserve(max_symbol)
            .map_err(|_| CodecError::OutOfMemory)?;
        m.counts_pool.resize(m.counts_pool.len() + max_symbol, 1);
        m.nodes[null_idx as usize].counts_offset = null_off;
        m.nodes[null_idx as usize].max_count = 1;
        m.nodes[null_idx as usize].max_symbol = max_symbol as u16;

        // Node 1: start table
        let start_idx = m.alloc_node(max_context > 0)?;
        m.contexts[0] = null_idx;
        m.contexts[1] = start_idx;

        for i in 2..=max_order {
            let created = m.alloc_node(i < max_order)?;
            m.contexts[i] = created;
            let parent_links = m.nodes[m.contexts[i - 1] as usize].links_offset as usize;
            m.links_pool[parent_links] = created;
        }

        Ok(m)
    }

    fn alloc_node(&mut self, with_links: bool) -> Result<u32, CodecError> {
        let idx = u32::try_from(self.nodes.len()).map_err(|_| CodecError::OutOfMemory)?;
        if idx == NONE {
            return Err(CodecError::OutOfMemory);
        }
        let mut node = SNode::default();
        if with_links && self.max_context > 0 {
            let off = u32::try_from(self.links_pool.len()).map_err(|_| CodecError::OutOfMemory)?;
            if off == NONE {
                return Err(CodecError::OutOfMemory);
            }
            self.links_pool
                .try_reserve(self.max_context)
                .map_err(|_| CodecError::OutOfMemory)?;
            self.links_pool
                .resize(self.links_pool.len() + self.max_context, NONE);
            node.links_offset = off;
        }
        self.nodes
            .try_reserve(1)
            .map_err(|_| CodecError::OutOfMemory)?;
        self.nodes.push(node);
        Ok(idx)
    }

    #[cold]
    fn alloc_counts(&mut self, node_idx: usize) -> Result<(), CodecError> {
        let off = u32::try_from(self.counts_pool.len()).map_err(|_| CodecError::OutOfMemory)?;
        if off == NONE {
            return Err(CodecError::OutOfMemory);
        }
        self.counts_pool
            .try_reserve(self.max_symbol)
            .map_err(|_| CodecError::OutOfMemory)?;
        self.counts_pool
            .resize(self.counts_pool.len() + self.max_symbol, 0);
        self.nodes[node_idx].counts_offset = off;
        Ok(())
    }

    fn rescale_node(&mut self, node_idx: usize) {
        let node = &mut self.nodes[node_idx];
        if node.counts_offset == NONE {
            return;
        }
        let off = node.counts_offset as usize;
        let lst_symbol = node.max_symbol as usize;
        let counts = &mut self.counts_pool[off..off + lst_symbol];
        for c in counts.iter_mut() {
            *c >>= 1;
        }
        node.max_count >>= 1;
        let new_max_sym = counts
            .iter()
            .rposition(|&c| c > 0)
            .map_or(0, |idx| idx + 1);
        node.max_symbol = new_max_sym as u16;
    }

    pub fn flush_model(&mut self) {
        for idx in 1..self.nodes.len() {
            self.rescale_node(idx);
        }
    }

    #[inline(always)]
    pub fn update_model(&mut self, symbol: i32) -> Result<(), CodecError> {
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
                if updated > node.max_count {
                    node.max_count = updated;
                }
                let next_sym = (sym + 1) as u16;
                if next_sym > node.max_symbol {
                    node.max_symbol = next_sym;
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
    pub fn shift_context(&mut self, c: i32) -> Result<(), CodecError> {
        if self.max_order < 2 || c < 0 {
            return Ok(());
        }
        let cu = c as usize;
        if cu >= self.max_context {
            return Err(err_corrupted());
        }

        for i in (2..=self.max_order).rev() {
            let parent_links = self.nodes[self.contexts[i - 1] as usize].links_offset as usize;
            let mut child = self.links_pool[parent_links + cu];
            if child == NONE {
                child = self.alloc_node(i < self.max_order)?;
                self.links_pool[parent_links + cu] = child;
            }
            self.contexts[i] = child;
        }
        Ok(())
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
    fn totalize_table(&mut self, node_idx: usize) -> Result<(), CodecError> {
        let off = self.nodes[node_idx].counts_offset;
        if off == NONE {
            self.alloc_counts(node_idx)?;
            self.totals[0] = 1;
            self.totals[1] = 0;
            self.totals_end = 1;
            return Ok(());
        }

        let off = off as usize;
        let max_sym = self.nodes[node_idx].max_symbol as usize;
        let node_max_count = self.nodes[node_idx].max_count;
        let local_symb = self.sb0_count;

        let end = max_sym + 1;
        self.totals_end = end;
        self.totals[end] = 0;

        let counts = &self.counts_pool[off..off + max_sym];
        let tot = &mut self.totals[1..=max_sym];
        let mut curr_total = 0u32;

        if self.use_bitmask {
            let mask = self.sb_mask;
            let mut new_nonzero = 0u64;
            for (i, (&c, t)) in counts.iter().zip(tot.iter_mut()).enumerate().rev() {
                let allow = ((!mask >> i) & 1) as u32;
                curr_total += u32::from(c) * allow;
                new_nonzero |= u64::from(c != 0) << i;
                *t = curr_total;
            }
            self.sb_mask = mask | new_nonzero;
            self.sb0_count = self.max_symbol - (self.sb_mask.count_ones() as usize);
        } else {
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
            (num / den) + 1
        };
        self.totals[0] = curr_total + esc_prob;
        Ok(())
    }

    #[inline(always)]
    pub fn convert_int_to_symbol(&mut self, c: i32) -> Result<(bool, Symbol), CodecError> {
        if c < 0 || (c as usize) >= self.max_symbol || self.current_order > self.max_order {
            return Err(err_enc_range());
        }

        let node_idx = self.contexts[self.current_order] as usize;
        self.totalize_table(node_idx)?;

        let cu = c as usize;
        let off = self.nodes[node_idx].counts_offset as usize;
        let scale = self.totals[0];

        if self.counts_pool[off + cu] > 0 {
            let low_count = self.totals[cu + 2];
            let high_count = self.totals[cu + 1];
            if high_count <= low_count {
                return Err(err_enc_excluded());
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

        if self.current_order == 0 || self.totals[0] <= self.totals[1] {
            return Err(err_enc_null_order());
        }
        let sym = Symbol {
            low_count: self.totals[1],
            high_count: self.totals[0],
            scale,
        };
        self.current_order -= 1;
        Ok((true, sym))
    }

    #[inline(always)]
    pub fn get_symbol_scale(&mut self) -> Result<u32, CodecError> {
        if self.current_order > self.max_order {
            return Err(err_corrupted());
        }
        let node_idx = self.contexts[self.current_order] as usize;
        self.totalize_table(node_idx)?;
        Ok(self.totals[0])
    }

    #[inline(always)]
    pub fn convert_symbol_to_int(
        &mut self,
        count: u32,
        scale: u32,
    ) -> Result<(DecodedSymbol, Symbol), CodecError> {
        let tot = &self.totals[..=self.totals_end];
        let c = if self.totals_end <= 16 {
            tot[1..self.totals_end]
                .iter()
                .position(|&t| count >= t)
                .map_or(self.totals_end, |p| p + 1)
        } else {
            tot[1..self.totals_end].partition_point(|&t| count < t) + 1
        };

        if c > self.totals_end || count < tot[c] || tot[c - 1] <= tot[c] {
            return Err(err_corrupted());
        }

        let sym = Symbol {
            low_count: tot[c],
            high_count: tot[c - 1],
            scale,
        };

        if c == 1 {
            if self.current_order == 0 {
                return Err(err_corrupted());
            }
            self.current_order -= 1;
            Ok((DecodedSymbol::Escape, sym))
        } else {
            Ok((DecodedSymbol::Symbol((c - 2) as u16), sym))
        }
    }

    #[inline(always)]
    pub fn encode(&mut self, enc: &mut ArithmeticEncoder, c: i32) -> Result<(), CodecError> {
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
    pub fn decode(&mut self, dec: &mut ArithmeticDecoder<'_>) -> Result<u16, CodecError> {
        let decoded = loop {
            let scale = self.get_symbol_scale()?;
            let count = dec.decode_count(scale)?;
            let (val, sym) = self.convert_symbol_to_int(count, scale)?;
            dec.decode(sym)?;
            if let DecodedSymbol::Symbol(v) = val {
                break v;
            }
        };
        self.update_model(i32::from(decoded))?;
        Ok(decoded)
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
    ) -> Result<Self, CodecError> {
        let max_order_i = max_o + 1;
        if !(0..8).contains(&max_order_i)
            || max_c < 0
            || (max_order_i >= 2 && max_c == 0)
            || c_lim <= 1
            || c_lim > 65535
        {
            return Err(CodecError::fatal(
                StageId::None,
                "invalid model_b configuration",
            ));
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
        nodes
            .try_reserve(64)
            .map_err(|_| CodecError::OutOfMemory)?;

        let mut links_pool = Vec::new();
        links_pool
            .try_reserve(max_context.max(1).saturating_mul(8))
            .map_err(|_| CodecError::OutOfMemory)?;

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

    fn alloc_node_sized(&mut self, link_width: usize) -> Result<u32, CodecError> {
        let idx = u32::try_from(self.nodes.len()).map_err(|_| CodecError::OutOfMemory)?;
        if idx == NONE {
            return Err(CodecError::OutOfMemory);
        }
        let mut node = BNode::default();
        if link_width > 0 {
            let off = u32::try_from(self.links_pool.len()).map_err(|_| CodecError::OutOfMemory)?;
            if off == NONE {
                return Err(CodecError::OutOfMemory);
            }
            self.links_pool
                .try_reserve(link_width)
                .map_err(|_| CodecError::OutOfMemory)?;
            self.links_pool
                .resize(self.links_pool.len() + link_width, NONE);
            node.links_offset = off;
        }
        self.nodes
            .try_reserve(1)
            .map_err(|_| CodecError::OutOfMemory)?;
        self.nodes.push(node);
        Ok(idx)
    }

    pub fn flush_model(&mut self) {
        for node in self.nodes.iter_mut().skip(1) {
            node.rescale();
        }
    }

    #[inline(always)]
    pub fn shift_context(&mut self, c: i32) -> Result<(), CodecError> {
        if self.max_order < 2 || c < 0 {
            return Ok(());
        }
        let cu = c as usize;
        if cu >= self.max_context {
            return Err(err_corrupted());
        }

        for i in (2..=self.max_order).rev() {
            let req_width = if i == self.max_order {
                self.leaf_link_width
            } else {
                self.max_context
            };
            if cu >= req_width {
                return Err(err_corrupted());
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
    ) -> Result<u32, CodecError> {
        let links = self.nodes[parent_node].links_offset as usize;
        let mut child = self.links_pool[links + sym];
        if child == NONE {
            child = self.alloc_node_sized(child_width)?;
            self.links_pool[links + sym] = child;
        }
        Ok(child)
    }

    #[inline(always)]
    pub fn select_context_3(&mut self, c1: i32, c2: i32, c3: i32) -> Result<(), CodecError> {
        if self.max_order != 4
            || c1 < 0
            || (c1 as usize) >= self.max_context
            || c2 < 0
            || (c2 as usize) >= self.max_context
            || c3 < 0
            || (c3 as usize) >= self.leaf_link_width
        {
            return Err(err_corrupted());
        }
        let n2 = self.step_link(self.contexts[1] as usize, c1 as usize, self.max_context)?;
        let n3 = self.step_link(n2 as usize, c2 as usize, self.leaf_link_width)?;
        self.contexts[4] = self.step_link(n3 as usize, c3 as usize, 0)?;
        Ok(())
    }

    #[inline(always)]
    pub fn encode(&mut self, enc: &mut ArithmeticEncoder, bit: i32) -> Result<(), CodecError> {
        let ctx_idx = self.contexts[self.max_order & 7] as usize;
        let node = &mut self.nodes[ctx_idx];
        node.check_counts();
        let sym = if bit == 0 {
            Symbol {
                low_count: 0,
                high_count: u32::from(node.counts0),
                scale: node.scale,
            }
        } else {
            Symbol {
                low_count: u32::from(node.counts0),
                high_count: node.scale,
                scale: node.scale,
            }
        };
        enc.encode(sym)?;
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
    pub fn decode(&mut self, dec: &mut ArithmeticDecoder<'_>) -> Result<u8, CodecError> {
        let ctx_idx = self.contexts[self.max_order & 7] as usize;
        let node = &mut self.nodes[ctx_idx];
        node.check_counts();
        let scale = node.scale;
        let counts0 = u32::from(node.counts0);
        let count = dec.decode_count(scale)?;
        let (bit, sym) = if count < counts0 {
            (
                0u8,
                Symbol {
                    low_count: 0,
                    high_count: counts0,
                    scale,
                },
            )
        } else {
            (
                1u8,
                Symbol {
                    low_count: counts0,
                    high_count: scale,
                    scale,
                },
            )
        };
        dec.decode(sym)?;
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

#[inline(always)]
pub fn encode_equiprobable_bit(enc: &mut ArithmeticEncoder, bit: u8) -> Result<(), CodecError> {
    let sym = if bit == 0 {
        Symbol {
            low_count: 0,
            high_count: 1,
            scale: 2,
        }
    } else {
        Symbol {
            low_count: 1,
            high_count: 2,
            scale: 2,
        }
    };
    enc.encode(sym)
}

#[inline(always)]
pub fn decode_equiprobable_bit(dec: &mut ArithmeticDecoder<'_>) -> Result<u8, CodecError> {
    let count = dec.decode_count(2)?;
    let (bit, sym) = if count == 0 {
        (
            0u8,
            Symbol {
                low_count: 0,
                high_count: 1,
                scale: 2,
            },
        )
    } else {
        (
            1u8,
            Symbol {
                low_count: 1,
                high_count: 2,
                scale: 2,
            },
        )
    };
    dec.decode(sym)?;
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
}
