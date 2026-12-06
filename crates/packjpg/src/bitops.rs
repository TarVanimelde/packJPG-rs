use crate::math::{bit_n_u8, mbits_u8, rbits_u8};

/// Zero-copy cursor over an in-memory input byte buffer.
#[derive(Debug, Clone, Copy)]
pub struct ByteReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    #[inline(always)]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline(always)]
    pub const fn total_len(&self) -> usize {
        self.data.len()
    }

    #[inline(always)]
    pub const fn pos(&self) -> usize {
        self.pos
    }

    #[inline(always)]
    pub fn remaining(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    #[inline(always)]
    pub fn read_byte(&mut self) -> Option<u8> {
        let &b = self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    #[inline(always)]
    pub fn read_exact_slice(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    #[inline(always)]
    pub fn skip(&mut self, n: usize) {
        let rem = self.data.len() - self.pos;
        self.pos += n.min(rem);
    }
}

/// Bitwise MSB-first reader over an entropy byte slice.
pub struct BitReader<'a> {
    data: &'a [u8],
    cbyte: usize,
    cbit: u8,
    peof: u64,
}

impl<'a> BitReader<'a> {
    #[inline]
    pub const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            cbyte: 0,
            cbit: 8,
            peof: 0,
        }
    }

    #[inline(always)]
    pub const fn eof(&self) -> bool {
        self.cbyte >= self.data.len()
    }

    #[inline(always)]
    pub const fn getpos(&self) -> usize {
        self.cbyte
    }

    #[inline(always)]
    pub const fn getbitp(&self) -> u8 {
        self.cbit
    }

    #[inline(always)]
    pub const fn peof(&self) -> u64 {
        self.peof
    }

    #[inline(always)]
    pub const fn peof_clamped(&self) -> i32 {
        if self.peof > i32::MAX as u64 {
            i32::MAX
        } else {
            self.peof as i32
        }
    }

    #[inline(always)]
    pub const fn has_fast_16(&self) -> bool {
        self.data.len() - self.cbyte > 2
    }

    /// Returns the next 9 bits (MSB-first) if at least 3 unread bytes remain.
    #[inline(always)]
    pub fn try_peek_9_fast(&self) -> Option<u32> {
        let &[b0, b1, _] = self.data.get(self.cbyte..)?.first_chunk::<3>()?;
        let two = (u32::from(b0) << 8) | u32::from(b1);
        Some((two >> (self.cbit - 1)) & 0x1FF)
    }

    #[inline(always)]
    pub fn peek_9_fast(&self) -> u32 {
        self.try_peek_9_fast().unwrap_or(0)
    }

    /// Advances the cursor by `nbits` assuming `has_fast_16()` and `1 <= nbits <= 16`.
    #[inline(always)]
    pub fn consume_fast(&mut self, nbits: u32) {
        debug_assert!(self.has_fast_16());
        debug_assert!(nbits <= 16);
        let bit_off = usize::from(8 - self.cbit) + (nbits as usize);
        self.cbyte += bit_off >> 3;
        self.cbit = 8 - ((bit_off & 7) as u8);
    }

    #[inline(always)]
    pub fn read(&mut self, nbits: i32) -> u32 {
        if nbits <= 0 {
            return 0;
        }
        let n = nbits as u32;
        if n <= 16 {
            if let Some(&[b0, b1, b2]) = self.data.get(self.cbyte..).and_then(|s| s.first_chunk::<3>()) {
                let three = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
                let shift = u32::from(self.cbit) + 16 - n;
                let mask = (1u32 << n) - 1;
                let retval = (three >> shift) & mask;
                let bit_off = usize::from(8 - self.cbit) + (n as usize);
                self.cbyte += bit_off >> 3;
                self.cbit = 8 - ((bit_off & 7) as u8);
                return retval;
            }
        }
        self.read_slow(n)
    }

    #[cold]
    fn read_slow(&mut self, mut nbits: u32) -> u32 {
        let mut retval = 0u32;

        if self.eof() {
            self.peof = self.peof.saturating_add(u64::from(nbits));
            return 0;
        }

        while nbits >= u32::from(self.cbit) {
            nbits -= u32::from(self.cbit);
            if nbits < 32 {
                retval |= rbits_u8(self.data[self.cbyte], i32::from(self.cbit)) << nbits;
            }
            self.update_curr_byte();
            if self.eof() {
                self.peof = u64::from(nbits);
                return retval;
            }
        }

        if nbits > 0 {
            retval |= mbits_u8(
                self.data[self.cbyte],
                i32::from(self.cbit),
                i32::from(self.cbit) - (nbits as i32),
            );
            self.cbit -= nbits as u8;
        }

        retval
    }

    #[inline(always)]
    pub fn read_bit(&mut self) -> u8 {
        let Some(&b) = self.data.get(self.cbyte) else {
            self.peof = self.peof.saturating_add(1);
            return 0;
        };
        self.cbit -= 1;
        let bit = bit_n_u8(b, u32::from(self.cbit));
        if self.cbit == 0 {
            self.update_curr_byte();
        }
        bit
    }

    #[inline(always)]
    fn update_curr_byte(&mut self) {
        self.cbyte += 1;
        self.cbit = 8;
    }

    pub fn unpad(&mut self, mut fillbit: i32) -> i32 {
        if self.cbit == 8 || self.eof() {
            return fillbit;
        }
        fillbit = i32::from(self.read_bit());
        while self.cbit != 8 {
            if i32::from(self.read_bit()) != fillbit {
                fillbit = 2;
            }
        }
        fillbit
    }

    pub fn setpos(&mut self, pbyte: isize, pbit: i32) {
        let pbit = pbit.clamp(1, 8) as u8;
        if pbyte < 0 {
            self.cbyte = 0;
            self.cbit = 8;
            self.peof = 0;
        } else {
            let pbyte = pbyte as usize;
            if pbyte < self.data.len() {
                self.cbyte = pbyte;
                self.cbit = pbit;
                self.peof = 0;
            } else {
                self.cbyte = self.data.len();
                self.cbit = 8;
                let byte_diff = (pbyte - self.data.len()) as u64;
                self.peof = byte_diff
                    .saturating_mul(8)
                    .saturating_add(u64::from(8 - pbit));
            }
        }
    }

    pub fn rewind_bits(&mut self, nbits: i32) {
        if nbits <= 0 {
            return;
        }
        let total_bits = (self.data.len() as u64).saturating_mul(8);
        let curr_pos = if self.eof() {
            total_bits.saturating_add(self.peof)
        } else {
            (self.cbyte as u64)
                .saturating_mul(8)
                .saturating_add(u64::from(8 - self.cbit))
        };
        let new_pos = curr_pos.saturating_sub(nbits as u64);
        if new_pos >= total_bits {
            self.cbyte = self.data.len();
            self.cbit = 8;
            self.peof = new_pos - total_bits;
        } else {
            self.cbyte = (new_pos / 8) as usize;
            self.cbit = 8 - ((new_pos % 8) as u8);
            self.peof = 0;
        }
    }
}

