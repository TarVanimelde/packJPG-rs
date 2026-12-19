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
    byte_pos: usize,
    bit_buf: u64,
    bits_left: u32,
    peof: u64,
}

impl<'a> BitReader<'a> {
    #[inline]
    pub const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bits_left: 0,
            peof: 0,
        }
    }

    #[inline(always)]
    pub const fn eof(&self) -> bool {
        self.bits_left == 0 && self.byte_pos >= self.data.len()
    }

    #[inline(always)]
    pub const fn getpos(&self) -> usize {
        self.byte_pos - ((self.bits_left as usize + 7) >> 3)
    }

    #[inline(always)]
    pub const fn getbitp(&self) -> u8 {
        let r = (self.bits_left & 7) as u8;
        if r == 0 { 8 } else { r }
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

    #[cold]
    #[inline(never)]
    fn refill(&mut self) {
        if let Some(chunk) = self.data.get(self.byte_pos..).and_then(|s| s.first_chunk::<8>()) {
            let word = u64::from_be_bytes(*chunk);
            if self.bits_left == 0 {
                self.bit_buf = word;
                self.bits_left = 64;
                self.byte_pos += 8;
            } else if self.bits_left <= 56 {
                let add_bytes = ((64 - self.bits_left) >> 3) as usize;
                let add_bits = (add_bytes as u32) << 3;
                self.bit_buf |= (word & (!0u64 << (64 - add_bits))) >> self.bits_left;
                self.bits_left += add_bits;
                self.byte_pos += add_bytes;
            }
            return;
        }

        while self.bits_left <= 56 && self.byte_pos < self.data.len() {
            self.bit_buf |= u64::from(self.data[self.byte_pos]) << (56 - self.bits_left);
            self.byte_pos += 1;
            self.bits_left += 8;
        }
    }

    #[inline(always)]
    pub const fn has_fast_16(&self) -> bool {
        self.data.len() - self.getpos() > 2
    }

    /// Returns the next 9 bits (MSB-first) if at least 3 unread bytes remain.
    #[inline(always)]
    pub fn try_peek_9_fast(&self) -> Option<u32> {
        let cbyte = self.getpos();
        let cbit = self.getbitp();
        let &[b0, b1, _] = self.data.get(cbyte..)?.first_chunk::<3>()?;
        let two = (u32::from(b0) << 8) | u32::from(b1);
        Some((two >> (cbit - 1)) & 0x1FF)
    }

    #[inline(always)]
    pub fn try_peek_9_fast_refill(&mut self) -> Option<u32> {
        if self.bits_left < 17 {
            self.refill();
            if self.bits_left < 17 {
                return None;
            }
        }
        Some((self.bit_buf >> 55) as u32)
    }

    #[inline(always)]
    pub fn peek_9_fast(&self) -> u32 {
        self.try_peek_9_fast().unwrap_or(0)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn consume_bits(&mut self, nbits: u32) {
        debug_assert!(self.bits_left >= nbits);
        self.bit_buf = if nbits >= 64 {
            0
        } else {
            self.bit_buf << nbits
        };
        self.bits_left = self.bits_left.saturating_sub(nbits);
    }

    #[inline(always)]
    pub(crate) fn consume_bits_fast(&mut self, nbits: u32) {
        debug_assert!(nbits < 64 && self.bits_left >= nbits);
        self.bit_buf <<= nbits;
        self.bits_left -= nbits;
    }

    #[inline(always)]
    pub fn ensure_bits_25(&mut self) -> bool {
        if self.bits_left < 25 {
            self.refill();
            if self.bits_left < 25 {
                return false;
            }
        }
        true
    }

    #[inline(always)]
    pub(crate) fn peek_9_unchecked(&self) -> usize {
        debug_assert!(self.bits_left >= 9);
        (self.bit_buf >> 55) as usize
    }

    #[inline(always)]
    pub(crate) fn read_unchecked_nz(&mut self, n: u32) -> u32 {
        debug_assert!((1..=16).contains(&n) && self.bits_left >= n);
        let val = (self.bit_buf >> (64 - n)) as u32;
        self.bit_buf <<= n;
        self.bits_left -= n;
        val
    }

    #[inline(always)]
    pub fn read(&mut self, nbits: i32) -> u32 {
        if nbits <= 0 {
            return 0;
        }
        let n = nbits as u32;
        if n <= 32 {
            if self.bits_left < n {
                self.refill();
            }
            if self.bits_left >= n {
                let val = (self.bit_buf >> (64 - n)) as u32;
                self.bit_buf <<= n;
                self.bits_left -= n;
                return val;
            }
        }
        self.read_slow(n)
    }

    #[cold]
    #[inline(never)]
    fn read_slow(&mut self, mut nbits: u32) -> u32 {
        if self.eof() {
            self.peof = self.peof.saturating_add(u64::from(nbits));
            return 0;
        }
        while nbits > 32 {
            let step = (nbits - 32).min(32);
            let _ = self.read(step as i32);
            nbits -= step;
            if self.eof() {
                self.peof = self.peof.saturating_add(u64::from(nbits));
                return 0;
            }
        }

        if self.bits_left < nbits {
            self.refill();
        }
        if self.bits_left >= nbits {
            let val = (self.bit_buf >> (64 - nbits)) as u32;
            self.bit_buf <<= nbits;
            self.bits_left -= nbits;
            return val;
        }

        let r = self.bits_left;
        let missing = nbits - r;
        let real_val = if r > 0 {
            (self.bit_buf >> (64 - r)) as u32
        } else {
            0
        };
        self.bit_buf = 0;
        self.bits_left = 0;
        self.peof = self.peof.saturating_add(u64::from(missing));
        if missing < 32 {
            real_val << missing
        } else {
            0
        }
    }

    #[inline(always)]
    pub fn read_bit(&mut self) -> u8 {
        if self.bits_left == 0 {
            self.refill();
            if self.bits_left == 0 {
                self.peof = self.peof.saturating_add(1);
                return 0;
            }
        }
        let bit = (self.bit_buf >> 63) as u8;
        self.bit_buf <<= 1;
        self.bits_left -= 1;
        bit
    }

    pub fn unpad(&mut self, mut fillbit: i32) -> i32 {
        if self.getbitp() == 8 || self.eof() {
            return fillbit;
        }
        fillbit = i32::from(self.read_bit());
        while self.getbitp() != 8 {
            if i32::from(self.read_bit()) != fillbit {
                fillbit = 2;
            }
        }
        fillbit
    }

    #[inline]
    fn sync_cursor(&mut self, cbyte: usize, cbit: u8, peof: u64) {
        self.peof = peof;
        if cbyte < self.data.len() && cbit < 8 {
            let rem = u32::from(cbit);
            let mask = (1u32 << rem) - 1;
            let tail = u64::from(u32::from(self.data[cbyte]) & mask);
            self.bit_buf = tail << (64 - rem);
            self.bits_left = rem;
            self.byte_pos = cbyte + 1;
        } else {
            self.byte_pos = cbyte.min(self.data.len());
            self.bit_buf = 0;
            self.bits_left = 0;
        }
    }

    pub fn setpos(&mut self, pbyte: isize, pbit: i32) {
        let pbit = pbit.clamp(1, 8) as u8;
        if pbyte < 0 {
            self.sync_cursor(0, 8, 0);
        } else {
            let pbyte = pbyte as usize;
            if pbyte < self.data.len() {
                self.sync_cursor(pbyte, pbit, 0);
            } else {
                let byte_diff = (pbyte - self.data.len()) as u64;
                let peof = byte_diff
                    .saturating_mul(8)
                    .saturating_add(u64::from(8 - pbit));
                self.sync_cursor(self.data.len(), 8, peof);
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
            (self.getpos() as u64)
                .saturating_mul(8)
                .saturating_add(u64::from(8 - self.getbitp()))
        };
        let new_pos = curr_pos.saturating_sub(nbits as u64);
        if new_pos >= total_bits {
            self.sync_cursor(self.data.len(), 8, new_pos - total_bits);
        } else {
            let cbyte = (new_pos / 8) as usize;
            let cbit = 8 - ((new_pos % 8) as u8);
            self.sync_cursor(cbyte, cbit, 0);
        }
    }
}

/// Bitwise MSB-first writer into a fallibly allocated `Vec<u8>`.
pub struct BitWriter {
    bytes: Vec<u8>,
    padbit: u8,
    bit_buf: u64,
    bits_used: u8,
    max_bytes: usize,
    overflowed: bool,
    oom: bool,
}

impl BitWriter {
    #[inline]
    pub const fn new(padbit: u8, max_bytes: usize) -> Self {
        Self {
            bytes: Vec::new(),
            padbit: padbit & 1,
            bit_buf: 0,
            bits_used: 0,
            max_bytes,
            overflowed: false,
            oom: false,
        }
    }

    #[inline]
    pub fn try_reserve(&mut self, cap: usize) -> bool {
        let cap = cap.min(self.max_bytes.saturating_sub(self.bytes.len()));
        self.bytes.try_reserve_exact(cap).is_ok()
    }

    #[inline(always)]
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    #[inline(always)]
    pub fn oom(&self) -> bool {
        self.oom
    }

    #[inline(always)]
    pub fn num_bytes_written(&self) -> usize {
        if self.overflowed {
            self.bytes.len()
        } else {
            self.bytes.len() + usize::from(self.bits_used / 8)
        }
    }

    #[cold]
    #[inline(never)]
    fn push_u64(&mut self, word: u64) -> bool {
        if self.overflowed || self.bytes.len().saturating_add(8) > self.max_bytes {
            self.overflowed = true;
            self.bits_used = 0xFF;
            return false;
        }
        if self.bytes.capacity() - self.bytes.len() < 8 {
            let avail = self.max_bytes - self.bytes.len();
            let extra = self.bytes.capacity().max(256).min(avail).max(8);
            if self.bytes.try_reserve_exact(extra).is_err()
                && (extra <= 8 || self.bytes.try_reserve_exact(8).is_err())
            {
                self.oom = true;
                self.overflowed = true;
                self.bits_used = 0xFF;
                return false;
            }
        }
        self.bytes.extend_from_slice(&word.to_be_bytes());
        true
    }

    #[cold]
    #[inline(never)]
    fn flush_and_append(&mut self, v: u64, n: u32) -> bool {
        if self.overflowed {
            return false;
        }
        let used = u32::from(self.bits_used);
        let hi = 64 - used;
        let rem = used + n - 64;
        let word = (self.bit_buf << hi) | (v >> rem);
        if !self.push_u64(word) {
            return false;
        }
        self.bit_buf = if rem == 0 {
            0
        } else {
            v & ((1u64 << rem) - 1)
        };
        self.bits_used = rem as u8;
        true
    }

    /// Writes the lowest `num_bits` bits of `val` (MSB-first, `num_bits <= 16`).
    #[inline(always)]
    pub fn write_u16(&mut self, val: u16, num_bits: usize) -> bool {
        if num_bits == 0 {
            return !self.overflowed;
        }
        if num_bits > 16 {
            return false;
        }
        let n = num_bits as u32;
        let v = if n == 16 {
            u64::from(val)
        } else {
            u64::from(val) & ((1u64 << n) - 1)
        };

        let used = u32::from(self.bits_used);
        if used + n < 64 {
            self.bit_buf = (self.bit_buf << n) | v;
            self.bits_used = (used + n) as u8;
            return true;
        }
        self.flush_and_append(v, n)
    }

    #[inline(always)]
    pub fn write_u32(&mut self, val: u32, num_bits: u32) -> bool {
        if num_bits == 0 {
            return !self.overflowed;
        }
        if num_bits > 32 {
            return false;
        }
        let masked = if num_bits == 32 {
            val
        } else {
            val & ((1u32 << num_bits) - 1)
        };
        self.write_u32_clean(masked, num_bits)
    }

    #[inline(always)]
    pub(crate) fn write_u32_clean(&mut self, val: u32, num_bits: u32) -> bool {
        debug_assert!((1..=32).contains(&num_bits));
        debug_assert!(num_bits == 32 || val < (1u32 << num_bits));
        let v = u64::from(val);
        let used = u32::from(self.bits_used);
        if used + num_bits < 64 {
            self.bit_buf = (self.bit_buf << num_bits) | v;
            self.bits_used = (used + num_bits) as u8;
            return true;
        }
        self.flush_and_append(v, num_bits)
    }

    #[inline(always)]
    pub fn write_bit(&mut self, bit: u8) -> bool {
        let b = u64::from(bit & 1);
        let used = u32::from(self.bits_used);
        if used < 63 {
            self.bit_buf = (self.bit_buf << 1) | b;
            self.bits_used = (used + 1) as u8;
            return true;
        }
        self.flush_and_append(b, 1)
    }

    #[inline]
    pub fn pad(&mut self) -> bool {
        if self.overflowed {
            return false;
        }
        if self.bits_used == 0 {
            return true;
        }
        let rem = self.bits_used % 8;
        let total_bits = self.bits_used + if rem > 0 { 8 - rem } else { 0 };
        let nbytes = usize::from(total_bits >> 3);
        let padded_word = if rem > 0 {
            let pad_n = u32::from(8 - rem);
            let pad_bits = if self.padbit != 0 {
                (1u64 << pad_n) - 1
            } else {
                0
            };
            let shifted = (self.bit_buf << pad_n) | pad_bits;
            shifted << (64 - u32::from(total_bits))
        } else {
            self.bit_buf << (64 - u32::from(total_bits))
        };

        if self.bytes.len().saturating_add(nbytes) > self.max_bytes {
            self.overflowed = true;
            self.bits_used = 0xFF;
            return false;
        }
        if self.bytes.capacity() - self.bytes.len() < nbytes {
            let avail = self.max_bytes - self.bytes.len();
            let extra = self.bytes.capacity().max(256).min(avail).max(nbytes);
            if self.bytes.try_reserve_exact(extra).is_err()
                && (extra <= nbytes || self.bytes.try_reserve_exact(nbytes).is_err())
            {
                self.oom = true;
                self.overflowed = true;
                self.bits_used = 0xFF;
                return false;
            }
        }
        self.bytes
            .extend_from_slice(&padded_word.to_be_bytes()[..nbytes]);
        self.bit_buf = 0;
        self.bits_used = 0;
        true
    }

    pub fn into_bytes(mut self) -> Option<Vec<u8>> {
        if self.overflowed || !self.pad() {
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

    #[test]
    fn bitwriter_64bit_pad_edges_and_bitreader_reservoir() {
        // Test bits_used in 57..=63 with padbit=0 and padbit=1
        for bits_used in 57..=63usize {
            for padbit in [0u8, 1u8] {
                let mut bw = BitWriter::new(padbit, usize::MAX);
                for b in 0..bits_used {
                    assert!(bw.write_bit(((b * 3 + 1) & 1) as u8));
                }
                let expected_full = bits_used / 8;
                assert_eq!(bw.num_bytes_written(), expected_full);
                let out = bw.into_bytes().unwrap();
                assert_eq!(out.len(), 8);
                let mut br = BitReader::new(&out);
                for b in 0..bits_used {
                    assert_eq!(br.read_bit(), ((b * 3 + 1) & 1) as u8);
                }
                for _ in bits_used..64 {
                    assert_eq!(br.read_bit(), padbit);
                }
                assert!(br.eof());
            }
        }

        // Test max_bytes limit enforcement on write_bit, write_u16, and pad
        let mut bw_lim = BitWriter::new(1, 9);
        for _ in 0..4 {
            assert!(bw_lim.write_u16(0xABCD, 16));
        }
        assert!(bw_lim.write_bit(1));
        assert!(bw_lim.pad());
        assert_eq!(bw_lim.num_bytes_written(), 9);
        assert!(bw_lim.write_bit(1));
        assert!(!bw_lim.pad());
        assert!(bw_lim.overflowed());

        let mut bw_pad_lim = BitWriter::new(0, 7);
        for _ in 0..3 {
            assert!(bw_pad_lim.write_u16(0x1234, 16));
        }
        assert!(bw_pad_lim.write_u16(0x5A, 8)); // 56 bits = 7 bytes
        assert!(bw_pad_lim.write_bit(1)); // needs 8 bytes > max_bytes=7
        assert!(!bw_pad_lim.pad());
        assert!(bw_pad_lim.overflowed());

        // Test BitReader cross-64-bit boundary reads, try_peek_9_fast_refill, rewind, and read(40)
        let data: Vec<u8> = (0..32u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
        let mut br = BitReader::new(&data);
        let mut expected_bits = Vec::new();
        for &b in &data {
            for k in (0..8).rev() {
                expected_bits.push((b >> k) & 1);
            }
        }
        let mut offset = 0usize;
        for step in [1usize, 5, 13, 16, 7, 1, 9, 15, 24, 3, 11, 8, 19] {
            if let Some(p) = br.try_peek_9_fast_refill() {
                assert_eq!(p, br.try_peek_9_fast().unwrap());
            }
            let got = br.read(step as i32);
            let mut want = 0u32;
            for &bit in &expected_bits[offset..offset + step] {
                want = (want << 1) | u32::from(bit);
            }
            assert_eq!(got, want, "offset={offset} step={step}");
            offset += step;
        }
        br.rewind_bits(17);
        offset -= 17;
        assert_eq!(br.getpos(), offset / 8);
        assert_eq!(br.getbitp(), (8 - (offset % 8)) as u8);
        let got17 = br.read(17);
        let mut want17 = 0u32;
        for &bit in &expected_bits[offset..offset + 17] {
            want17 = (want17 << 1) | u32::from(bit);
        }
        assert_eq!(got17, want17);

        // Test BitWriter::write_u32 across 1..=28 bit widths and 64-bit refills
        let mut bw32 = BitWriter::new(1, 256);
        let samples = [(0x5u32, 3u32), (0x123456u32, 24u32), (0xABC_DEF0u32, 28u32), (0x7u32, 4u32), (0xDEAD_BEEFu32, 32u32), (0u32, 0u32), (1u32, 1u32)];
        for &(val, bits) in &samples {
            assert!(bw32.write_u32(val, bits));
        }
        assert!(bw32.pad());
        let bytes32 = bw32.into_bytes().unwrap();
        let mut br32 = BitReader::new(&bytes32);
        for &(val, bits) in &samples {
            if bits == 0 {
                continue;
            }
            let mask = if bits == 32 { u32::MAX } else { (1u32 << bits) - 1 };
            assert_eq!(br32.read(bits as i32), val & mask);
        }
    }

    #[test]
    fn bitreader_ensure_25_and_unchecked_nz_boundaries() {
        // Buffers of length 0..=20 with 0xFF 0x00 stuffing and embedded markers
        let base_patterns: &[Vec<u8>] = &[
            vec![0xFF, 0x00, 0xAA, 0xFF, 0x00, 0x55, 0xFF, 0xD0, 0xFF, 0x00, 0xFF, 0xD9],
            vec![0x12, 0xFF, 0x00, 0x34, 0xFF, 0x00, 0x56, 0xFF, 0x00, 0x78, 0x9A, 0xBC],
            vec![0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0x11, 0x22],
        ];
        for pat in base_patterns {
            for len in 0..=20usize {
                let mut data = Vec::with_capacity(len);
                while data.len() < len {
                    let take = (len - data.len()).min(pat.len());
                    data.extend_from_slice(&pat[..take]);
                }

                let mut br_fast = BitReader::new(&data);
                let mut br_ref = BitReader::new(&data);
                for step in 0..24usize {
                    let k_len = ((step * 3) % 9) + 1;
                    let k_val = ((step % 15) + 1) as u32;
                    if br_fast.ensure_bits_25() {
                        let peek9 = br_fast.peek_9_unchecked();
                        assert_eq!(peek9, (br_ref.read(9) as usize), "peek9 len={len} step={step}");
                        br_ref.rewind_bits(9);

                        let ref_sym = br_ref.read(k_len as i32);
                        br_fast.consume_bits(k_len as u32);
                        let fast_val = br_fast.read_unchecked_nz(k_val);
                        let ref_val = br_ref.read(k_val as i32);
                        assert_eq!(fast_val, ref_val, "val len={len} step={step}");
                        let _ = ref_sym;
                    } else {
                        // Fall back to standard read for remaining tail
                        let a = br_fast.read(k_val as i32);
                        let b = br_ref.read(k_val as i32);
                        assert_eq!(a, b, "tail len={len} step={step}");
                    }
                    assert_eq!(br_fast.getpos(), br_ref.getpos(), "pos len={len} step={step}");
                    assert_eq!(br_fast.getbitp(), br_ref.getbitp(), "bitp len={len} step={step}");
                }
            }
        }
    }

    #[test]
    fn bitwriter_write_u32_clean_exhaustive_edges() {
        for init_used in 0u32..64 {
            for num_bits in 1u32..=32 {
                let val_mask = if num_bits == 32 {
                    u32::MAX
                } else {
                    (1u32 << num_bits) - 1
                };
                let seed_val = 0xA55A_1234u32.rotate_left(init_used + num_bits);
                let val = seed_val & val_mask;
                let pre_mask = if init_used >= 32 { u32::MAX } else { (1u32 << init_used) - 1 };

                let mut bw_clean = BitWriter::new(1, 64);
                let mut bw_ref = BitWriter::new(1, 64);
                if init_used > 0 {
                    let hi_cnt = init_used.min(32);
                    let hi_val = 0xD3B1_77C5u32 & if hi_cnt == 32 { u32::MAX } else { (1u32 << hi_cnt) - 1 };
                    assert!(bw_clean.write_u32(hi_val, hi_cnt));
                    assert!(bw_ref.write_u32(hi_val, hi_cnt));
                    if init_used > 32 {
                        let lo_cnt = init_used - 32;
                        let lo_val = 0x5E31_992Au32 & ((1u32 << lo_cnt) - 1);
                        assert!(bw_clean.write_u32(lo_val, lo_cnt));
                        assert!(bw_ref.write_u32(lo_val, lo_cnt));
                    }
                }
                assert!(bw_clean.write_u32_clean(val, num_bits));
                assert!(bw_ref.write_u32(val, num_bits));
                assert!(bw_clean.pad());
                assert!(bw_ref.pad());

                let bytes_clean = bw_clean.into_bytes().unwrap();
                let bytes_ref = bw_ref.into_bytes().unwrap();
                assert_eq!(bytes_clean, bytes_ref, "init_used={init_used} num_bits={num_bits}");

                let mut br = BitReader::new(&bytes_clean);
                if init_used > 0 {
                    let hi_cnt = init_used.min(32);
                    let _ = br.read(hi_cnt as i32);
                    if init_used > 32 {
                        let _ = br.read((init_used - 32) as i32);
                    }
                }
                assert_eq!(
                    br.read(num_bits as i32),
                    val,
                    "roundtrip init_used={init_used} num_bits={num_bits}"
                );
                let _ = pre_mask;
            }
        }

        // Exact max_bytes overflow boundary
        let mut bw_small = BitWriter::new(0, 8);
        assert!(bw_small.write_u32_clean(0xAAAA_BBBB, 32));
        assert!(bw_small.write_u32_clean(0xCCCC_DDDD, 32)); // exactly 64 bits -> pushes first u64 word on flush or overflow? pushes immediately at new_used == 64!
        assert!(bw_small.pad());
        assert_eq!(bw_small.num_bytes_written(), 8);

        let mut bw_over = BitWriter::new(0, 8);
        assert!(bw_over.write_u32_clean(0xAAAA_BBBB, 32));
        assert!(bw_over.write_u32_clean(0xCCCC_DDDD, 32));
        assert!(bw_over.write_u32_clean(1, 1)); // defers until pad or overflow
        assert!(!bw_over.pad());
        assert!(bw_over.overflowed());
    }

    #[test]
    fn bitwriter_overflow_and_bitreader_edge_hardening() {
        // Non-8-aligned cap: push_u64 overflows while buffered bits < max_bytes
        let mut bw = BitWriter::new(0, 4);
        assert!(bw.write_u32(0x1122_3344, 32));
        assert!(!bw.write_u32(0x5566_7788, 32));
        assert!(bw.overflowed());
        assert!(!bw.oom());
        assert!(!bw.pad());
        assert!(bw.into_bytes().is_none());

        // 8-aligned cap with prior pad(): push_u64 overflows while bytes.len() + nbytes <= max_bytes
        let mut bw2 = BitWriter::new(0, 16);
        assert!(bw2.write_u32(0x112233, 24));
        assert!(bw2.pad());
        assert!(bw2.write_u32(0x1122_3344, 32));
        assert!(bw2.write_u32(0x5566_7788, 32));
        assert!(bw2.write_u32(0x99AA_BBCC, 32));
        assert!(!bw2.write_u32(0xDDEE_FF00, 32));
        assert!(bw2.overflowed());
        assert!(!bw2.pad());
        assert!(bw2.into_bytes().is_none());

        // try_reserve clamps against remaining max_bytes headroom
        let mut bw3 = BitWriter::new(0, 1024);
        assert!(bw3.write_u32(0xDEAD_BEEF, 32));
        assert!(bw3.try_reserve(1024));

        // BitReader::consume_bits(64) clears bit_buf cleanly
        let data = [0xFFu8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
        let mut br = BitReader::new(&data);
        assert!(br.ensure_bits_25());
        br.consume_bits(64);
        assert_eq!(br.read(8), 0x00);

        // BitReader::read_slow short-circuits past EOF in O(1)
        let mut empty_br = BitReader::new(&[]);
        assert_eq!(empty_br.read(i32::MAX), 0);
        assert_eq!(empty_br.peof(), i32::MAX as u64);

        // BitWriter rejects out-of-range bit counts cleanly without panic or truncation
        let mut bw4 = BitWriter::new(0, 64);
        assert!(!bw4.write_u16(0xFFFF, 17));
        assert!(!bw4.write_u16(0xFFFF, 1usize << 32));
        assert!(!bw4.write_u32(0, 33));
        assert!(!bw4.write_u32(0, 256));
        assert!(bw4.pad());
        assert_eq!(bw4.into_bytes(), Some(Vec::new()));

        // PA-4: all write fast paths return false once overflowed is set
        let mut bw_sticky = BitWriter::new(0, 8);
        assert!(bw_sticky.write_u32(0x1122_3344, 32));
        assert!(bw_sticky.write_u32(0x5566_7788, 32));
        assert!(bw_sticky.write_bit(1));
        assert!(!bw_sticky.pad());
        assert!(bw_sticky.overflowed());
        assert_eq!(bw_sticky.num_bytes_written(), 8);
        assert!(!bw_sticky.write_bit(0));
        assert!(!bw_sticky.write_u16(0, 0));
        assert!(!bw_sticky.write_u16(1, 1));
        assert!(!bw_sticky.write_u32(0, 0));
        assert!(!bw_sticky.write_u32(1, 1));
        assert!(!bw_sticky.write_u32_clean(1, 1));
        assert!(bw_sticky.into_bytes().is_none());
    }
}