/// Bitwise MSB-first writer into a fallibly allocated `Vec<u8>`.
pub struct BitWriter {
    bytes: Vec<u8>,
    padbit: u8,
    curr_byte: u8,
    curr_bit: u8,
    max_bytes: usize,
    overflowed: bool,
}

impl BitWriter {
    #[inline]
    pub const fn new(padbit: u8, max_bytes: usize) -> Self {
        Self {
            bytes: Vec::new(),
            padbit: padbit & 1,
            curr_byte: 0,
            curr_bit: 8,
            max_bytes,
            overflowed: false,
        }
    }

    #[inline]
    pub fn try_reserve(&mut self, cap: usize) -> bool {
        let cap = cap.min(self.max_bytes);
        self.bytes.try_reserve(cap).is_ok()
    }

    #[inline(always)]
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    #[inline(always)]
    pub fn num_bytes_written(&self) -> usize {
        self.bytes.len()
    }

    #[inline(always)]
    fn push_byte(&mut self, b: u8) -> bool {
        if self.bytes.len() >= self.max_bytes {
            self.overflowed = true;
            return false;
        }
        if self.bytes.len() == self.bytes.capacity() {
            let extra = (self.bytes.capacity().max(256)).min(self.max_bytes - self.bytes.len()).max(1);
            if self.bytes.try_reserve(extra).is_err() {
                self.overflowed = true;
                return false;
            }
        }
        self.bytes.push(b);
        true
    }

    /// Writes the lowest `num_bits` bits of `val` (MSB-first, `num_bits <= 16`).
    #[inline(always)]
    pub fn write_u16(&mut self, val: u16, num_bits: usize) -> bool {
        if num_bits == 0 {
            return true;
        }
        debug_assert!(num_bits <= 16);
        let mut n = num_bits as u32;
        let v = if n >= 16 {
            u32::from(val)
        } else {
            u32::from(val) & ((1u32 << n) - 1)
        };

        let cb = u32::from(self.curr_bit);
        if n < cb {
            self.curr_byte |= (v << (cb - n)) as u8;
            self.curr_bit -= n as u8;
            return true;
        }

        if !self.push_byte(self.curr_byte | ((v >> (n - cb)) as u8)) {
            return false;
        }
        n -= cb;
        while n >= 8 {
            if !self.push_byte((v >> (n - 8)) as u8) {
                return false;
            }
            n -= 8;
        }
        self.curr_byte = if n > 0 { (v << (8 - n)) as u8 } else { 0 };
        self.curr_bit = 8 - (n as u8);
        true
    }

    #[inline(always)]
    pub fn write_bit(&mut self, bit: u8) -> bool {
        self.curr_bit -= 1;
        self.curr_byte |= (bit & 1) << self.curr_bit;
        if self.curr_bit == 0 {
            let b = self.curr_byte;
            self.curr_byte = 0;
            self.curr_bit = 8;
            return self.push_byte(b);
        }
        true
    }

    #[inline]
    pub fn pad(&mut self) -> bool {
        if self.curr_bit < 8 {
            if self.padbit != 0 {
                self.curr_byte |= (1u8 << self.curr_bit) - 1;
            }
            let b = self.curr_byte;
            self.curr_byte = 0;
            self.curr_bit = 8;
            return self.push_byte(b);
        }
        true
    }

    pub fn into_bytes(mut self) -> Option<Vec<u8>> {
        if !self.pad() {
            return None;
        }
        Some(self.bytes)
    }

    #[cfg(test)]
    pub fn get_bytes(&mut self) -> Vec<u8> {
        let _ = self.pad();
        self.bytes.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitwriter_and_bitreader_roundtrip() {
        let mut bw = BitWriter::new(1, usize::MAX);
        assert!(bw.write_bit(1));
        assert!(bw.write_bit(0));
        assert!(bw.write_u16(0x05, 3));
        assert!(bw.write_u16(0xABCD, 16));
        assert!(bw.write_u16(0x007F, 7));
        assert!(bw.write_bit(0));
        assert!(bw.write_bit(1));

        let bytes = bw.get_bytes();
        assert!(!bytes.is_empty());

        let mut br = BitReader::new(&bytes);
        assert_eq!(br.read_bit(), 1);
        assert_eq!(br.read_bit(), 0);
        assert_eq!(br.read(3), 0x05);
        assert_eq!(br.read(16), 0xABCD);
        assert_eq!(br.read(7), 0x007F);
        assert_eq!(br.read_bit(), 0);
        assert_eq!(br.read_bit(), 1);
        assert_eq!(br.unpad(0), 1);
        assert!(br.eof());
        assert_eq!(br.unpad(-1), -1);

        let aligned = [0xABu8];
        let mut br_aligned = BitReader::new(&aligned);
        assert_eq!(br_aligned.unpad(-1), -1);
        assert_eq!(br_aligned.read(8), 0xAB);
        assert_eq!(br_aligned.unpad(-1), -1);
    }

    #[test]
    fn bitreader_setpos_rewind_and_peof() {
        let buf = [0xF0u8, 0x5A, 0xCC];
        let mut br = BitReader::new(&buf);

        assert_eq!(br.read(4), 0x0F);
        assert_eq!(br.read(8), 0x05);
        br.rewind_bits(6);
        assert_eq!(br.read(6), 0x05);

        br.setpos(2, 4);
        assert_eq!(br.read(4), 0x0C);
        assert!(br.eof());
        assert_eq!(br.peof(), 0);

        assert_eq!(br.read(5), 0);
        assert_eq!(br.peof(), 5);
        br.rewind_bits(3);
        assert_eq!(br.peof(), 2);
        br.rewind_bits(4);
        assert!(!br.eof());
        assert_eq!(br.read(2), 0x00);

        let boundary = [0xAAu8, 0x55, 0xF0, 0x0F];
        let mut br2 = BitReader::new(&boundary);
        assert_eq!(br2.read(12), 0xAA5);
        br2.rewind_bits(4);
        assert_eq!(br2.getpos(), 1);
        assert_eq!(br2.getbitp(), 8);
        assert_eq!(br2.peek_9_fast(), (0x55u32 << 1) | 1);
        assert_eq!(br2.read_bit(), 0);
        assert_eq!(br2.read_bit(), 1);
        assert_eq!(br2.read(6), 0x15);
    }

    #[test]
    fn bitwriter_zero_bit_and_padbit_zero() {
        let mut bw = BitWriter::new(0, usize::MAX);
        assert!(bw.write_u16(0xFFFF, 0));
        assert_eq!(bw.num_bytes_written(), 0);
        assert!(bw.write_u16(0xA5, 8));
        assert_eq!(bw.get_bytes(), vec![0xA5]);

        let mut bw0 = BitWriter::new(0, usize::MAX);
        assert!(bw0.write_u16(0x1234, 16));
        assert!(bw0.write_u16(0x5, 4));
        assert_eq!(bw0.into_bytes().unwrap(), vec![0x12, 0x34, 0x50]);
    }

    #[test]
    fn bitreader_short_buffers_straddling_eof_and_unpad() {
        for len in 0..=2 {
            let data = vec![0xA5u8; len];
            let mut br = BitReader::new(&data);
            assert!(!br.has_fast_16());
            assert_eq!(br.try_peek_9_fast(), None);
            let val = br.read(12);
            if len == 0 {
                assert_eq!(val, 0);
                assert!(br.eof());
                assert_eq!(br.peof(), 12);
            } else if len == 1 {
                // 8 real bits 0xA5 shifted left by 4 zero-pad bits
                assert_eq!(val, 0xA50);
                assert!(br.eof());
                assert_eq!(br.peof(), 4);
            } else {
                assert_eq!(val, 0xA5A);
                assert!(!br.eof());
                assert_eq!(br.peof(), 0);
            }
        }

        let raw = [0xA5u8, 0x5A];
        let mut br = BitReader::new(&raw);
        br.setpos(-3, 4);
        assert_eq!(br.getpos(), 0);
        assert_eq!(br.getbitp(), 8);
        br.setpos(5, 3);
        assert!(br.eof());
        assert_eq!(br.peof(), ((5 - 2) * 8 + (8 - 3)) as u64);

        let mixed_pad = [0xAEu8]; // 101 | 01110 -> mixed 0/1 padbits
        let mut br_mixed = BitReader::new(&mixed_pad);
        assert_eq!(br_mixed.read(3), 0x05);
        assert_eq!(br_mixed.unpad(0), 2);
    }
}
