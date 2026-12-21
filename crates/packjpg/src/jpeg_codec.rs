use crate::bitops::{BitReader, BitWriter, ByteReader};
use crate::context::{
    compute_band_stride, read_header_segment, try_zeroed_vec, CoeffStorage, CodecSettings,
    DecodeHuffTables, EncodeHuffTables, HuffCodes, HuffTree, ImageGeometry, JpegBuffers, JpegType,
    ScanParams, LEADING_RST_SENTINEL, MAX_HUFF_BYTES, MAX_MERGED_JPEG_BYTES, MAX_RST_ENTRIES,
};
use crate::error::{CodecError, ErrorTolerance, StageId, WarningState};
use crate::math::{
    b_short, bit_n_i16, bit_n_i32, devli_fast, devli_nz_fast, e_devli_fast, e_envli_fast,
    envli_fast, jpg_vli_bitlen, lbits_u8, rbits_u8,
};
use crate::tables::{CONF_NTRS, CONF_SEGM, CONF_SETS};

const MAX_MCU_GRID: u64 = 16_777_216;

#[inline]
pub const fn jpg_valid_sos_length(len: usize, ns: usize) -> bool {
    ns >= 1 && ns <= 4 && len == 8 + 2 * ns
}


#[inline]
pub fn jpg_parse_dht_counts(clen: &[u8]) -> Option<usize> {
    if clen.len() < 16 || clen[0] > 1 {
        return None;
    }
    let mut total = 0i32;
    let mut kraft = 0i32;
    for (i, &cnt_u8) in clen[..16].iter().enumerate() {
        let cnt = i32::from(cnt_u8);
        total += cnt;
        kraft = (kraft << 1) + cnt;
        if kraft >= (1i32 << (i + 1)) {
            return None;
        }
    }
    if total > 256 {
        return None;
    }
    Some(total as usize)
}

#[inline(never)]
fn eob_greedy_chunk(eob_mask: u16, run: i32) -> i32 {
    let top_s = (31 - (run as u32).leading_zeros()).min(14);
    let avail = eob_mask & ((2u16 << top_s) - 1);
    if avail == 0 {
        return 0;
    }
    let s = 15 - avail.leading_zeros();
    run.min((2i32 << s) - 1)
}

pub enum HuffBuildTarget<'a> {
    Decode(&'a mut DecodeHuffTables),
    Encode(&'a mut EncodeHuffTables),
}

pub fn jpg_build_huffcodes(
    clen: &[u8],
    cval: &[u8],
    hc: Option<&mut HuffCodes>,
    ht: Option<&mut HuffTree>,
    out_max_eobrun: Option<&mut u16>,
) {
    let _ = jpg_build_huffcodes_with_mask(clen, cval, hc, ht, out_max_eobrun);
}

fn jpg_build_huffcodes_with_mask(
    clen: &[u8],
    cval: &[u8],
    mut hc: Option<&mut HuffCodes>,
    mut ht: Option<&mut HuffTree>,
    out_max_eobrun: Option<&mut u16>,
) -> u16 {
    let mut local_clen = [0u16; 256];
    if let Some(hc_ref) = hc.as_deref_mut() {
        hc_ref.clen.fill(0);
        hc_ref.cval.fill(0);
    }
    if let Some(ht_ref) = ht.as_deref_mut() {
        ht_ref.l.fill(0);
        ht_ref.r.fill(0);
        ht_ref.lut_sym.fill(0);
        ht_ref.lut_len.fill(0);
    }

    let mut k = 0usize;
    let mut code = 0i32;
    let mut nextfree = 1usize;

    for (i, &cnt_u8) in clen[..16].iter().enumerate() {
        let len = 1 + i;
        let cnt = usize::from(cnt_u8);
        for _ in 0..cnt {
            let sym = usize::from(cval[k]);
            if local_clen[sym] == 0 {
                local_clen[sym] = len as u16;
                if let Some(hc_ref) = hc.as_deref_mut() {
                    hc_ref.clen[sym] = len as u16;
                    hc_ref.cval[sym] = code as u16;
                }
            }

            if let Some(ht_ref) = ht.as_deref_mut() {
                if len <= 9 {
                    let shift = 9 - len;
                    let base = (code as usize) << shift;
                    let count = 1usize << shift;
                    if base + count <= 512 {
                        ht_ref.lut_sym[base..base + count].fill(sym as u8);
                        ht_ref.lut_len[base..base + count].fill(len as u8);
                    }
                }

                let mut node = 0usize;
                let mut tree_ok = true;
                for b in (1..len).rev() {
                    if bit_n_i32(code, b as u32) == 1 {
                        if ht_ref.r[node] == 0 {
                            if nextfree >= 512 {
                                tree_ok = false;
                                break;
                            }
                            ht_ref.r[node] = nextfree as u16;
                            nextfree += 1;
                        }
                        node = usize::from(ht_ref.r[node]);
                    } else {
                        if ht_ref.l[node] == 0 {
                            if nextfree >= 512 {
                                tree_ok = false;
                                break;
                            }
                            ht_ref.l[node] = nextfree as u16;
                            nextfree += 1;
                        }
                        node = usize::from(ht_ref.l[node]);
                    }
                    if node >= 512 {
                        tree_ok = false;
                        break;
                    }
                }
                if tree_ok {
                    if bit_n_i32(code, 0) == 1 {
                        ht_ref.r[node] = (sym + 512) as u16;
                    } else {
                        ht_ref.l[node] = (sym + 512) as u16;
                    }
                }
            }

            k += 1;
            code += 1;
        }
        code <<= 1;
    }

    let mut eob_mask = 0u16;
    let mut max_eob = 0u16;
    for i in 0..=14 {
        if local_clen[i << 4] > 0 {
            eob_mask |= 1u16 << i;
            max_eob = ((2u32 << i) - 1) as u16;
        }
    }
    if let Some(hc_ref) = hc {
        hc_ref.max_eobrun = max_eob;
    }
    if let Some(eob_out) = out_max_eobrun {
        *eob_out = max_eob;
    }
    eob_mask
}

#[inline(always)]
pub fn jpg_next_huffcode(huffr: &mut BitReader<'_>, ctree: &HuffTree) -> i32 {
    if let Some(peek) = huffr.try_peek_9_fast_refill() {
        let peek = peek as usize;
        let len = ctree.lut_len[peek];
        if len > 0 {
            huffr.consume_bits_fast(u32::from(len));
            return i32::from(ctree.lut_sym[peek]);
        }
    }

    let mut node = 0usize;
    while node < 512 {
        node = if huffr.read_bit() == 1 {
            usize::from(ctree.r[node])
        } else {
            usize::from(ctree.l[node])
        };
        if node == 0 {
            break;
        }
    }
    (node as i32) - 512
}

struct BlockTile {
    data: Box<[[i16; 64]; 32]>,
    nz_masks: [u64; 32],
    base: usize,
    len: usize,
}

impl BlockTile {
    fn new() -> Self {
        Self {
            data: vec![[0i16; 64]; 32].into_boxed_slice().try_into().unwrap(),
            nz_masks: [0u64; 32],
            base: 0,
            len: 0,
        }
    }

    #[inline(always)]
    fn reset(&mut self) {
        self.base = 0;
        self.len = 0;
    }

    #[inline(always)]
    fn get_block(
        &mut self,
        flat: &[i16],
        bc: usize,
        dpos: usize,
        from: usize,
        to: usize,
        sal: u8,
    ) -> &[i16; 64] {
        let off = dpos.wrapping_sub(self.base);
        if off >= self.len {
            self.refill(flat, bc, dpos, from, to, sal);
        }
        &self.data[dpos & 31]
    }

    #[inline(always)]
    fn get_block_and_mask(
        &mut self,
        flat: &[i16],
        bc: usize,
        dpos: usize,
        from: usize,
        to: usize,
    ) -> (&mut [i16; 64], u64) {
        let off = dpos.wrapping_sub(self.base);
        if off >= self.len {
            self.refill_with_mask(flat, bc, dpos, from, to);
        }
        let slot = dpos & 31;
        (&mut self.data[slot], self.nz_masks[slot])
    }

    #[inline(never)]
    fn refill_with_mask(&mut self, flat: &[i16], bc: usize, dpos: usize, from: usize, to: usize) {
        let base = dpos & !31;
        let len = 32.min(bc - base);
        self.base = base;
        self.len = len;
        self.nz_masks = [0u64; 32];
        if to >= 64 || from > to {
            return;
        }
        if len == 32 {
            for (rel, band) in flat[from * bc..(to + 1) * bc].chunks_exact(bc).enumerate() {
                let bpos = from + rel;
                let bit = 1u64 << bpos;
                if let Some(chunk) = band.get(base..).and_then(|s| s.first_chunk::<32>()) {
                    for ((dst, mask), &v) in self
                        .data
                        .iter_mut()
                        .zip(self.nz_masks.iter_mut())
                        .zip(chunk.iter())
                    {
                        dst[bpos] = v;
                        *mask |= u64::from(v != 0).wrapping_neg() & bit;
                    }
                }
            }
            return;
        }
        for (rel, band) in flat[from * bc..(to + 1) * bc].chunks_exact(bc).enumerate() {
            let bpos = from + rel;
            let bit = 1u64 << bpos;
            let src = &band[base..base + len];
            for ((dst, mask), &v) in self.data[..len]
                .iter_mut()
                .zip(self.nz_masks[..len].iter_mut())
                .zip(src.iter())
            {
                dst[bpos] = v;
                *mask |= u64::from(v != 0).wrapping_neg() & bit;
            }
        }
    }

    #[inline(never)]
    fn refill(&mut self, flat: &[i16], bc: usize, dpos: usize, from: usize, to: usize, sal: u8) {
        let base = dpos & !31;
        let len = 32.min(bc - base);
        self.base = base;
        self.len = len;
        if to >= 64 || from > to {
            return;
        }
        if sal == 0 {
                if len == 32 {
                for (rel, band) in flat[from * bc..(to + 1) * bc].chunks_exact(bc).enumerate() {
                    let bpos = from + rel;
                    if let Some(chunk) = band.get(base..).and_then(|s| s.first_chunk::<32>()) {
                        for (dst, &v) in self.data.iter_mut().zip(chunk.iter()) {
                            dst[bpos] = v;
                        }
                    }
                }
                return;
            }
            for (rel, band) in flat[from * bc..(to + 1) * bc].chunks_exact(bc).enumerate() {
                let bpos = from + rel;
                let src = &band[base..base + len];
                for (dst, &v) in self.data[..len].iter_mut().zip(src.iter()) {
                    dst[bpos] = v;
                }
            }
        } else if sal >= 16 {
            for dst in &mut self.data[..len] {
                dst[from..=to].fill(0);
            }
        } else {
            let p = u32::from(sal);
            let mask = (1i32 << p) - 1;
                if len == 32 {
                let mut tmp = [0i16; 32];
                for (rel, band) in flat[from * bc..(to + 1) * bc].chunks_exact(bc).enumerate() {
                    let bpos = from + rel;
                    if let Some(chunk) = band.get(base..).and_then(|s| s.first_chunk::<32>()) {
                        for (t, &v) in tmp.iter_mut().zip(chunk.iter()) {
                            let v32 = i32::from(v);
                            *t = ((v32 + ((v32 >> 31) & mask)) >> p) as i16;
                        }
                        for (dst, &v) in self.data.iter_mut().zip(tmp.iter()) {
                            dst[bpos] = v;
                        }
                    }
                }
                return;
            }
            for (rel, band) in flat[from * bc..(to + 1) * bc].chunks_exact(bc).enumerate() {
                let bpos = from + rel;
                let src = &band[base..base + len];
                for (dst, &v) in self.data[..len].iter_mut().zip(src.iter()) {
                    let v32 = i32::from(v);
                    dst[bpos] = ((v32 + ((v32 >> 31) & mask)) >> p) as i16;
                }
            }
        }
    }
}

struct DeltaTile {
    data: Box<[[i8; 32]; 64]>,
    base: usize,
    len: usize,
    dirty_bands: u64,
}

impl DeltaTile {
    fn new() -> Self {
        Self {
            data: vec![[0i8; 32]; 64].into_boxed_slice().try_into().unwrap(),
            base: 0,
            len: 0,
            dirty_bands: 0,
        }
    }

    #[inline(always)]
    fn is_dirty(&self) -> bool {
        self.dirty_bands != 0
    }

    #[inline(always)]
    fn record_block(&mut self, slot: usize, block: &[i16; 64], delta_mask: u64) {
        let mut m = delta_mask;
        while m != 0 {
            let bpos = m.trailing_zeros() as usize;
            m &= m - 1;
            self.data[bpos][slot] = ((block[bpos] >> 15) | 1) as i8;
        }
        self.dirty_bands |= delta_mask;
    }

    #[inline(never)]
    fn flush_to(&mut self, flat: &mut [i16], stride: usize, shift: i32) -> Option<usize> {
        let mut dirty = self.dirty_bands;
        if dirty == 0 {
            return None;
        }
        let base = self.base;
        let len = self.len;
        let mut fail_slot = usize::MAX;
        if len == 32 {
            let mut tmp = [0i16; 32];
            while dirty != 0 {
                let bpos = dirty.trailing_zeros() as usize;
                dirty &= dirty - 1;
                let row = &mut flat[bpos * stride + base..bpos * stride + base + 32];
                let deltas = &mut self.data[bpos];
                let mut ovf = 0u32;
                for ((t, &cur), &d) in tmp.iter_mut().zip(row.iter()).zip(deltas.iter()) {
                    let next = i32::from(cur) + i32::from(d) * shift;
                    ovf |= (next + 32768) as u32;
                    *t = next as i16;
                }
                if (ovf & !0xFFFF) == 0 && fail_slot == usize::MAX {
                    row.copy_from_slice(&tmp);
                } else if (ovf & !0xFFFF) != 0 {
                    for (slot, (&cur, &d)) in row.iter().zip(deltas.iter()).enumerate() {
                        if slot >= fail_slot {
                            break;
                        }
                        if checked_short(i32::from(cur) + i32::from(d) * shift).is_none() {
                            fail_slot = slot;
                            break;
                        }
                    }
                }
                *deltas = [0i8; 32];
            }
            self.dirty_bands = 0;
            return if fail_slot != usize::MAX {
                Some(base + fail_slot)
            } else {
                None
            };
        }
        while dirty != 0 {
            let bpos = dirty.trailing_zeros() as usize;
            dirty &= dirty - 1;
            let row = &mut flat[bpos * stride + base..bpos * stride + base + len];
            let deltas = &mut self.data[bpos];
            let mut ovf = 0u32;
            for (&cur, &d) in row.iter().zip(deltas[..len].iter()) {
                let next = i32::from(cur) + i32::from(d) * shift;
                ovf |= (next + 32768) as u32;
            }
            if (ovf & !0xFFFF) == 0 && fail_slot == usize::MAX {
                for (dst, &d) in row.iter_mut().zip(deltas[..len].iter()) {
                    *dst = (i32::from(*dst) + i32::from(d) * shift) as i16;
                }
            } else if (ovf & !0xFFFF) != 0 {
                for (slot, (&cur, &d)) in row.iter().zip(deltas[..len].iter()).enumerate() {
                    if slot >= fail_slot {
                        break;
                    }
                    if checked_short(i32::from(cur) + i32::from(d) * shift).is_none() {
                        fail_slot = slot;
                        break;
                    }
                }
            }
            *deltas = [0i8; 32];
        }
        self.dirty_bands = 0;
        if fail_slot != usize::MAX {
            Some(base + fail_slot)
        } else {
            None
        }
    }
}

struct WriteTile {
    data: Box<[[i16; 64]; 32]>,
    base: usize,
    written_mask: u32,
    max_eob: usize,
}

impl WriteTile {
    fn new() -> Self {
        Self {
            data: vec![[0i16; 64]; 32].into_boxed_slice().try_into().unwrap(),
            base: 0,
            written_mask: 0,
            max_eob: 0,
        }
    }

    #[inline(always)]
    fn is_dirty(&self) -> bool {
        self.written_mask != 0
    }

    #[inline(never)]
    fn flush_to(&mut self, flat: &mut [i16], stride: usize, from: usize) {
        let mask = self.written_mask;
        if mask == 0 {
            return;
        }
        let base = self.base;
        let max_eob = self.max_eob;
        if mask == u32::MAX {
            for bpos in from..max_eob {
                let row = &mut flat[bpos * stride + base..bpos * stride + base + 32];
                for (dst, src) in row.iter_mut().zip(self.data.iter()) {
                    *dst = src[bpos];
                }
            }
        } else {
            for bpos in from..max_eob {
                let row = &mut flat[bpos * stride + base..];
                let mut m = mask;
                while m != 0 {
                    let i = m.trailing_zeros() as usize;
                    m &= m - 1;
                    row[i] = self.data[i][bpos];
                }
            }
        }
        self.written_mask = 0;
        self.max_eob = 0;
    }

    #[inline(always)]
    fn flush_scaled_to(
        &mut self,
        flat: &mut [i16],
        stride: usize,
        from: usize,
        sal: u8,
    ) -> bool {
        let mask = self.written_mask;
        if mask == 0 {
            return true;
        }
        let shift = 1i32 << sal;
        let base = self.base;
        let max_eob = self.max_eob;
        if mask == u32::MAX {
            for bpos in from..max_eob {
                let row = &mut flat[bpos * stride + base..bpos * stride + base + 32];
                for (dst, src) in row.iter_mut().zip(self.data.iter()) {
                    let Some(scaled) = checked_short(i32::from(src[bpos]) * shift) else {
                        self.written_mask = 0;
                        self.max_eob = 0;
                        return false;
                    };
                    *dst = scaled;
                }
            }
        } else {
            for bpos in from..max_eob {
                let row = &mut flat[bpos * stride + base..];
                let mut m = mask;
                while m != 0 {
                    let i = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let Some(scaled) = checked_short(i32::from(self.data[i][bpos]) * shift) else {
                        self.written_mask = 0;
                        self.max_eob = 0;
                        return false;
                    };
                    row[i] = scaled;
                }
            }
        }
        self.written_mask = 0;
        self.max_eob = 0;
        true
    }
}

#[inline]
fn check_scan_huff_tables_for_scan(
    geom: &ImageGeometry,
    scan: &ScanParams,
    htset: &[[bool; 4]; 2],
    scnc: usize,
    stage: StageId,
) -> Result<(), CodecError> {
    for &cmp in &scan.cs_cmp[..scan.cs_cmpc] {
        let ci = &geom.cmpnfo[cmp];
        let need_dc = matches!(geom.jpegtype, JpegType::Sequential)
            || ((scan.cs_cmpc > 1 || scan.cs_to == 0) && scan.cs_sah == 0);
        let need_ac = matches!(geom.jpegtype, JpegType::Sequential)
            || (scan.cs_cmpc == 1 && scan.cs_to > 0);
        if (need_dc && !htset[0][ci.huffdc]) || (need_ac && !htset[1][ci.huffac]) {
            return Err(CodecError::fatal(
                stage,
                format!("huffman table missing in scan{scnc}"),
            ));
        }
    }
    Ok(())
}

fn validate_scan_layout(
    geom: &ImageGeometry,
    scan: &ScanParams,
    stage: StageId,
) -> Result<(), CodecError> {
    match geom.jpegtype {
        JpegType::Sequential => {
            if scan.cs_from != 0 || scan.cs_to != 63 || scan.cs_sah != 0 || scan.cs_sal != 0 {
                return Err(CodecError::fatal(
                    stage,
                    "invalid spectral parameters for sequential scan",
                ));
            }
        }
        JpegType::Progressive => {
            if (scan.cs_from == 0 && scan.cs_to != 0)
                || (scan.cs_from > 0 && scan.cs_cmpc != 1)
                || (scan.cs_sah > 0 && scan.cs_sah != scan.cs_sal + 1)
            {
                return Err(CodecError::fatal(
                    stage,
                    "invalid progressive scan parameters",
                ));
            }
        }
        JpegType::Unknown => {
            return Err(CodecError::fatal(
                stage,
                "header information is incomplete",
            ));
        }
    }
    Ok(())
}

fn validate_scan_progression(
    geom: &ImageGeometry,
    scan: &ScanParams,
    prog_al: &mut [[i8; 64]; 4],
    stage: StageId,
) -> Result<(), CodecError> {
    validate_scan_layout(geom, scan, stage)?;
    for &cmp in &scan.cs_cmp[..scan.cs_cmpc] {
        for slot in &mut prog_al[cmp][scan.cs_from..=scan.cs_to] {
            if scan.cs_sah == 0 {
                if *slot != -1 {
                    return Err(CodecError::fatal(
                        stage,
                        "duplicate spectral band in scan progression",
                    ));
                }
            } else if *slot != scan.cs_sah as i8 {
                return Err(CodecError::fatal(
                    stage,
                    "invalid successive approximation progression",
                ));
            }
            *slot = scan.cs_sal as i8;
        }
    }
    Ok(())
}

fn jpg_encode_eobrun(
    huffw: &mut BitWriter,
    actbl: &HuffCodes,
    eobrun: &mut i32,
    allow_split: bool,
) -> bool {
    while *eobrun > 0 {
        if actbl.max_eobrun == 0 {
            return false;
        }
        let top_s = (31 - (*eobrun as u32).leading_zeros()).min(14) as usize;
        let s = if actbl.clen[top_s << 4] > 0 {
            top_s
        } else if let Some(found) = (0..top_s).rev().find(|&k| actbl.clen[k << 4] > 0) {
            found
        } else {
            return false;
        };
        let max_for_s = (2i32 << s) - 1;
        let chunk = (*eobrun).min(max_for_s);
        if !allow_split && chunk < *eobrun {
            return false;
        }
        let hc = s << 4;
        let n = e_envli_fast(s as u32, chunk) as u16;
        let clen = u32::from(actbl.clen[hc]);
        let combined = (u32::from(actbl.cval[hc]) << (s as u32)) | u32::from(n);
        if !huffw.write_u32_clean(combined, clen + (s as u32)) {
            return false;
        }
        *eobrun -= chunk;
    }
    true
}

struct CrBitBuf {
    words: Vec<u32>,
    cur: u32,
    bits: u32,
    oom: bool,
}

impl CrBitBuf {
    fn new() -> Self {
        let mut words = Vec::new();
        let _ = words.try_reserve(128);
        Self {
            words,
            cur: 0,
            bits: 0,
            oom: false,
        }
    }

    #[inline(always)]
    fn is_empty(&self) -> bool {
        self.words.is_empty() && self.bits == 0
    }

    #[inline(always)]
    fn push_bit(&mut self, bit: u32) -> bool {
        self.cur = (self.cur << 1) | (bit & 1);
        self.bits += 1;
        if self.bits == 32 {
            if self.words.len() == self.words.capacity() {
                let grow = self.words.capacity().max(128);
                if self.words.try_reserve(grow).is_err() {
                    self.oom = true;
                    return false;
                }
            }
            self.words.push(self.cur);
            self.cur = 0;
            self.bits = 0;
        }
        true
    }

    #[inline]
    fn flush_to(&mut self, huffw: &mut BitWriter) -> bool {
        for &w in &self.words {
            if !huffw.write_u32_clean(w, 32) {
                return false;
            }
        }
        self.words.clear();
        if self.bits != 0 {
            if !huffw.write_u32_clean(self.cur, self.bits) {
                return false;
            }
            self.cur = 0;
            self.bits = 0;
        }
        true
    }
}

#[inline]
fn jpg_decode_block_seq(
    huffr: &mut BitReader<'_>,
    dctree: &HuffTree,
    actree: &HuffTree,
    block: &mut [i16; 64],
) -> i32 {
    *block = [0i16; 64];
    let mut eob = 64i32;

    block[0] = if huffr.ensure_bits_25() {
        let peek = huffr.peek_9_unchecked();
        let len = dctree.lut_len[peek];
        if len > 0 {
            let s = u32::from(dctree.lut_sym[peek]);
            huffr.consume_bits_fast(u32::from(len));
            if s > 12 {
                return -1;
            }
            if s == 0 {
                0
            } else {
                devli_nz_fast(s, huffr.read_unchecked_nz(s))
            }
        } else {
            let hc = jpg_next_huffcode(huffr, dctree);
            if !(0..=12).contains(&hc) {
                return -1;
            }
            let s = hc as u32;
            let n = huffr.read(s as i32);
            devli_fast(s, n)
        }
    } else {
        let hc = jpg_next_huffcode(huffr, dctree);
        if !(0..=12).contains(&hc) {
            return -1;
        }
        let s = hc as u32;
        let n = huffr.read(s as i32);
        devli_fast(s, n)
    };

    let mut bpos = 1usize;
    while bpos < 64 {
        if huffr.ensure_bits_25() {
            let peek = huffr.peek_9_unchecked();
            let len = actree.lut_len[peek];
            if len > 0 {
                let hc_u8 = actree.lut_sym[peek];
                huffr.consume_bits_fast(u32::from(len));
                if hc_u8 == 0 {
                    eob = bpos as i32;
                    break;
                }
                let z = (hc_u8 >> 4) as usize;
                let s = u32::from(hc_u8 & 0x0F);
                if s.wrapping_sub(1) < 11 {
                    let n = huffr.read_unchecked_nz(s);
                    bpos += z;
                    if bpos >= 64 {
                        return -1;
                    }
                    block[bpos] = devli_nz_fast(s, n);
                    bpos += 1;
                    continue;
                } else if hc_u8 == 0xF0 {
                    if z + bpos >= 64 {
                        return -1;
                    }
                    bpos += 16;
                    continue;
                } else {
                    return -1;
                }
            }
        }
        let hc = jpg_next_huffcode(huffr, actree);
        if hc > 0 {
            let hc_u8 = hc as u8;
            let z = lbits_u8(hc_u8, 4) as usize;
            let s = rbits_u8(hc_u8, 4);
            if (s == 0 && z != 15) || s > 11 {
                return -1;
            }
            let n = huffr.read(s as i32);
            if z + bpos >= 64 {
                return -1;
            }
            bpos += z;
            block[bpos] = devli_fast(s, n);
            bpos += 1;
        } else if hc == 0 {
            eob = bpos as i32;
            break;
        } else {
            return -1;
        }
    }

    eob
}

#[inline]
fn jpg_encode_block_seq(
    huffw: &mut BitWriter,
    dctbl: &HuffCodes,
    actbl: &HuffCodes,
    dc_diff: i32,
    block: &[i16; 64],
) -> i32 {
    let s = jpg_vli_bitlen(dc_diff) as u32;
    if s > 12 {
        return -1;
    }
    let dclen = u32::from(dctbl.clen[s as usize]);
    if dclen == 0 {
        return -1;
    }
    let n = envli_fast(s, dc_diff) as u16;
    let combined_dc = (u32::from(dctbl.cval[s as usize]) << s) | u32::from(n);
    if !huffw.write_u32_clean(combined_dc, dclen + s) {
        return -1;
    }

    let mut nz_mask = 0u64;
    for (chunk_idx, chunk) in block.as_chunks::<8>().0.iter().enumerate() {
        let mut cm = 0u64;
        for (j, &v) in chunk.iter().enumerate() {
            cm |= u64::from(v != 0) << j;
        }
        nz_mask |= cm << (chunk_idx * 8);
    }
    nz_mask &= !1u64;

    let mut prev = 0usize;
    while nz_mask != 0 {
        let bpos = nz_mask.trailing_zeros() as usize;
        nz_mask &= nz_mask - 1;
        let mut z = bpos - prev - 1;
        prev = bpos;
        while z >= 16 {
            let zrllen = u32::from(actbl.clen[0xF0]);
            if zrllen == 0 || !huffw.write_u32_clean(u32::from(actbl.cval[0xF0]), zrllen) {
                return -1;
            }
            z -= 16;
        }
        let val = i32::from(block[bpos]);
        let s = jpg_vli_bitlen(val) as u32;
        if s > 11 {
            return -1;
        }
        let n = envli_fast(s, val) as u16;
        let hc = (z << 4) + (s as usize);
        let aclen = u32::from(actbl.clen[hc]);
        if aclen == 0 {
            return -1;
        }
        let combined_ac = (u32::from(actbl.cval[hc]) << s) | u32::from(n);
        if !huffw.write_u32_clean(combined_ac, aclen + s) {
            return -1;
        }
    }
    if prev < 63 {
        let eoblen = u32::from(actbl.clen[0x00]);
        if eoblen == 0 || !huffw.write_u32_clean(u32::from(actbl.cval[0x00]), eoblen) {
            return -1;
        }
        return (prev + 1) as i32;
    }

    64
}

#[inline]
fn jpg_decode_dc_prg_fs(huffr: &mut BitReader<'_>, dctree: &HuffTree) -> Option<i16> {
    let hc = jpg_next_huffcode(huffr, dctree);
    if !(0..=12).contains(&hc) {
        return None;
    }
    let s = hc as u32;
    let n = huffr.read(s as i32);
    Some(devli_fast(s, n))
}

#[inline]
fn jpg_encode_dc_prg_fs(huffw: &mut BitWriter, dctbl: &HuffCodes, dc_diff: i32) -> bool {
    let s = jpg_vli_bitlen(dc_diff) as u32;
    if s > 12 {
        return false;
    }
    let dclen = u32::from(dctbl.clen[s as usize]);
    if dclen == 0 {
        return false;
    }
    let n = envli_fast(s, dc_diff) as u16;
    let combined = (u32::from(dctbl.cval[s as usize]) << s) | u32::from(n);
    huffw.write_u32_clean(combined, dclen + s)
}

#[inline]
fn jpg_decode_ac_prg_fs(
    huffr: &mut BitReader<'_>,
    actree: &HuffTree,
    block: &mut [i16; 64],
    eobrun: &mut i32,
    from: usize,
    to: usize,
) -> i32 {
    let mut eob = (to + 1) as i32;
    let mut bpos = from;
    while bpos <= to {
        if huffr.ensure_bits_25() {
            let peek = huffr.peek_9_unchecked();
            let len = actree.lut_len[peek];
            if len > 0 {
                let hc_u8 = actree.lut_sym[peek];
                huffr.consume_bits_fast(u32::from(len));
                let l = (hc_u8 >> 4) as usize;
                let r = u32::from(hc_u8 & 0x0F);
                if l == 15 || r > 0 {
                    if r > 11 || l + bpos > to {
                        return -1;
                    }
                    let val = if r == 0 {
                        0i16
                    } else {
                        devli_nz_fast(r, huffr.read_unchecked_nz(r))
                    };
                    block[bpos..bpos + l].fill(0);
                    bpos += l;
                    block[bpos] = val;
                    bpos += 1;
                    continue;
                } else {
                    eob = bpos as i32;
                    let s = l as u32;
                    let n = if s == 0 { 0 } else { huffr.read_unchecked_nz(s) };
                    *eobrun = e_devli_fast(s, n);
                    break;
                }
            }
        }
        let hc = jpg_next_huffcode(huffr, actree);
        if hc < 0 {
            return -1;
        }
        let hc_u8 = hc as u8;
        let l = lbits_u8(hc_u8, 4) as usize;
        let r = rbits_u8(hc_u8, 4);
        if l == 15 || r > 0 {
            if r > 11 {
                return -1;
            }
            let z = l;
            if z + bpos > to {
                return -1;
            }
            let n = huffr.read(r as i32);
            for slot in &mut block[bpos..bpos + z] {
                *slot = 0;
            }
            bpos += z;
            block[bpos] = devli_fast(r, n);
            bpos += 1;
        } else {
            eob = bpos as i32;
            let s = l as u32;
            let n = huffr.read(s as i32);
            *eobrun = e_devli_fast(s, n);
            break;
        }
    }
    eob
}

#[inline]
fn jpg_encode_ac_prg_fs(
    huffw: &mut BitWriter,
    actbl: &HuffCodes,
    block: &[i16; 64],
    eobrun: &mut i32,
    from: usize,
    to: usize,
) -> i32 {
    let mut z = 0usize;
    for &val in &block[from..=to] {
        if val != 0 {
            if *eobrun > 0 && !jpg_encode_eobrun(huffw, actbl, eobrun, true) {
                return -1;
            }
            while z >= 16 {
                let zrllen = u32::from(actbl.clen[0xF0]);
                if zrllen == 0 || !huffw.write_u32_clean(u32::from(actbl.cval[0xF0]), zrllen) {
                    return -1;
                }
                z -= 16;
            }
            let s = jpg_vli_bitlen(i32::from(val)) as u32;
            if s > 11 {
                return -1;
            }
            let n = envli_fast(s, i32::from(val)) as u16;
            let hc = (z << 4) + (s as usize);
            let aclen = u32::from(actbl.clen[hc]);
            if aclen == 0 {
                return -1;
            }
            let combined = (u32::from(actbl.cval[hc]) << s) | u32::from(n);
            if !huffw.write_u32_clean(combined, aclen + s) {
                return -1;
            }
            z = 0;
        } else {
            z += 1;
        }
    }

    if z > 0 {
        if actbl.max_eobrun == 0 {
            return -1;
        }
        *eobrun += 1;
        if *eobrun == i32::from(actbl.max_eobrun) && !jpg_encode_eobrun(huffw, actbl, eobrun, true) {
            return -1;
        }
        return (1 + to - z) as i32;
    }
    (1 + to) as i32
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn jpg_decode_ac_prg_sa(
    huffr: &mut BitReader<'_>,
    actree: &HuffTree,
    block: &mut [i16; 64],
    nz_mask: u64,
    eobrun: &mut i32,
    from: usize,
    to: usize,
    trailing_zrl: &mut bool,
) -> (i32, u64) {
    let mut bpos = from;
    let mut eob = to as i32;
    let mut delta_mask = 0u64;
    let mut nz_cur = nz_mask & (!0u64 << from);
    *trailing_zrl = false;

    if *eobrun == 0 {
        while bpos <= to {
            let hc_u8 = if huffr.ensure_bits_25() {
                let peek = huffr.peek_9_unchecked();
                let len = actree.lut_len[peek];
                if len > 0 {
                    let sym = actree.lut_sym[peek];
                    huffr.consume_bits_fast(u32::from(len));
                    sym
                } else {
                    let hc = jpg_next_huffcode(huffr, actree);
                    if hc < 0 {
                        return (-1, delta_mask);
                    }
                    hc as u8
                }
            } else {
                let hc = jpg_next_huffcode(huffr, actree);
                if hc < 0 {
                    return (-1, delta_mask);
                }
                hc as u8
            };
            let l = lbits_u8(hc_u8, 4) as usize;
            let r = rbits_u8(hc_u8, 4);
            if l == 15 || r > 0 {
                let mut rem_zeros = l;
                let v = if r == 0 {
                    *trailing_zrl = true;
                    0i16
                } else if r == 1 {
                    *trailing_zrl = false;
                    if huffr.read_bit() == 0 { -1 } else { 1 }
                } else {
                    return (-1, delta_mask);
                };
                let mut cur = bpos;
                loop {
                    let next_nz = if nz_cur != 0 {
                        nz_cur.trailing_zeros() as usize
                    } else {
                        to + 1
                    };
                    let gap = next_nz - cur;
                    if rem_zeros < gap {
                        let target = cur + rem_zeros;
                        if v != 0 {
                            delta_mask |= 1u64 << target;
                            block[target] = v;
                        }
                        bpos = target + 1;
                        break;
                    }
                    if next_nz > to {
                        return (-1, delta_mask);
                    }
                    rem_zeros -= gap;
                    let n = u64::from(huffr.read_bit());
                    delta_mask |= n << next_nz;
                    nz_cur &= nz_cur - 1;
                    cur = next_nz + 1;
                }
            } else {
                eob = bpos as i32;
                let s = l as u32;
                let n = huffr.read(s as i32);
                *eobrun = e_devli_fast(s, n);
                break;
            }
        }
    }

    if *eobrun > 0 {
        let mut m = nz_cur;
        while m != 0 {
            let idx = m.trailing_zeros() as usize;
            m &= m - 1;
            let n = u64::from(huffr.read_bit());
            delta_mask |= n << idx;
        }
    }

    (eob, delta_mask)
}

#[inline]
fn jpg_encode_ac_prg_sa(
    huffw: &mut BitWriter,
    storw: &mut CrBitBuf,
    actbl: &HuffCodes,
    block: &[i16; 64],
    eobrun: &mut i32,
    from: usize,
    to: usize,
) -> i32 {
    let mut nz_mask = 0u64;
    let mut pm1_mask = 0u64;
    for (off, &v) in block[from..=to].iter().enumerate() {
        let bpos = from + off;
        let nz = u64::from(v != 0);
        let pm1 = u64::from(v.unsigned_abs() == 1);
        nz_mask |= nz << bpos;
        pm1_mask |= pm1 << bpos;
    }
    let eob = if pm1_mask == 0 {
        from
    } else {
        64 - (pm1_mask.leading_zeros() as usize)
    };

    if eob > from
        && *eobrun > 0
        && (!jpg_encode_eobrun(huffw, actbl, eobrun, storw.is_empty())
            || (!storw.is_empty() && !storw.flush_to(huffw)))
    {
        return -1;
    }

    let mut z = 0usize;
    let mut cur = from;
    let mut m = if eob > from {
        nz_mask & (!0u64 >> (64 - eob))
    } else {
        0
    };
    while m != 0 {
        let bpos = m.trailing_zeros() as usize;
        m &= m - 1;
        z += bpos - cur;
        cur = bpos + 1;
        while z >= 16 {
            let zrllen = u32::from(actbl.clen[0xF0]);
            if zrllen == 0
                || !huffw.write_u32_clean(u32::from(actbl.cval[0xF0]), zrllen)
                || (!storw.is_empty() && !storw.flush_to(huffw))
            {
                return -1;
            }
            z -= 16;
        }
        let val = block[bpos];
        if ((pm1_mask >> bpos) & 1) != 0 {
            let hc = (z << 4) | 1;
            let clen = u32::from(actbl.clen[hc]);
            if clen == 0
                || !huffw
                    .write_u32_clean((u32::from(actbl.cval[hc]) << 1) | u32::from(val > 0), clen + 1)
                || (!storw.is_empty() && !storw.flush_to(huffw))
            {
                return -1;
            }
            z = 0;
        } else if !storw.push_bit(val as u32) {
            return -1;
        }
    }

    if eob < 64 {
        let mut tail = nz_mask & (!0u64 << eob);
        while tail != 0 {
            let bpos = tail.trailing_zeros() as usize;
            tail &= tail - 1;
            if !storw.push_bit(block[bpos] as u32) {
                return -1;
            }
        }
    }

    if eob <= to {
        if actbl.max_eobrun == 0 {
            return -1;
        }
        *eobrun += 1;
        if *eobrun == i32::from(actbl.max_eobrun)
            && (!jpg_encode_eobrun(huffw, actbl, eobrun, storw.is_empty())
                || (!storw.is_empty() && !storw.flush_to(huffw)))
        {
            return -1;
        }
    }

    eob as i32
}

#[inline]
fn jpg_decode_eobrun_sa(huffr: &mut BitReader<'_>, nz_mask: u64) -> u64 {
    let mut delta_mask = 0u64;
    let mut m = nz_mask;
    while m != 0 {
        let idx = m.trailing_zeros() as usize;
        m &= m - 1;
        let n = u64::from(huffr.read_bit());
        delta_mask |= n << idx;
    }
    delta_mask
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn jpg_next_mcupos(
    geom: &ImageGeometry,
    scan: &ScanParams,
    mcu: &mut usize,
    cmp: &mut usize,
    csc: &mut usize,
    sub: &mut usize,
    dpos: &mut usize,
    rstw: &mut usize,
) -> i32 {
    let mut sta = 0i32;

    *sub += 1;
    if *sub >= geom.cmpnfo[*cmp].mbs {
        *sub = 0;
        *csc += 1;
        if *csc >= scan.cs_cmpc {
            *csc = 0;
            *cmp = scan.cs_cmp[0];
            *mcu += 1;
            if *mcu >= geom.mcuc {
                sta = 2;
            } else if scan.rsti > 0 {
                *rstw -= 1;
                if *rstw == 0 {
                    sta = 1;
                }
            }
        } else {
            *cmp = scan.cs_cmp[*csc];
        }
    }

    let ci = &geom.cmpnfo[*cmp];
    // Note: ci.v_samp is C++ `sfh` (vertical) and ci.h_samp is C++ `sfv` (horizontal).
    if ci.v_samp > 1 {
        let row = (*mcu / geom.mcuh) * ci.v_samp + (*sub / ci.h_samp);
        let col = (*mcu % geom.mcuh) * ci.h_samp + (*sub % ci.h_samp);
        *dpos = row * ci.bch + col;
    } else if ci.h_samp > 1 {
        *dpos = (*mcu * ci.mbs) + *sub;
    } else {
        *dpos = *mcu;
    }

    sta
}

#[inline(always)]
fn jpg_next_mcuposn(
    geom: &ImageGeometry,
    scan: &ScanParams,
    cmp: usize,
    dpos: &mut usize,
    rstw: &mut usize,
) -> i32 {
    *dpos += 1;
    let ci = &geom.cmpnfo[cmp];

    if ci.bch != ci.nch && (*dpos % ci.bch) == ci.nch {
        *dpos += ci.bch - ci.nch;
    }
    if ci.bcv != ci.ncv && (*dpos / ci.bch) == ci.ncv {
        *dpos = ci.bc;
    }

    if *dpos >= ci.bc {
        return 2;
    }
    if scan.rsti > 0 {
        *rstw -= 1;
        if *rstw == 0 {
            return 1;
        }
    }
    0
}

#[inline(always)]
fn jpg_skip_eobrun(
    geom: &ImageGeometry,
    scan: &ScanParams,
    cmp: usize,
    dpos: &mut usize,
    rstw: &mut usize,
    eobrun: &mut i32,
) -> i32 {
    let count = *eobrun;
    *eobrun = 0;
    if count <= 0 {
        return 0;
    }
    if scan.rsti == 0 {
        let ci = &geom.cmpnfo[cmp];
        let c = count as usize;
        if ci.bch == ci.nch && ci.bcv == ci.ncv {
            let next = dpos.saturating_add(c);
            if next < ci.bc {
                *dpos = next;
                return 0;
            }
            *dpos = ci.bc;
            return -1;
        } else if ci.bch > 0 && ci.nch > 0 {
            let row = *dpos / ci.bch;
            let col = *dpos % ci.bch;
            if col < ci.nch && row < ci.ncv {
                let lin = row
                    .saturating_mul(ci.nch)
                    .saturating_add(col)
                    .saturating_add(c);
                let total = ci.ncv.saturating_mul(ci.nch);
                if lin < total {
                    let nr = lin / ci.nch;
                    let nc = lin % ci.nch;
                    let next = nr * ci.bch + nc;
                    if next < ci.bc {
                        *dpos = next;
                        return 0;
                    }
                }
                *dpos = ci.bc;
                return -1;
            }
        }
    }
    for _ in 0..count {
        if jpg_next_mcuposn(geom, scan, cmp, dpos, rstw) != 0 {
            return -1;
        }
    }
    0
}

pub fn jpg_parse_jfif(
    geom: &mut ImageGeometry,
    scan: &mut ScanParams,
    mut huff: Option<HuffBuildTarget<'_>>,
    warnings: &mut WarningState,
    segment: &[u8],
    from_pjg: bool,
    stage: StageId,
) -> Result<(), CodecError> {
    let len = segment.len();
    if len < 4 {
        return Err(CodecError::fatal(stage, "unexpected end of header data"));
    }
    let marker_type = segment[1];
    let mut hpos = 4usize;

    match marker_type {
        0xC4 => {
            while hpos < len {
                if hpos + 17 > len {
                    break;
                }
                let lval = lbits_u8(segment[hpos], 4) as usize;
                let rval = rbits_u8(segment[hpos], 4) as usize;
                if lval >= 2 || rval >= 4 {
                    break;
                }
                hpos += 1;
                let Some(sym_count) = jpg_parse_dht_counts(&segment[hpos..]) else {
                    break;
                };
                let skip = 16 + sym_count;
                if hpos + skip > len {
                    break;
                }

                if !from_pjg {
                    let mut seen = [false; 256];
                    for &sym in &segment[hpos + 16..hpos + 16 + sym_count] {
                        let s = usize::from(sym);
                        if seen[s] {
                            warnings.record(
                                stage,
                                "reconstruction of inefficient coding not supported",
                            );
                            break;
                        }
                        seen[s] = true;
                    }
                }

                if let Some(ref mut target) = huff {
                    let clen = &segment[hpos..hpos + 16];
                    let cval = &segment[hpos + 16..hpos + 16 + sym_count];
                    match target {
                        HuffBuildTarget::Decode(d) => {
                            let mut max_eob = 0u16;
                            let mask = jpg_build_huffcodes_with_mask(
                                clen,
                                cval,
                                None,
                                Some(&mut d.trees[lval][rval]),
                                Some(&mut max_eob),
                            );
                            d.max_eobrun[lval][rval] = max_eob;
                            if lval == 1 {
                                d.eob_mask[rval] = mask;
                            }
                            d.htset[lval][rval] = true;
                        }
                        HuffBuildTarget::Encode(e) => {
                            jpg_build_huffcodes(
                                clen,
                                cval,
                                Some(&mut e.codes[lval][rval]),
                                None,
                                None,
                            );
                            e.htset[lval][rval] = true;
                        }
                    }
                }

                hpos += skip;
            }
            if hpos != len {
                return Err(CodecError::fatal(stage, "size mismatch in dht marker"));
            }
            Ok(())
        }
        0xDB => {
            while hpos < len {
                let lval = lbits_u8(segment[hpos], 4) as usize;
                let rval = rbits_u8(segment[hpos], 4) as usize;
                if lval >= 2 || rval >= 4 {
                    break;
                }
                if lval == 0 {
                    if hpos + 65 > len {
                        break;
                    }
                    hpos += 1;
                    for i in 0..64 {
                        let q = u16::from(segment[hpos + i]);
                        geom.qtables[rval][i] = q;
                        if q == 0 {
                            return Err(CodecError::fatal(
                                stage,
                                "invalid quantization value in dqt marker",
                            ));
                        }
                    }
                    hpos += 64;
                } else {
                    if hpos + 129 > len {
                        break;
                    }
                    hpos += 1;
                    for i in 0..64 {
                        let q = b_short(segment[hpos + 2 * i], segment[hpos + 2 * i + 1]);
                        geom.qtables[rval][i] = q;
                        if q == 0 {
                            return Err(CodecError::fatal(
                                stage,
                                "invalid quantization value in dqt marker",
                            ));
                        }
                    }
                    hpos += 128;
                }
            }
            if hpos != len {
                return Err(CodecError::fatal(stage, "size mismatch in dqt marker"));
            }
            Ok(())
        }
        0xDD => {
            if hpos + 2 != len {
                return Err(CodecError::fatal(stage, "size mismatch in dri marker"));
            }
            scan.rsti = usize::from(b_short(segment[hpos], segment[hpos + 1]));
            Ok(())
        }
        0xDA => {
            if hpos + 1 > len {
                return Err(CodecError::fatal(stage, "size mismatch in sos marker"));
            }
            let cs_cmpc = usize::from(segment[hpos]);
            if cs_cmpc == 0 || cs_cmpc > geom.cmpc {
                return Err(CodecError::fatal(
                    stage,
                    format!(
                        "{cs_cmpc} components in scan, only {} are allowed",
                        geom.cmpc
                    ),
                ));
            }
            scan.cs_cmpc = cs_cmpc;
            hpos += 1;
            if !jpg_valid_sos_length(len, cs_cmpc) {
                return Err(CodecError::fatal(stage, "size mismatch in sos marker"));
            }
            for i in 0..cs_cmpc {
                let jid = segment[hpos];
                let Some(cmp) = (0..geom.cmpc).position(|c| geom.cmpnfo[c].jid == jid) else {
                    return Err(CodecError::fatal(
                        stage,
                        "component id mismatch in start-of-scan",
                    ));
                };
                if scan.cs_cmp[..i].contains(&cmp) {
                    return Err(CodecError::fatal(
                        stage,
                        "duplicate component in start-of-scan",
                    ));
                }
                if i > 0 && cmp < scan.cs_cmp[i - 1] {
                    return Err(CodecError::fatal(
                        stage,
                        "component order mismatch in start-of-scan",
                    ));
                }
                scan.cs_cmp[i] = cmp;
                let huffdc = lbits_u8(segment[hpos + 1], 4) as usize;
                let huffac = rbits_u8(segment[hpos + 1], 4) as usize;
                if huffdc >= 4 || huffac >= 4 {
                    return Err(CodecError::fatal(
                        stage,
                        "huffman table number mismatch",
                    ));
                }
                geom.cmpnfo[cmp].huffdc = huffdc;
                geom.cmpnfo[cmp].huffac = huffac;
                hpos += 2;
            }
            if cs_cmpc > 1 {
                let mut mcu_blocks = 0usize;
                for &c in &scan.cs_cmp[..cs_cmpc] {
                    mcu_blocks += geom.cmpnfo[c].h_samp * geom.cmpnfo[c].v_samp;
                }
                if mcu_blocks > 10 {
                    return Err(CodecError::fatal(
                        stage,
                        "sampling factors too large for interleaved scan",
                    ));
                }
            }
            scan.cs_from = usize::from(segment[hpos]);
            scan.cs_to = usize::from(segment[hpos + 1]);
            scan.cs_sah = lbits_u8(segment[hpos + 2], 4) as u8;
            scan.cs_sal = rbits_u8(segment[hpos + 2], 4) as u8;
            if scan.cs_from > scan.cs_to || scan.cs_from > 63 || scan.cs_to > 63 {
                return Err(CodecError::fatal(
                    stage,
                    "spectral selection parameter out of range",
                ));
            }
            if scan.cs_sah >= 14 || scan.cs_sal >= 14 {
                return Err(CodecError::fatal(
                    stage,
                    "successive approximation parameter out of range",
                ));
            }
            Ok(())
        }
        0xC0..=0xC2 => {
            if !matches!(geom.jpegtype, JpegType::Unknown) {
                return Err(CodecError::fatal(stage, "multiple sof markers in header"));
            }
            geom.jpegtype = if marker_type == 0xC2 {
                JpegType::Progressive
            } else {
                JpegType::Sequential
            };
            if hpos + 6 > len {
                return Err(CodecError::fatal(stage, "size mismatch in sof marker"));
            }
            let precision = segment[hpos];
            if precision != 8 {
                return Err(CodecError::fatal(
                    stage,
                    format!("{precision} bit data precision is not supported"),
                ));
            }
            geom.imgheight = usize::from(b_short(segment[hpos + 1], segment[hpos + 2]));
            geom.imgwidth = usize::from(b_short(segment[hpos + 3], segment[hpos + 4]));
            geom.cmpc = usize::from(segment[hpos + 5]);
            if geom.imgwidth == 0 || geom.imgheight == 0 {
                return Err(CodecError::fatal(
                    stage,
                    format!(
                        "resolution is {}x{}, possible malformed JPEG",
                        geom.imgwidth, geom.imgheight
                    ),
                ));
            }
            if geom.cmpc == 0 || geom.cmpc > 4 {
                return Err(CodecError::fatal(
                    stage,
                    format!("image has {} components, 1..4 are supported", geom.cmpc),
                ));
            }
            hpos += 6;
            if hpos + geom.cmpc * 3 != len {
                return Err(CodecError::fatal(stage, "size mismatch in sof marker"));
            }
            for cmp in 0..geom.cmpc {
                let jid = segment[hpos];
                if (0..cmp).any(|prev| geom.cmpnfo[prev].jid == jid) {
                    return Err(CodecError::fatal(
                        stage,
                        "duplicate component id in sof marker",
                    ));
                }
                geom.cmpnfo[cmp].jid = jid;
                let h_samp = lbits_u8(segment[hpos + 1], 4) as usize;
                let v_samp = rbits_u8(segment[hpos + 1], 4) as usize;
                if !(1..=4).contains(&h_samp) || !(1..=4).contains(&v_samp) {
                    return Err(CodecError::fatal(
                        stage,
                        "invalid sampling factor in sof marker",
                    ));
                }
                let qidx = segment[hpos + 2];
                if qidx >= 4 {
                    return Err(CodecError::fatal(
                        stage,
                        "quantization table index out of range",
                    ));
                }
                geom.cmpnfo[cmp].h_samp = h_samp;
                geom.cmpnfo[cmp].v_samp = v_samp;
                geom.cmpnfo[cmp].qtable_idx = Some(qidx);
                hpos += 3;
            }
            Ok(())
        }
        0xC3 => Err(CodecError::fatal(
            stage,
            "sof3 marker found, image is coded lossless",
        )),
        0xC5 => Err(CodecError::fatal(
            stage,
            "sof5 marker found, image is coded diff. sequential",
        )),
        0xC6 => Err(CodecError::fatal(
            stage,
            "sof6 marker found, image is coded diff. progressive",
        )),
        0xC7 => Err(CodecError::fatal(
            stage,
            "sof7 marker found, image is coded diff. lossless",
        )),
        0xC9 => Err(CodecError::fatal(
            stage,
            "sof9 marker found, image is coded arithm. sequential",
        )),
        0xCA => Err(CodecError::fatal(
            stage,
            "sof10 marker found, image is coded arithm. progressive",
        )),
        0xCB => Err(CodecError::fatal(
            stage,
            "sof11 marker found, image is coded arithm. lossless",
        )),
        0xCD => Err(CodecError::fatal(
            stage,
            "sof13 marker found, image is coded arithm. diff. sequential",
        )),
        0xCE => Err(CodecError::fatal(
            stage,
            "sof14 marker found, image is coded arithm. diff. progressive",
        )),
        0xCF => Err(CodecError::fatal(
            stage,
            "sof15 marker found, image is coded arithm. diff. lossless",
        )),
        0xCC => {
            if !(len - 4).is_multiple_of(2) {
                return Err(CodecError::fatal(stage, "size mismatch in dac marker"));
            }
            Ok(())
        }
        0xE0..=0xEF | 0xFE => Ok(()),
        0x00 | 0x01 | 0xFF => Err(CodecError::fatal(
            stage,
            "unsupported fill byte or standalone marker in header",
        )),
        0xD0..=0xD7 => Err(CodecError::fatal(stage, "rst marker found out of place")),
        0xD8 => Err(CodecError::fatal(stage, "soi marker found out of place")),
        0xD9 => Err(CodecError::fatal(stage, "eoi marker found out of place")),
        other => {
            if !from_pjg {
                warnings.record(stage, format!("unknown marker found: FF {:2X}", other));
            }
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn jpg_setup_imginfo(
    hdrdata: &[u8],
    huff_len: usize,
    stream_bytes: usize,
    geom: &mut ImageGeometry,
    scan: &mut ScanParams,
    coeffs: &mut CoeffStorage,
    settings: &mut CodecSettings,
    warnings: &mut WarningState,
    from_pjg: bool,
    stage: StageId,
) -> Result<(), CodecError> {
    jpg_setup_imginfo_with_alloc(
        hdrdata,
        huff_len,
        stream_bytes,
        geom,
        scan,
        coeffs,
        settings,
        warnings,
        from_pjg,
        stage,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn scan_hdr_tables(
    hdrdata: &[u8],
    geom: &mut ImageGeometry,
    scan: &mut ScanParams,
    warnings: &mut WarningState,
    from_pjg: bool,
    stage: StageId,
    mut cmp_qtables: Option<&mut [u16]>,
    mut sos_dc: Option<&mut ([u8; 32], usize)>,
) -> Result<bool, CodecError> {
    if cmp_qtables.is_some() {
        geom.qtables = [[0; 64]; 4];
        geom.jpegtype = JpegType::Unknown;
        geom.cmpc = 0;
    }
    let mut hpos = 0usize;
    let mut saw_sos = false;
    let mut dqt_after_sos = false;

    while hpos < hdrdata.len() {
        let (seg_type, len) =
            read_header_segment(hdrdata, hpos).map_err(|e| e.with_stage_if_none(stage))?;
        let replay = cmp_qtables.is_some();
        if (!replay && seg_type != 0xDA && seg_type != 0xC4 && seg_type != 0xDD)
            || (replay && matches!(seg_type, 0xDB | 0xC0 | 0xC1 | 0xC2))
        {
            if !replay && seg_type == 0xDB && saw_sos {
                dqt_after_sos = true;
            }
            jpg_parse_jfif(
                geom,
                scan,
                None,
                warnings,
                &hdrdata[hpos..hpos + len],
                from_pjg,
                stage,
            )?;
        } else if seg_type == 0xDA && len >= 10 {
            saw_sos = true;
            let ns = usize::from(hdrdata[hpos + 4]);
            if jpg_valid_sos_length(len, ns) {
                let ss = usize::from(hdrdata[hpos + 5 + 2 * ns]);
                let se = usize::from(hdrdata[hpos + 6 + 2 * ns]);
                let ah = (hdrdata[hpos + 7 + 2 * ns] >> 4) & 0x0F;
                if let Some((list, cnt)) = sos_dc.as_deref_mut() {
                    if ss == 0 && ah == 0 {
                        for k in 0..ns {
                            if *cnt < list.len() {
                                list[*cnt] = hdrdata[hpos + 5 + 2 * k];
                                *cnt += 1;
                            }
                        }
                    }
                }
                if geom.cmpc > 0 {
                    for k in 0..ns {
                        let jid = hdrdata[hpos + 5 + 2 * k];
                        if let Some(cmp) = (0..geom.cmpc).position(|c| geom.cmpnfo[c].jid == jid) {
                            let qidx = geom.cmpnfo[cmp].qtable_idx;
                            if let Some(cqt) = cmp_qtables.as_deref_mut() {
                                if ah == 0 && ss <= se && se < 64 {
                                    let qi = usize::from(qidx.unwrap_or(0));
                                    let base = cmp * 64;
                                    cqt[base + ss..=base + se]
                                        .copy_from_slice(&geom.qtables[qi][ss..=se]);
                                }
                            } else if !qidx.is_some_and(|q| geom.qtables[usize::from(q)][0] != 0) {
                                return Err(CodecError::fatal(
                                    stage,
                                    "header information is incomplete",
                                ));
                            }
                        }
                    }
                }
            }
        }
        hpos += len;
    }
    Ok(dqt_after_sos)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn jpg_setup_imginfo_with_alloc(
    hdrdata: &[u8],
    huff_len: usize,
    stream_bytes: usize,
    geom: &mut ImageGeometry,
    scan: &mut ScanParams,
    coeffs: &mut CoeffStorage,
    settings: &mut CodecSettings,
    warnings: &mut WarningState,
    from_pjg: bool,
    stage: StageId,
    alloc_buffers: bool,
) -> Result<(), CodecError> {
    *geom = ImageGeometry::default();
    let mut sos_dc = ([0u8; 32], 0usize);
    let dqt_after_sos = scan_hdr_tables(
        hdrdata,
        geom,
        scan,
        warnings,
        from_pjg,
        stage,
        None,
        Some(&mut sos_dc),
    )?;
    let (sos_dc_list, sos_dc_cnt) = sos_dc;

    if geom.cmpc == 0 {
        return Err(CodecError::fatal(
            stage,
            "header contains incomplete information",
        ));
    }
    for cmp in 0..geom.cmpc {
        let ci = &geom.cmpnfo[cmp];
        let Some(qidx) = ci.qtable_idx else {
            return Err(CodecError::fatal(stage, "header information is incomplete"));
        };
        if !(1..=4).contains(&ci.v_samp)
            || !(1..=4).contains(&ci.h_samp)
            || geom.qtables[usize::from(qidx)][0] == 0
            || matches!(geom.jpegtype, JpegType::Unknown)
        {
            return Err(CodecError::fatal(stage, "header information is incomplete"));
        }
    }
    if dqt_after_sos {
        let mut cqt = try_zeroed_vec(256)?;
        scan_hdr_tables(hdrdata, geom, scan, warnings, from_pjg, stage, Some(&mut cqt), None)?;
        for cmp in 0..geom.cmpc {
            let qi = usize::from(geom.cmpnfo[cmp].qtable_idx.unwrap_or(0));
            for bp in 0..64 {
                if cqt[cmp * 64 + bp] == 0 {
                    cqt[cmp * 64 + bp] = geom.qtables[qi][bp];
                }
            }
        }
        geom.cmp_qtables = cqt;
    }

    for cmp in 0..geom.cmpc {
        if geom.cmpnfo[cmp].v_samp > geom.max_v_samp {
            geom.max_v_samp = geom.cmpnfo[cmp].v_samp;
        }
        if geom.cmpnfo[cmp].h_samp > geom.max_h_samp {
            geom.max_h_samp = geom.cmpnfo[cmp].h_samp;
        }
    }
    // max_v_samp = max(V_i) (C++ sfhm -> vertical MCU pixels), max_h_samp = max(H_i) (C++ sfvm -> horizontal MCU pixels).
    let mcu_px_v = 8 * geom.max_v_samp;
    let mcu_px_h = 8 * geom.max_h_samp;
    geom.mcuv = geom.imgheight.div_ceil(mcu_px_v);
    geom.mcuh = geom.imgwidth.div_ceil(mcu_px_h);
    if (geom.mcuv as u64).saturating_mul(geom.mcuh as u64) > MAX_MCU_GRID {
        return Err(CodecError::fatal(
            stage,
            "image dimensions exceed maximum supported size",
        ));
    }
    geom.mcuc = geom.mcuv * geom.mcuh;

    // Exact c_lim=255 upper bound across zdst_high + zdst_low(x,y) + dc is 254.56 blocks/byte;
    // +4096 covers tiny streams and implicit EOF zero padding.
    const MAX_BLOCKS_PER_BYTE_PJG: u64 = 256;
    const BLOCK_SLACK_PJG: u64 = 4096;
    let sb = stream_bytes as u64;
    let mut max_blocks = if sb == 0 {
        MAX_MCU_GRID
    } else {
        let scaled = if sb <= ((MAX_MCU_GRID - BLOCK_SLACK_PJG) / MAX_BLOCKS_PER_BYTE_PJG) {
            sb * MAX_BLOCKS_PER_BYTE_PJG + BLOCK_SLACK_PJG
        } else {
            MAX_MCU_GRID
        };
        scaled.clamp(4096, MAX_MCU_GRID)
    };

    if !from_pjg {
        let huff_bytes = huff_len as u64;
        let huff_scaled = if huff_bytes <= (MAX_MCU_GRID / 64) {
            huff_bytes * 64
        } else {
            MAX_MCU_GRID
        };
        if matches!(geom.jpegtype, JpegType::Sequential) {
            max_blocks = huff_scaled.clamp(4096, MAX_MCU_GRID);
        } else if matches!(geom.jpegtype, JpegType::Progressive) {
            let mut sos_dc_jids = 0u32;
            for &jid in &sos_dc_list[..sos_dc_cnt] {
                for (cmp, ci) in geom.cmpnfo[..geom.cmpc].iter().enumerate() {
                    if ci.jid == jid {
                        sos_dc_jids |= 1u32 << cmp;
                    }
                }
            }
            let full_dc_mask = (1u32 << geom.cmpc) - 1;
            if (sos_dc_jids & full_dc_mask) == full_dc_mask {
                max_blocks = huff_scaled.clamp(4096, MAX_MCU_GRID);
            } else {
                warnings.record_if_none(stage, "incomplete progressive scan script");
                if warnings.should_abort(settings.err_tol) {
                    return Err(warnings.clone().into_error());
                }
                max_blocks = huff_scaled.clamp(262_144, MAX_MCU_GRID);
            }
        }
    }

    let mut total_blocks = 0u64;
    for cmp in 0..geom.cmpc {
        let h_samp = geom.cmpnfo[cmp].h_samp;
        let v_samp = geom.cmpnfo[cmp].v_samp;
        let mbs = h_samp * v_samp;
        let bcv = geom.mcuv * v_samp;
        let bch = geom.mcuh * h_samp;
        let cmp_bc = (bcv as u64) * (bch as u64);
        total_blocks += cmp_bc;
        if cmp_bc == 0 || total_blocks > max_blocks {
            return Err(CodecError::fatal(
                stage,
                "image dimensions exceed maximum supported size",
            ));
        }
        let ncv = (((geom.imgheight as u64) * (v_samp as u64) + ((mcu_px_v - 1) as u64))
            / (mcu_px_v as u64)) as usize;
        let nch = (((geom.imgwidth as u64) * (h_samp as u64) + ((mcu_px_h - 1) as u64))
            / (mcu_px_h as u64)) as usize;

        let ci = &mut geom.cmpnfo[cmp];
        ci.mbs = mbs;
        ci.bcv = bcv;
        ci.bch = bch;
        ci.bc = cmp_bc as usize;
        ci.ncv = ncv;
        ci.nch = nch;
        ci.nc = ncv * nch;
        ci.sid = if geom.cmpc <= 3 { cmp } else { 0 };
    }

    if alloc_buffers {
        for cmp in 0..geom.cmpc {
            let bc = geom.cmpnfo[cmp].bc;
            let stride = compute_band_stride(bc);
            let total = stride.checked_mul(64).ok_or(CodecError::OutOfMemory)?;
            coeffs.band_stride[cmp] = stride;
            coeffs.colldata[cmp] = try_zeroed_vec(total)?;
            coeffs.zdstdata[cmp] = try_zeroed_vec(bc)?;
            coeffs.eobxhigh[cmp] = try_zeroed_vec(bc)?;
            coeffs.eobyhigh[cmp] = try_zeroed_vec(bc)?;
            coeffs.zdstxlow[cmp] = try_zeroed_vec(bc)?;
            coeffs.zdstylow[cmp] = try_zeroed_vec(bc)?;
        }
    } else {
        for cmp in 0..4 {
            coeffs.band_stride[cmp] = 0;
            coeffs.colldata[cmp].clear();
            coeffs.zdstdata[cmp].clear();
            coeffs.eobxhigh[cmp].clear();
            coeffs.eobyhigh[cmp].clear();
            coeffs.zdstxlow[cmp].clear();
            coeffs.zdstylow[cmp].clear();
        }
    }
    coeffs.zdist_valid = false;

    if settings.auto_set {
        settings.segm_cnt = [10; 4];
        settings.nois_trs = [6; 4];
        for cmp in 0..geom.cmpc {
            let sid = geom.cmpnfo[cmp].sid;
            let bc = geom.cmpnfo[cmp].bc as u32;
            let mut i = 0usize;
            while CONF_SETS[i][sid] > bc {
                i += 1;
            }
            settings.segm_cnt[cmp] = CONF_SEGM[i][sid];
            settings.nois_trs[cmp] = CONF_NTRS[i][sid];
        }
    }

    Ok(())
}

pub fn jpg_rebuild_header_with_stage(
    hdrdata: &mut Vec<u8>,
    stage: StageId,
) -> Result<(), CodecError> {
    let mut rebuilt = Vec::new();
    let mut hpos = 0usize;
    while hpos < hdrdata.len() {
        let (seg_type, len) = read_header_segment(hdrdata, hpos)
            .map_err(|e| e.with_stage_if_none(stage))?;
        if matches!(
            seg_type,
            0xDA | 0xC4 | 0xDB | 0xC0 | 0xC1 | 0xC2 | 0xDD
        ) {
            rebuilt
                .try_reserve(len)
                .map_err(|_| CodecError::OutOfMemory)?;
            rebuilt.extend_from_slice(&hdrdata[hpos..hpos + len]);
        }
        hpos += len;
    }
    *hdrdata = rebuilt;
    Ok(())
}

pub fn jpg_rebuild_header(hdrdata: &mut Vec<u8>) -> Result<(), CodecError> {
    jpg_rebuild_header_with_stage(hdrdata, StageId::None)
}

#[inline(never)]
fn try_push_u32(v: &mut Vec<u32>, val: u32) -> Result<(), CodecError> {
    v.try_reserve(1).map_err(|_| CodecError::OutOfMemory)?;
    v.push(val);
    Ok(())
}

pub fn read_jpeg(
    reader: &mut ByteReader<'_>,
    bufs: &mut JpegBuffers,
    geom: &mut ImageGeometry,
    scan: &mut ScanParams,
    coeffs: &mut CoeffStorage,
    settings: &mut CodecSettings,
    warnings: &mut WarningState,
) -> Result<(), CodecError> {
    let stage = StageId::ReadJpeg;
    let mut seg_type = 0x00u8;
    let mut crst: usize;
    let mut cpos: u32;

    bufs.scnc = 0;
    bufs.rstc = 0;
    bufs.rst_err.clear();
    bufs.has_rst_err = false;
    bufs.padbit = -1;
    bufs.scnp.clear();
    try_push_u32(&mut bufs.scnp, 0)?;
    bufs.rstp.clear();
    bufs.scan_rst_end.clear();
    let mut rst_order_err = false;

    let mut hdrw = Vec::<u8>::new();
    let mut huffw = Vec::<u8>::new();
    let init_huff_cap = reader.total_len().min(16 << 20);
    let _ = huffw.try_reserve(init_huff_cap);
    bufs.hdrdata.clear();
    bufs.huffdata.clear();
    bufs.grbgdata.clear();

    let mut scan_rst = Vec::<u32>::new();
    let mut seg_first_two = [0u8; 2];

    loop {
        if seg_type == 0xDA {
            cpos = 0;
            crst = 0;
            let scan_start = huffw.len();
            scan_rst.clear();

            loop {
                let rem = reader.remaining();
                if !rem.is_empty() {
                    let ff_pos = rem.iter().position(|&b| b == 0xFF);
                    let run = ff_pos.unwrap_or(rem.len());
                    if run > 0 {
                        crst = 0;
                        if huffw.len().saturating_add(run) > MAX_HUFF_BYTES {
                            return Err(CodecError::fatal(
                                stage,
                                "coded image data exceeds maximum supported size",
                            ));
                        }
                        huffw
                            .try_reserve(run)
                            .map_err(|_| CodecError::OutOfMemory)?;
                        huffw.extend_from_slice(&rem[..run]);
                        reader.skip(run);
                    }
                    if ff_pos.is_none() {
                        break;
                    }
                }

                let Some(b) = reader.read_byte() else {
                    break;
                };
                if b == 0xFF {
                    let Some(next_b) = reader.read_byte() else {
                        break;
                    };
                    if next_b == 0x00 {
                        crst = 0;
                        if huffw.len() >= MAX_HUFF_BYTES {
                            return Err(CodecError::fatal(
                                stage,
                                "coded image data exceeds maximum supported size",
                            ));
                        }
                        huffw
                            .try_reserve(1)
                            .map_err(|_| CodecError::OutOfMemory)?;
                        huffw.push(0xFF);
                    } else if u32::from(next_b) == 0xD0 + (cpos % 8) {
                        if bufs.rstp.len().saturating_add(scan_rst.len()) >= MAX_RST_ENTRIES {
                            return Err(CodecError::fatal(
                                stage,
                                "coded image data exceeds maximum supported size",
                            ));
                        }
                        let cur_written = huffw.len();
                        try_push_u32(
                            &mut scan_rst,
                            if cur_written > scan_start {
                                (cur_written - 1) as u32
                            } else {
                                LEADING_RST_SENTINEL
                            },
                        )?;
                        cpos = cpos.wrapping_add(1);
                        crst += 1;
                    } else {
                        let trailing_rst = crst;
                        if trailing_rst <= scan_rst.len() {
                            scan_rst.truncate(scan_rst.len() - trailing_rst);
                        } else {
                            scan_rst.clear();
                        }
                        for (k, &pos) in scan_rst.iter().enumerate() {
                            if pos == LEADING_RST_SENTINEL || (k > 0 && pos <= scan_rst[k - 1]) {
                                rst_order_err = true;
                            }
                        }
                        bufs.rstp
                            .try_reserve(scan_rst.len())
                            .map_err(|_| CodecError::OutOfMemory)?;
                        bufs.rstp.extend_from_slice(&scan_rst);
                        bufs.rstc = bufs.rstp.len();
                        try_push_u32(&mut bufs.scan_rst_end, bufs.rstc as u32)?;
                        try_push_u32(&mut bufs.scnp, huffw.len() as u32)?;

                        if crst > 0 {
                            bufs.has_rst_err = true;
                        }
                        if bufs.has_rst_err {
                            let req = bufs.scnc + 1;
                            if bufs.rst_err.len() < req {
                                bufs.rst_err
                                    .try_reserve(req - bufs.rst_err.len())
                                    .map_err(|_| CodecError::OutOfMemory)?;
                                bufs.rst_err.resize(req, 0);
                            }
                            let stored_crst = if crst > 255 {
                                warnings.record(
                                    stage,
                                    format!("Severe false use of RST markers ({crst})"),
                                );
                                255u8
                            } else {
                                crst as u8
                            };
                            bufs.rst_err[bufs.scnc] = stored_crst;
                        }
                        bufs.scnc += 1;
                        seg_first_two = [0xFF, next_b];
                        break;
                    }
                } else {
                    break;
                }
            }
        } else {
            let Some(pair) = reader.read_exact_slice(2) else {
                break;
            };
            seg_first_two = [pair[0], pair[1]];
            if seg_first_two[0] != 0xFF {
                let msg = format!("size mismatch in marker segment FF {:2X}", seg_type);
                let mut recovered = false;
                if seg_type == 0xFE {
                    let Some(next_pair) = reader.read_exact_slice(2) else {
                        break;
                    };
                    seg_first_two = [next_pair[0], next_pair[1]];
                    if seg_first_two[0] == 0xFF {
                        warnings.record(stage, msg.clone());
                        recovered = true;
                    }
                }
                if !recovered {
                    return Err(CodecError::fatal(stage, msg));
                }
            }
        }

        seg_type = seg_first_two[1];

        if seg_type == 0xD9 {
            bufs.hdrdata = hdrw;
            bufs.huffdata = huffw;
            break;
        }
        if matches!(seg_type, 0xFF | 0x00 | 0x01) {
            return Err(CodecError::fatal(
                stage,
                "unsupported fill byte or standalone marker in header",
            ));
        }

        let Some(len_bytes) = reader.read_exact_slice(2) else {
            break;
        };
        let len = 2usize + usize::from(b_short(len_bytes[0], len_bytes[1]));
        if len < 4 {
            break;
        }
        let Some(payload) = reader.read_exact_slice(len - 4) else {
            break;
        };

        hdrw.try_reserve(len)
            .map_err(|_| CodecError::OutOfMemory)?;
        hdrw.extend_from_slice(&seg_first_two);
        hdrw.extend_from_slice(len_bytes);
        hdrw.extend_from_slice(payload);
    }

    if bufs.hdrdata.is_empty() || bufs.huffdata.is_empty() {
        return Err(CodecError::fatal(
            stage,
            "unexpected end of data encountered",
        ));
    }

    if rst_order_err {
        warnings.record_if_none(stage, "false use of rst markers");
    }

    let rem = reader.remaining();
    if !rem.is_empty() {
        bufs.grbgdata
            .try_reserve_exact(rem.len())
            .map_err(|_| CodecError::OutOfMemory)?;
        bufs.grbgdata.extend_from_slice(rem);
    }

    jpg_setup_imginfo(
        &bufs.hdrdata,
        bufs.huffdata.len(),
        reader.total_len(),
        geom,
        scan,
        coeffs,
        settings,
        warnings,
        false,
        stage,
    )?;

    Ok(())
}

#[inline(never)]
fn emit_checked(out: &mut Vec<u8>, emitted: &mut usize, bytes: &[u8]) -> Result<(), CodecError> {
    if bytes.len() > MAX_MERGED_JPEG_BYTES.saturating_sub(*emitted) {
        return Err(CodecError::fatal(
            StageId::MergeJpeg,
            "merged jpeg exceeds maximum supported size",
        ));
    }
    *emitted += bytes.len();
    out.try_reserve(bytes.len())
        .map_err(|_| CodecError::OutOfMemory)?;
    out.extend_from_slice(bytes);
    Ok(())
}

pub fn merge_jpeg(bufs: &JpegBuffers, out: &mut Vec<u8>) -> Result<(), CodecError> {
    let stage = StageId::MergeJpeg;
    let min_out = 4usize
        .saturating_add(bufs.hdrdata.len())
        .saturating_add(bufs.grbgdata.len());
    if min_out > MAX_MERGED_JPEG_BYTES {
        return Err(CodecError::fatal(
            stage,
            "merged jpeg exceeds maximum supported size",
        ));
    }
    let mut emitted = 0usize;
    let est = bufs
        .hdrdata
        .len()
        .saturating_add(bufs.huffdata.len())
        .saturating_add(bufs.grbgdata.len())
        .saturating_add(64)
        .min(64 << 20);
    out.try_reserve(est).map_err(|_| CodecError::OutOfMemory)?;
    emit_checked(out, &mut emitted, &[0xFF, 0xD8])?;

    let mut hpos = 0usize;
    let mut rpos = 0usize;
    let mut scan = 1usize;

    loop {
        let tmp = hpos;
        let mut seg_type = 0x00u8;
        while seg_type != 0xDA && hpos < bufs.hdrdata.len() {
            let (t, len) = read_header_segment(&bufs.hdrdata, hpos)
                .map_err(|e| CodecError::fatal(stage, e.message().to_string()))?;
            seg_type = t;
            hpos += len;
        }

        emit_checked(out, &mut emitted, &bufs.hdrdata[tmp..hpos])?;

        if seg_type != 0xDA {
            break;
        }

        let mut cpos = 0u32;

        if bufs.scnp.is_empty()
            || scan > bufs.scnc
            || scan >= bufs.scnp.len()
            || bufs.scnp[scan] < bufs.scnp[scan - 1]
            || (bufs.scnp[scan] as usize) > bufs.huffdata.len()
        {
            return Err(CodecError::fatal(stage, "corrupted scan position data"));
        }

        let rst_cap = bufs.rstp.len().min(bufs.rstc);
        let rst_limit = bufs
            .scan_rst_end
            .get(scan - 1)
            .map_or(rst_cap, |&end| (end as usize).min(rst_cap));

        while rpos < rst_limit && bufs.rstp[rpos] == LEADING_RST_SENTINEL {
            emit_checked(out, &mut emitted, &[0xFF, (0xD0 + (cpos & 7)) as u8])?;
            rpos += 1;
            cpos += 1;
        }

        let scan_start = bufs.scnp[scan - 1] as usize;
        let scan_end = bufs.scnp[scan] as usize;
        let mut ipos = scan_start;
        while ipos < scan_end {
            let next_rst_pos = if rpos < rst_limit {
                (bufs.rstp[rpos] as usize).min(scan_end)
            } else {
                scan_end
            };

            // Fast chunk scan through entropy slice until 0xFF or next RST boundary
            while ipos < next_rst_pos {
                let slice = &bufs.huffdata[ipos..next_rst_pos];
                if let Some(ff_off) = slice.iter().position(|&b| b == 0xFF) {
                    if ff_off > 0 {
                        emit_checked(out, &mut emitted, &slice[..ff_off])?;
                    }
                    emit_checked(out, &mut emitted, &[0xFF, 0x00])?;
                    ipos += ff_off + 1;
                } else {
                    emit_checked(out, &mut emitted, slice)?;
                    ipos = next_rst_pos;
                }
            }

            if ipos == scan_end {
                // Note: if an RST falls on scan_end - 1, next_rst_pos == scan_end - 1 handled below.
                break;
            }

            // Emit byte at next_rst_pos and any RST markers attached to `ipos`.
            let b = bufs.huffdata[ipos];
            if b == 0xFF {
                emit_checked(out, &mut emitted, &[0xFF, 0x00])?;
            } else {
                emit_checked(out, &mut emitted, &[b])?;
            }
            while rpos < rst_limit && ipos == (bufs.rstp[rpos] as usize) {
                emit_checked(out, &mut emitted, &[0xFF, (0xD0 + (cpos & 7)) as u8])?;
                rpos += 1;
                cpos += 1;
            }
            ipos += 1;
        }

        if bufs.has_rst_err && (scan - 1) < bufs.rst_err.len() {
            for _ in 0..usize::from(bufs.rst_err[scan - 1]) {
                emit_checked(out, &mut emitted, &[0xFF, (0xD0 + (cpos & 7)) as u8])?;
                cpos += 1;
            }
        }

        scan += 1;
    }

    emit_checked(out, &mut emitted, &[0xFF, 0xD9])?;
    if !bufs.grbgdata.is_empty() {
        emit_checked(out, &mut emitted, &bufs.grbgdata)?;
    }

    Ok(())
}

#[inline]
fn checked_short(v: i32) -> Option<i16> {
    i16::try_from(v).ok()
}

#[allow(clippy::too_many_arguments)]
fn finish_truncated_decode(
    hdrdata: &[u8],
    mut hpos: usize,
    geom: &mut ImageGeometry,
    scan: &mut ScanParams,
    huff: &mut DecodeHuffTables,
    prog_al: &mut [[i8; 64]; 4],
    scnc: &mut usize,
    warnings: &mut WarningState,
) -> Result<(), CodecError> {
    let stage = StageId::DecodeJpeg;
    warnings.record(stage, "coded image data truncated / too short");
    *scnc += 1;
    while hpos < hdrdata.len() {
        let (seg_type, len) = read_header_segment(hdrdata, hpos)
            .map_err(|e| CodecError::fatal(stage, e.message().to_string()))?;
        if matches!(seg_type, 0xC4 | 0xDA | 0xDD) {
            jpg_parse_jfif(
                geom,
                scan,
                Some(HuffBuildTarget::Decode(huff)),
                warnings,
                &hdrdata[hpos..hpos + len],
                false,
                stage,
            )?;
            if seg_type == 0xDA {
                check_scan_huff_tables_for_scan(
                    geom,
                    scan,
                    &huff.htset,
                    *scnc,
                    stage,
                )?;
                validate_scan_progression(geom, scan, prog_al, stage)?;
                *scnc += 1;
            }
        }
        hpos += len;
    }
    Ok(())
}

pub fn decode_jpeg(
    bufs: &mut JpegBuffers,
    geom: &mut ImageGeometry,
    scan: &mut ScanParams,
    coeffs: &mut CoeffStorage,
    err_tol: ErrorTolerance,
    warnings: &mut WarningState,
) -> Result<(), CodecError> {
    let stage = StageId::DecodeJpeg;
    let mut huff = Box::new(DecodeHuffTables::default());
    let mut prog_al = [[-1i8; 64]; 4];
    let mut decoded_rstp = Vec::<u32>::new();
    let mut huffr = BitReader::new(&bufs.huffdata);

    bufs.scnc = 0;
    scan.rsti = 0;

    let max_peof: u64 = if matches!(err_tol, ErrorTolerance::Strict) {
        0
    } else {
        65_536
    };

    let mut hpos = 0usize;
    let mut tile = BlockTile::new();
    let mut delta_tile: Option<DeltaTile> = None;

    loop {
        let mut seg_type = 0x00u8;
        while seg_type != 0xDA && hpos < bufs.hdrdata.len() {
            let (t, len) = read_header_segment(&bufs.hdrdata, hpos)
                .map_err(|e| CodecError::fatal(stage, e.message().to_string()))?;
            seg_type = t;
            if matches!(seg_type, 0xC4 | 0xDA | 0xDD) {
                jpg_parse_jfif(
                    geom,
                    scan,
                    Some(HuffBuildTarget::Decode(&mut huff)),
                    warnings,
                    &bufs.hdrdata[hpos..hpos + len],
                    false,
                    stage,
                )?;
            }
            hpos += len;
        }

        if seg_type != 0xDA {
            break;
        }

        check_scan_huff_tables_for_scan(
            geom,
            scan,
            &huff.htset,
            bufs.scnc,
            stage,
        )?;
        validate_scan_progression(geom, scan, &mut prog_al, stage)?;

        let mut cmp = scan.cs_cmp[0];
        let mut csc = 0usize;
        let mut mcu = 0usize;
        let mut sub = 0usize;
        let mut dpos = 0usize;

        let scan_start_byte = bufs.scnp.get(bufs.scnc).copied().unwrap_or(0);
        let scan_rst_base = decoded_rstp.len();
        tile.reset();

        loop {
            let mut lastdc = [0i32; 4];
            let mut sta = 0i32;
            let mut eobrun = 0i32;
            let mut peobrun = 0i32;
            let mut rstw = scan.rsti;

            if scan.cs_cmpc > 1 {
                match geom.jpegtype {
                    JpegType::Sequential => {
                        let bcs = [
                            coeffs.band_stride(0, geom.cmpnfo[0].bc),
                            coeffs.band_stride(1, geom.cmpnfo[1].bc),
                            coeffs.band_stride(2, geom.cmpnfo[2].bc),
                            coeffs.band_stride(3, geom.cmpnfo[3].bc),
                        ];
                        let bchs = [
                            geom.cmpnfo[0].bch,
                            geom.cmpnfo[1].bch,
                            geom.cmpnfo[2].bch,
                            geom.cmpnfo[3].bch,
                        ];
                        let two_row = [
                            geom.cmpnfo[0].v_samp > 1,
                            geom.cmpnfo[1].v_samp > 1,
                            geom.cmpnfo[2].v_samp > 1,
                            geom.cmpnfo[3].v_samp > 1,
                        ];
                        let mut tile_base_idx = [0usize; 4];
                        let mut tile_owner = Vec::<usize>::new();
                        let mut wtiles = Vec::<WriteTile>::new();
                        for c in 0..4 {
                            if !scan.cs_cmp[..scan.cs_cmpc].contains(&c) {
                                continue;
                            }
                            tile_base_idx[c] = wtiles.len();
                            let n = if two_row[c] { 2 } else { 1 };
                            for _ in 0..n {
                                wtiles.push(WriteTile::new());
                                tile_owner.push(c);
                            }
                        }
                        let flush_all = |wtiles: &mut [WriteTile],
                                         tile_owner: &[usize],
                                         coeffs: &mut CoeffStorage| {
                            for (wt, &c) in wtiles.iter_mut().zip(tile_owner.iter()) {
                                if wt.is_dirty() {
                                    wt.flush_to(&mut coeffs.colldata[c], bcs[c], 0);
                                }
                            }
                        };
                        while sta == 0 {
                            let dci = geom.cmpnfo[cmp].huffdc;
                            let aci = geom.cmpnfo[cmp].huffac;
                            let bc = bcs[cmp];
                            let ti = if two_row[cmp] {
                                tile_base_idx[cmp] + ((dpos / bchs[cmp]) & 1)
                            } else {
                                tile_base_idx[cmp]
                            };
                            let tbase = dpos & !31;
                            let slot = dpos & 31;
                            let wt = &mut wtiles[ti];
                            if wt.is_dirty() && wt.base != tbase {
                                wt.flush_to(&mut coeffs.colldata[cmp], bc, 0);
                            }
                            wt.base = tbase;
                            let dst_blk = &mut wt.data[slot];
                            dst_blk.fill(0);
                            let eob = jpg_decode_block_seq(
                                &mut huffr,
                                &huff.trees[0][dci],
                                &huff.trees[1][aci],
                                dst_blk,
                            );
                            if eob < 0 {
                                sta = -1;
                                break;
                            }
                            if eob > 1 && dst_blk[(eob - 1) as usize] == 0 {
                                warnings.record(
                                    stage,
                                    "reconstruction of inefficient coding not supported",
                                );
                            }
                            let Some(dc) = checked_short(i32::from(dst_blk[0]) + lastdc[cmp])
                            else {
                                sta = -1;
                                break;
                            };
                            dst_blk[0] = dc;
                            lastdc[cmp] = i32::from(dc);
                            wt.written_mask |= 1u32 << slot;
                            wt.max_eob = wt.max_eob.max(eob as usize);
                            sta = jpg_next_mcupos(
                                geom, scan, &mut mcu, &mut cmp, &mut csc, &mut sub, &mut dpos,
                                &mut rstw,
                            );
                            if sta == 0 && huffr.peof() > max_peof {
                                flush_all(&mut wtiles, &tile_owner, coeffs);
                                return finish_truncated_decode(
                                    &bufs.hdrdata,
                                    hpos,
                                    geom,
                                    scan,
                                    &mut huff,
                                    &mut prog_al,
                                    &mut bufs.scnc,
                                    warnings,
                                );
                            }
                        }
                        flush_all(&mut wtiles, &tile_owner, coeffs);
                    }
                    JpegType::Progressive if scan.cs_sah == 0 => {
                        while sta == 0 {
                            let dci = geom.cmpnfo[cmp].huffdc;
                            let Some(raw_dc) = jpg_decode_dc_prg_fs(&mut huffr, &huff.trees[0][dci])
                            else {
                                sta = -1;
                                break;
                            };
                            let Some(dc_unscaled) = checked_short(i32::from(raw_dc) + lastdc[cmp])
                            else {
                                sta = -1;
                                break;
                            };
                            let Some(dc_scaled) =
                                checked_short(i32::from(dc_unscaled) * (1i32 << scan.cs_sal))
                            else {
                                sta = -1;
                                break;
                            };
                            coeffs.colldata[cmp][dpos] = dc_scaled;
                            lastdc[cmp] = i32::from(dc_unscaled);
                            sta = jpg_next_mcupos(
                                geom, scan, &mut mcu, &mut cmp, &mut csc, &mut sub, &mut dpos,
                                &mut rstw,
                            );
                            if sta == 0 && huffr.peof() > max_peof {
                                return finish_truncated_decode(
                                    &bufs.hdrdata,
                                    hpos,
                                    geom,
                                    scan,
                                    &mut huff,
                                    &mut prog_al,
                                    &mut bufs.scnc,
                                    warnings,
                                );
                            }
                        }
                    }
                    JpegType::Progressive => {
                        while sta == 0 {
                            let bit = i32::from(huffr.read_bit());
                            let cur = i32::from(coeffs.colldata[cmp][dpos]);
                            let Some(updated) = checked_short(cur + bit * (1i32 << scan.cs_sal))
                            else {
                                sta = -1;
                                break;
                            };
                            coeffs.colldata[cmp][dpos] = updated;
                            sta = jpg_next_mcupos(
                                geom, scan, &mut mcu, &mut cmp, &mut csc, &mut sub, &mut dpos,
                                &mut rstw,
                            );
                            if sta == 0 && huffr.peof() > max_peof {
                                return finish_truncated_decode(
                                    &bufs.hdrdata,
                                    hpos,
                                    geom,
                                    scan,
                                    &mut huff,
                                    &mut prog_al,
                                    &mut bufs.scnc,
                                    warnings,
                                );
                            }
                        }
                    }
                    JpegType::Unknown => unreachable!(),
                }
            } else {
                match geom.jpegtype {
                    JpegType::Sequential => {
                        let dci = geom.cmpnfo[cmp].huffdc;
                        let aci = geom.cmpnfo[cmp].huffac;
                        let bc = coeffs.band_stride(cmp, geom.cmpnfo[cmp].bc);
                        let mut wt = WriteTile::new();
                        while sta == 0 {
                            let tbase = dpos & !31;
                            let slot = dpos & 31;
                            if wt.is_dirty() && wt.base != tbase {
                                wt.flush_to(&mut coeffs.colldata[cmp], bc, 0);
                            }
                            wt.base = tbase;
                            let dst_blk = &mut wt.data[slot];
                            dst_blk.fill(0);
                            let eob = jpg_decode_block_seq(
                                &mut huffr,
                                &huff.trees[0][dci],
                                &huff.trees[1][aci],
                                dst_blk,
                            );
                            if eob < 0 {
                                sta = -1;
                                break;
                            }
                            if eob > 1 && dst_blk[(eob - 1) as usize] == 0 {
                                warnings.record(
                                    stage,
                                    "reconstruction of inefficient coding not supported",
                                );
                            }
                            let Some(dc) = checked_short(i32::from(dst_blk[0]) + lastdc[cmp])
                            else {
                                sta = -1;
                                break;
                            };
                            dst_blk[0] = dc;
                            lastdc[cmp] = i32::from(dc);
                            wt.written_mask |= 1u32 << slot;
                            wt.max_eob = wt.max_eob.max(eob as usize);
                            sta = jpg_next_mcuposn(geom, scan, cmp, &mut dpos, &mut rstw);
                            if sta == 0 && huffr.peof() > max_peof {
                                wt.flush_to(&mut coeffs.colldata[cmp], bc, 0);
                                return finish_truncated_decode(
                                    &bufs.hdrdata,
                                    hpos,
                                    geom,
                                    scan,
                                    &mut huff,
                                    &mut prog_al,
                                    &mut bufs.scnc,
                                    warnings,
                                );
                            }
                        }
                        wt.flush_to(&mut coeffs.colldata[cmp], bc, 0);
                    }
                    JpegType::Progressive if scan.cs_to == 0 && scan.cs_sah == 0 => {
                        let dci = geom.cmpnfo[cmp].huffdc;
                        while sta == 0 {
                            let Some(raw_dc) = jpg_decode_dc_prg_fs(&mut huffr, &huff.trees[0][dci])
                            else {
                                sta = -1;
                                break;
                            };
                            let Some(dc_unscaled) = checked_short(i32::from(raw_dc) + lastdc[cmp])
                            else {
                                sta = -1;
                                break;
                            };
                            let Some(dc_scaled) =
                                checked_short(i32::from(dc_unscaled) * (1i32 << scan.cs_sal))
                            else {
                                sta = -1;
                                break;
                            };
                            coeffs.colldata[cmp][dpos] = dc_scaled;
                            lastdc[cmp] = i32::from(dc_unscaled);
                            sta = jpg_next_mcuposn(geom, scan, cmp, &mut dpos, &mut rstw);
                            if sta == 0 && huffr.peof() > max_peof {
                                return finish_truncated_decode(
                                    &bufs.hdrdata,
                                    hpos,
                                    geom,
                                    scan,
                                    &mut huff,
                                    &mut prog_al,
                                    &mut bufs.scnc,
                                    warnings,
                                );
                            }
                        }
                    }
                    JpegType::Progressive if scan.cs_to == 0 => {
                        while sta == 0 {
                            let bit = i32::from(huffr.read_bit());
                            let cur = i32::from(coeffs.colldata[cmp][dpos]);
                            let Some(updated) = checked_short(cur + bit * (1i32 << scan.cs_sal))
                            else {
                                sta = -1;
                                break;
                            };
                            coeffs.colldata[cmp][dpos] = updated;
                            sta = jpg_next_mcuposn(geom, scan, cmp, &mut dpos, &mut rstw);
                            if sta == 0 && huffr.peof() > max_peof {
                                return finish_truncated_decode(
                                    &bufs.hdrdata,
                                    hpos,
                                    geom,
                                    scan,
                                    &mut huff,
                                    &mut prog_al,
                                    &mut bufs.scnc,
                                    warnings,
                                );
                            }
                        }
                    }
                    JpegType::Progressive if scan.cs_sah == 0 => {
                        let aci = geom.cmpnfo[cmp].huffac;
                        let max_eob = i32::from(huff.max_eobrun[1][aci]);
                        let bc = coeffs.band_stride(cmp, geom.cmpnfo[cmp].bc);
                        let mut wt = WriteTile::new();
                        while sta == 0 {
                            if eobrun == 0 {
                                let tbase = dpos & !31;
                                let slot = dpos & 31;
                                if wt.is_dirty()
                                    && wt.base != tbase
                                    && !wt.flush_scaled_to(
                                        &mut coeffs.colldata[cmp],
                                        bc,
                                        scan.cs_from,
                                        scan.cs_sal,
                                    )
                                {
                                    sta = -1;
                                    break;
                                }
                                wt.base = tbase;
                                let dst_blk = &mut wt.data[slot];
                                dst_blk[scan.cs_from..=scan.cs_to].fill(0);
                                let eob = jpg_decode_ac_prg_fs(
                                    &mut huffr,
                                    &huff.trees[1][aci],
                                    dst_blk,
                                    &mut eobrun,
                                    scan.cs_from,
                                    scan.cs_to,
                                );
                                if eob < 0 {
                                    sta = -1;
                                    break;
                                }
                                if (eob as usize) > scan.cs_from
                                    && dst_blk[(eob - 1) as usize] == 0
                                {
                                    warnings.record(
                                        stage,
                                        "reconstruction of inefficient coding not supported",
                                    );
                                }
                                if eobrun > 0 {
                                    if (eob as usize) == scan.cs_from
                                        && peobrun > 0
                                        && peobrun < max_eob
                                        && eob_greedy_chunk(huff.eob_mask[aci], peobrun + eobrun)
                                            != peobrun
                                    {
                                        warnings.record(
                                            stage,
                                            "reconstruction of inefficient coding not supported",
                                        );
                                    }
                                    peobrun = eobrun;
                                    eobrun -= 1;
                                } else {
                                    peobrun = 0;
                                }
                                if (eob as usize) > scan.cs_from {
                                    wt.written_mask |= 1u32 << slot;
                                    wt.max_eob = wt.max_eob.max(eob as usize);
                                }
                            } else {
                                eobrun -= 1;
                            }

                            sta = jpg_skip_eobrun(geom, scan, cmp, &mut dpos, &mut rstw, &mut eobrun);
                            if sta == 0 {
                                sta = jpg_next_mcuposn(geom, scan, cmp, &mut dpos, &mut rstw);
                            }
                            if sta == 0 && huffr.peof() > max_peof {
                                if !wt.flush_scaled_to(
                                    &mut coeffs.colldata[cmp],
                                    bc,
                                    scan.cs_from,
                                    scan.cs_sal,
                                ) {
                                    sta = -1;
                                    break;
                                }
                                return finish_truncated_decode(
                                    &bufs.hdrdata,
                                    hpos,
                                    geom,
                                    scan,
                                    &mut huff,
                                    &mut prog_al,
                                    &mut bufs.scnc,
                                    warnings,
                                );
                            }
                        }
                        if sta != -1
                            && !wt.flush_scaled_to(
                                &mut coeffs.colldata[cmp],
                                bc,
                                scan.cs_from,
                                scan.cs_sal,
                            )
                        {
                            sta = -1;
                        }
                    }
                    JpegType::Progressive => {
                        let aci = geom.cmpnfo[cmp].huffac;
                        let max_eob = i32::from(huff.max_eobrun[1][aci]);
                        let geom_bc = geom.cmpnfo[cmp].bc;
                        let bc = coeffs.band_stride(cmp, geom_bc);
                        let shift = 1i32 << scan.cs_sal;
                        let dt = delta_tile.get_or_insert_with(DeltaTile::new);
                        while sta == 0 {
                            let tbase = dpos & !31;
                            let slot = dpos & 31;
                            if dt.is_dirty() && dt.base != tbase {
                                if let Some(fail_dpos) =
                                    dt.flush_to(&mut coeffs.colldata[cmp], bc, shift)
                                {
                                    dpos = fail_dpos;
                                    sta = -1;
                                    break;
                                }
                            }
                            dt.base = tbase;
                            dt.len = 32.min(geom_bc - tbase);
                            let (tile_blk, nz_mask) = tile.get_block_and_mask(
                                &coeffs.colldata[cmp],
                                bc,
                                dpos,
                                scan.cs_from,
                                scan.cs_to,
                            );
                            let (eob, delta_mask) = if eobrun == 0 {
                                let mut trailing_zrl = false;
                                let (e, dm) = jpg_decode_ac_prg_sa(
                                    &mut huffr,
                                    &huff.trees[1][aci],
                                    tile_blk,
                                    nz_mask,
                                    &mut eobrun,
                                    scan.cs_from,
                                    scan.cs_to,
                                    &mut trailing_zrl,
                                );
                                if e < 0 {
                                    if let Some(fail_dpos) =
                                        dt.flush_to(&mut coeffs.colldata[cmp], bc, shift)
                                    {
                                        dpos = fail_dpos;
                                    }
                                    sta = -1;
                                    break;
                                }
                                if trailing_zrl {
                                    warnings.record(
                                        stage,
                                        "reconstruction of inefficient coding not supported",
                                    );
                                }
                                if eobrun > 0 {
                                    if (e as usize) == scan.cs_from
                                        && peobrun > 0
                                        && peobrun < max_eob
                                        && eob_greedy_chunk(huff.eob_mask[aci], peobrun + eobrun)
                                            != peobrun
                                    {
                                        warnings.record(
                                            stage,
                                            "reconstruction of inefficient coding not supported",
                                        );
                                    }
                                    peobrun = eobrun;
                                    eobrun -= 1;
                                } else {
                                    peobrun = 0;
                                }
                                (e, dm)
                            } else {
                                let dm = jpg_decode_eobrun_sa(&mut huffr, nz_mask);
                                eobrun -= 1;
                                (0, dm)
                            };

                            if delta_mask != 0 {
                                dt.record_block(slot, tile_blk, delta_mask);
                            }

                            sta = if eob < 0 {
                                -1
                            } else {
                                jpg_next_mcuposn(geom, scan, cmp, &mut dpos, &mut rstw)
                            };
                            if sta != 0 {
                                if let Some(fail_dpos) =
                                    dt.flush_to(&mut coeffs.colldata[cmp], bc, shift)
                                {
                                    dpos = fail_dpos;
                                    sta = -1;
                                } else if eobrun > 0 {
                                    sta = -1;
                                }
                                break;
                            }
                            if huffr.peof() > max_peof {
                                if let Some(fail_dpos) =
                                    dt.flush_to(&mut coeffs.colldata[cmp], bc, shift)
                                {
                                    dpos = fail_dpos;
                                    sta = -1;
                                    break;
                                }
                                return finish_truncated_decode(
                                    &bufs.hdrdata,
                                    hpos,
                                    geom,
                                    scan,
                                    &mut huff,
                                    &mut prog_al,
                                    &mut bufs.scnc,
                                    warnings,
                                );
                            }
                        }
                    }
                    JpegType::Unknown => unreachable!(),
                }
            }

            if huffr.getbitp() != 8 && !huffr.eof() {
                let p = huffr.unpad(0);
                if p == 2 || (bufs.padbit != -1 && i32::from(bufs.padbit) != p) {
                    warnings.record(stage, "inconsistent use of padbits");
                    bufs.padbit = 1;
                } else {
                    bufs.padbit = p as i8;
                }
            }

            if sta == -1 {
                let unit = if scan.cs_cmpc > 1 { mcu } else { dpos };
                return Err(CodecError::fatal(
                    stage,
                    format!("decode error in scan{} / mcu{unit}", bufs.scnc),
                ));
            } else if sta == 1 {
                if scan.rsti > 0 {
                    let pos = huffr.getpos();
                    if pos <= (scan_start_byte as usize) {
                        warnings.record(stage, "false use of rst markers");
                    } else {
                        let rbyte = (pos - 1) as u32;
                        if decoded_rstp.len() > scan_rst_base
                            && *decoded_rstp.last().unwrap() >= rbyte
                        {
                            warnings.record(stage, "false use of rst markers");
                        }
                        try_push_u32(&mut decoded_rstp, rbyte)?;
                    }
                }
            } else if sta == 2 {
                let next_scn = bufs.scnc + 1;
                if next_scn >= bufs.scnp.len() || huffr.getpos() != (bufs.scnp[next_scn] as usize)
                {
                    warnings.record(stage, "scan data boundary mismatch");
                    if let Some(&next_off) = bufs.scnp.get(next_scn) {
                        huffr.setpos(isize::try_from(next_off).unwrap_or(isize::MAX), 8);
                    }
                }
                bufs.scnc += 1;
                break;
            }
        }
    }

    if decoded_rstp != bufs.rstp {
        warnings.record(stage, "false use of rst markers");
    }
    if huffr.peof() > 0 {
        warnings.record(stage, "coded image data truncated / too short");
    }
    if !huffr.eof() {
        warnings.record(stage, "surplus data found after coded image data");
    }

    Ok(())
}

pub fn recode_jpeg(
    bufs: &mut JpegBuffers,
    geom: &mut ImageGeometry,
    scan: &mut ScanParams,
    coeffs: &CoeffStorage,
    warnings: &mut WarningState,
) -> Result<(), CodecError> {
    let stage = StageId::RecodeJpeg;
    let mut huff = Box::new(EncodeHuffTables::default());
    let mut prog_al = [[-1i8; 64]; 4];

    let effective_padbit: u8 = if bufs.padbit == 0 { 0 } else { 1 };
    let mut huffw = BitWriter::new(effective_padbit, MAX_HUFF_BYTES);
    let init_cap = geom.mcuc.max(1).saturating_mul(32).min(16 << 20);
    if !huffw.try_reserve(init_cap) {
        return Err(CodecError::OutOfMemory);
    }
    let mut storw = CrBitBuf::new();

    bufs.scnc = 0;
    bufs.rstc = 0;
    scan.rsti = 0;
    bufs.scnp.clear();
    bufs.rstp.clear();
    bufs.scan_rst_end.clear();

    let mut hpos = 0usize;
    let mut tile = BlockTile::new();
    let mut interleaved_tiles: Option<[Vec<BlockTile>; 4]> = None;

    loop {
        let mut seg_type = 0x00u8;
        while seg_type != 0xDA && hpos < bufs.hdrdata.len() {
            let (t, len) = read_header_segment(&bufs.hdrdata, hpos)
                .map_err(|e| CodecError::fatal(stage, e.message().to_string()))?;
            seg_type = t;
            if matches!(seg_type, 0xC4 | 0xDA | 0xDD) {
                jpg_parse_jfif(
                    geom,
                    scan,
                    Some(HuffBuildTarget::Encode(&mut huff)),
                    warnings,
                    &bufs.hdrdata[hpos..hpos + len],
                    true,
                    stage,
                )?;
            }
            hpos += len;
        }

        if seg_type != 0xDA {
            break;
        }

        check_scan_huff_tables_for_scan(
            geom,
            scan,
            &huff.htset,
            bufs.scnc,
            stage,
        )?;
        validate_scan_progression(geom, scan, &mut prog_al, stage)?;

        let req_scnp = bufs.scnc + 2;
        if bufs.scnp.len() < req_scnp {
            bufs.scnp
                .try_reserve(req_scnp - bufs.scnp.len())
                .map_err(|_| CodecError::OutOfMemory)?;
            bufs.scnp.resize(req_scnp, 0);
        }

        let scan_units = if scan.cs_cmpc > 1 {
            geom.mcuc
        } else {
            geom.cmpnfo[scan.cs_cmp[0]].bc
        };
        if let Some(rst_cnt) = scan_units.checked_div(scan.rsti) {
            let _ = bufs.rstp.try_reserve(rst_cnt + 1);
        }

        let mut cmp = scan.cs_cmp[0];
        let mut csc = 0usize;
        let mut mcu = 0usize;
        let mut sub = 0usize;
        let mut dpos = 0usize;

        bufs.scnp[bufs.scnc] = huffw.num_bytes_written() as u32;
        tile.reset();
        if let Some(ref mut itiles) = interleaved_tiles {
            for comp_tiles in itiles.iter_mut() {
                for t in comp_tiles.iter_mut() {
                    t.reset();
                }
            }
        }

        loop {
            let mut lastdc = [0i32; 4];
            let mut sta = 0i32;
            let mut eobrun = 0i32;
            let mut rstw = scan.rsti;

            if scan.cs_cmpc > 1 {
                match geom.jpegtype {
                    JpegType::Sequential => {
                        let itiles = interleaved_tiles
                            .get_or_insert_with(|| [Vec::new(), Vec::new(), Vec::new(), Vec::new()]);
                        for &c in &scan.cs_cmp[..scan.cs_cmpc] {
                            let need = geom.cmpnfo[c].v_samp.max(1);
                            while itiles[c].len() < need {
                                itiles[c].push(BlockTile::new());
                            }
                        }
                        while sta == 0 {
                            let ci = &geom.cmpnfo[cmp];
                            let tiles = &mut itiles[cmp];
                            let row_sub = if ci.v_samp > 1 {
                                (sub / ci.h_samp.max(1)).min(tiles.len() - 1)
                            } else {
                                0
                            };
                            let tile_blk = tiles[row_sub].get_block(
                                &coeffs.colldata[cmp],
                                coeffs.band_stride(cmp, ci.bc),
                                dpos,
                                0,
                                63,
                                0,
                            );
                            let cur_dc = i32::from(tile_blk[0]);
                            let dc_diff = cur_dc - lastdc[cmp];
                            lastdc[cmp] = cur_dc;
                            let dci = ci.huffdc;
                            let aci = ci.huffac;
                            let eob = jpg_encode_block_seq(
                                &mut huffw,
                                &huff.codes[0][dci],
                                &huff.codes[1][aci],
                                dc_diff,
                                tile_blk,
                            );
                            if eob < 0 {
                                sta = -1;
                            } else {
                                sta = jpg_next_mcupos(
                                    geom, scan, &mut mcu, &mut cmp, &mut csc, &mut sub, &mut dpos,
                                    &mut rstw,
                                );
                            }
                        }
                    }
                    JpegType::Progressive if scan.cs_sah == 0 => {
                        while sta == 0 {
                            let tmp = i32::from(coeffs.colldata[cmp][dpos]) >> scan.cs_sal;
                            let dc_diff = tmp - lastdc[cmp];
                            lastdc[cmp] = tmp;
                            let dci = geom.cmpnfo[cmp].huffdc;
                            if !jpg_encode_dc_prg_fs(&mut huffw, &huff.codes[0][dci], dc_diff) {
                                sta = -1;
                            } else {
                                sta = jpg_next_mcupos(
                                    geom, scan, &mut mcu, &mut cmp, &mut csc, &mut sub, &mut dpos,
                                    &mut rstw,
                                );
                            }
                        }
                    }
                    JpegType::Progressive => {
                        while sta == 0 {
                            let bit =
                                bit_n_i16(coeffs.colldata[cmp][dpos], u32::from(scan.cs_sal));
                            if !huffw.write_bit(bit) {
                                sta = -1;
                            } else {
                                sta = jpg_next_mcupos(
                                    geom, scan, &mut mcu, &mut cmp, &mut csc, &mut sub, &mut dpos,
                                    &mut rstw,
                                );
                            }
                        }
                    }
                    JpegType::Unknown => unreachable!(),
                }
            } else {
                match geom.jpegtype {
                    JpegType::Sequential => {
                        let dci = geom.cmpnfo[cmp].huffdc;
                        let aci = geom.cmpnfo[cmp].huffac;
                        let bc = coeffs.band_stride(cmp, geom.cmpnfo[cmp].bc);
                        while sta == 0 {
                            let tile_blk =
                                tile.get_block(&coeffs.colldata[cmp], bc, dpos, 0, 63, 0);
                            let cur_dc = i32::from(tile_blk[0]);
                            let dc_diff = cur_dc - lastdc[cmp];
                            lastdc[cmp] = cur_dc;
                            let eob = jpg_encode_block_seq(
                                &mut huffw,
                                &huff.codes[0][dci],
                                &huff.codes[1][aci],
                                dc_diff,
                                tile_blk,
                            );
                            if eob < 0 {
                                sta = -1;
                            } else {
                                sta = jpg_next_mcuposn(geom, scan, cmp, &mut dpos, &mut rstw);
                            }
                        }
                    }
                    JpegType::Progressive if scan.cs_to == 0 && scan.cs_sah == 0 => {
                        let dci = geom.cmpnfo[cmp].huffdc;
                        while sta == 0 {
                            let tmp = i32::from(coeffs.colldata[cmp][dpos]) >> scan.cs_sal;
                            let dc_diff = tmp - lastdc[cmp];
                            lastdc[cmp] = tmp;
                            if !jpg_encode_dc_prg_fs(&mut huffw, &huff.codes[0][dci], dc_diff) {
                                sta = -1;
                            } else {
                                sta = jpg_next_mcuposn(geom, scan, cmp, &mut dpos, &mut rstw);
                            }
                        }
                    }
                    JpegType::Progressive if scan.cs_to == 0 => {
                        while sta == 0 {
                            let bit =
                                bit_n_i16(coeffs.colldata[cmp][dpos], u32::from(scan.cs_sal));
                            if !huffw.write_bit(bit) {
                                sta = -1;
                            } else {
                                sta = jpg_next_mcuposn(geom, scan, cmp, &mut dpos, &mut rstw);
                            }
                        }
                    }
                    JpegType::Progressive if scan.cs_sah == 0 => {
                        let aci = geom.cmpnfo[cmp].huffac;
                        let bc = coeffs.band_stride(cmp, geom.cmpnfo[cmp].bc);
                        while sta == 0 {
                            let tile_blk = tile.get_block(
                                &coeffs.colldata[cmp],
                                bc,
                                dpos,
                                scan.cs_from,
                                scan.cs_to,
                                scan.cs_sal,
                            );
                            let eob = jpg_encode_ac_prg_fs(
                                &mut huffw,
                                &huff.codes[1][aci],
                                tile_blk,
                                &mut eobrun,
                                scan.cs_from,
                                scan.cs_to,
                            );
                            if eob < 0 {
                                sta = -1;
                            } else {
                                sta = jpg_next_mcuposn(geom, scan, cmp, &mut dpos, &mut rstw);
                            }
                        }
                        if sta != -1
                            && !jpg_encode_eobrun(&mut huffw, &huff.codes[1][aci], &mut eobrun, true)
                        {
                            sta = -1;
                        }
                    }
                    JpegType::Progressive => {
                        let aci = geom.cmpnfo[cmp].huffac;
                        let bc = coeffs.band_stride(cmp, geom.cmpnfo[cmp].bc);
                        while sta == 0 {
                            let tile_blk = tile.get_block(
                                &coeffs.colldata[cmp],
                                bc,
                                dpos,
                                scan.cs_from,
                                scan.cs_to,
                                scan.cs_sal,
                            );
                            let eob = jpg_encode_ac_prg_sa(
                                &mut huffw,
                                &mut storw,
                                &huff.codes[1][aci],
                                tile_blk,
                                &mut eobrun,
                                scan.cs_from,
                                scan.cs_to,
                            );
                            if eob < 0 {
                                sta = -1;
                            } else {
                                sta = jpg_next_mcuposn(geom, scan, cmp, &mut dpos, &mut rstw);
                            }
                        }
                        if sta != -1
                            && (!jpg_encode_eobrun(
                                &mut huffw,
                                &huff.codes[1][aci],
                                &mut eobrun,
                                storw.is_empty(),
                            ) || (!storw.is_empty() && !storw.flush_to(&mut huffw)))
                        {
                            sta = -1;
                        }
                    }
                    JpegType::Unknown => unreachable!(),
                }
            }

            if !huffw.pad() || huffw.overflowed() || huffw.num_bytes_written() > MAX_HUFF_BYTES {
                if huffw.oom() {
                    return Err(CodecError::OutOfMemory);
                }
                return Err(CodecError::fatal(
                    stage,
                    "coded image data exceeds maximum supported size",
                ));
            }

            if sta == -1 {
                if storw.oom {
                    return Err(CodecError::OutOfMemory);
                }
                let unit = if scan.cs_cmpc > 1 { mcu } else { dpos };
                return Err(CodecError::fatal(
                    stage,
                    format!("encode error in scan{} / mcu{unit}", bufs.scnc),
                ));
            } else if sta == 2 {
                bufs.scnc += 1;
                break;
            } else if sta == 1 && scan.rsti > 0 {
                if huffw.num_bytes_written() == 0 {
                    return Err(CodecError::fatal(stage, "invalid restart marker position"));
                }
                if bufs.rstc >= MAX_RST_ENTRIES {
                    return Err(CodecError::fatal(
                        stage,
                        "coded image data exceeds maximum supported size",
                    ));
                }
                try_push_u32(&mut bufs.rstp, (huffw.num_bytes_written() - 1) as u32)?;
                bufs.rstc += 1;
            }
        }
    }

    let huffdata = huffw.into_bytes().ok_or_else(|| {
        CodecError::fatal(stage, "coded image data exceeds maximum supported size")
    })?;
    let hufs = huffdata.len() as u32;
    bufs.huffdata = huffdata;
    if !bufs.scnp.is_empty() {
        bufs.scnp[bufs.scnc] = hufs;
    }
    // Note: C++ line 1496 (`ctx.rstp[ctx.rstc] = hufs`) was an OOB write past `rstp.size()`,
    // masked by `reserve(+1)` and ignored by `merge_jpeg`; intentionally omitted here.

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::fdiv2;

    #[test]
    fn branchless_fdiv2_matches_exhaustive() {
        for p in 1..=15u32 {
            let mask = (1i32 << p) - 1;
            for v in i16::MIN..=i16::MAX {
                let v32 = i32::from(v);
                let fast = ((v32 + ((v32 >> 31) & mask)) >> p) as i16;
                let exact = fdiv2(v32, p) as i16;
                assert_eq!(fast, exact, "v={v} p={p}");
            }
        }
    }

    #[test]
    fn crbitbuf_matches_bitwriter_roundtrip() {
        for &len in &[0usize, 1, 31, 32, 33, 100] {
            let mut bw_ref = BitWriter::new(1, 1024);
            let mut bw_cr = BitWriter::new(1, 1024);
            let mut cr = CrBitBuf::new();
            assert!(cr.is_empty());

            // Run two flush cycles to exercise clear() reuse.
            for cycle in 0..2 {
                for i in 0..len {
                    let bit = ((i * 11 + cycle * 7 + (i >> 2)) & 1) as u32;
                    assert!(bw_ref.write_bit(bit as u8));
                    assert!(cr.push_bit(bit));
                }
                assert_eq!(cr.is_empty(), len == 0);
                assert!(cr.flush_to(&mut bw_cr));
                assert!(cr.is_empty());
            }

            assert_eq!(bw_cr.into_bytes(), bw_ref.into_bytes(), "len={len}");
        }
    }

    #[test]
    fn delta_tile_flush_ordering_and_partial_tail() {
        for &len in &[32usize, 13] {
            let stride = 64usize;
            let base = if len == 32 { 32 } else { 0 };
            let mut flat = vec![0i16; 64 * stride];
            let shift = 1i32 << 10; // 1024

            // Happy path: record +1 and -1 deltas and verify flush updates and clears state.
            let mut dt = DeltaTile::new();
            dt.base = base;
            dt.len = len;
            let mut blk = [0i16; 64];
            blk[2] = 5;
            blk[17] = -3;
            flat[2 * stride + base + 1] = 200;
            flat[17 * stride + base + (len - 1)] = -300;
            dt.record_block(1, &blk, 1u64 << 2);
            dt.record_block(len - 1, &blk, 1u64 << 17);
            assert_eq!(dt.flush_to(&mut flat, stride, shift), None);
            assert!(!dt.is_dirty());
            assert_eq!(flat[2 * stride + base + 1], 200 + 1024);
            assert_eq!(flat[17 * stride + base + (len - 1)], -300 - 1024);

            // Overflow ordering: band 2 overflows at slot 10, band 20 overflows earlier at slot 3.
            // Band 5 has a valid delta and must NOT be committed when the tile overflows.
            let mut flat_ovf = vec![0i16; 64 * stride];
            flat_ovf[5 * stride + base + 2] = 100;
            flat_ovf[2 * stride + base + 10] = i16::MAX;
            flat_ovf[20 * stride + base + 3] = i16::MIN;
            let mut b5 = [0i16; 64];
            b5[5] = 1;
            let mut b2 = [0i16; 64];
            b2[2] = 1;
            let mut b20 = [0i16; 64];
            b20[20] = -1;
            dt.record_block(2, &b5, 1u64 << 5);
            dt.record_block(10, &b2, 1u64 << 2);
            dt.record_block(3, &b20, 1u64 << 20);
            assert_eq!(dt.flush_to(&mut flat_ovf, stride, shift), Some(base + 3));
            assert!(!dt.is_dirty());
            assert_eq!(flat_ovf[5 * stride + base + 2], 100);
            assert_eq!(flat_ovf[2 * stride + base + 10], i16::MAX);
            assert_eq!(flat_ovf[20 * stride + base + 3], i16::MIN);
        }
    }

    #[test]
    fn jpg_decode_ac_prg_sa_nz_mask_matches_reference() {
        fn ref_sa(
            huffr: &mut BitReader<'_>,
            actree: &HuffTree,
            block: &mut [i16; 64],
            eobrun: &mut i32,
            from: usize,
            to: usize,
            trailing_zrl: &mut bool,
        ) -> (i32, u64) {
            let mut bpos = from;
            let mut eob = to as i32;
            *trailing_zrl = false;
            if *eobrun == 0 {
                while bpos <= to {
                    let hc = jpg_next_huffcode(huffr, actree);
                    if hc < 0 {
                        return (-1, 0);
                    }
                    let l = lbits_u8(hc as u8, 4) as i32;
                    let r = rbits_u8(hc as u8, 4);
                    if l == 15 || r > 0 {
                        let mut z = l;
                        let v = if r == 0 {
                            *trailing_zrl = true;
                            0i16
                        } else if r == 1 {
                            *trailing_zrl = false;
                            if huffr.read_bit() == 0 { -1 } else { 1 }
                        } else {
                            return (-1, 0);
                        };
                        loop {
                            if block[bpos] == 0 {
                                if z > 0 {
                                    z -= 1;
                                } else {
                                    block[bpos] = v;
                                    bpos += 1;
                                    break;
                                }
                            } else {
                                let n = i16::from(huffr.read_bit());
                                block[bpos] = if block[bpos] > 0 { n } else { -n };
                            }
                            if bpos >= to {
                                return (-1, 0);
                            }
                            bpos += 1;
                        }
                    } else {
                        eob = bpos as i32;
                        let s = l as u32;
                        let n = huffr.read(s as i32);
                        *eobrun = e_devli_fast(s, n);
                        break;
                    }
                }
            }
            if *eobrun > 0 {
                for slot in &mut block[bpos..=to] {
                    if *slot != 0 {
                        let n = i16::from(huffr.read_bit());
                        *slot = if *slot > 0 { n } else { -n };
                    }
                }
            }
            let mut dm = 0u64;
            for (idx, &cur) in block.iter().enumerate() {
                if (from..=to).contains(&idx) && cur != 0 {
                    dm |= 1u64 << idx;
                }
            }
            (eob, dm)
        }

        // Build a tiny Huffman tree: 0 -> 0x00 (EOB), 10 -> 0x01 (run=0,±1),
        // 110 -> 0xF0 (ZRL), 111 -> 0x21 (run=2,±1).
        let mut huff = DecodeHuffTables::default();
        let mut seg = [0u8; 16 + 4];
        seg[0] = 1; // 1-bit: 0x00
        seg[1] = 1; // 2-bit: 0x01
        seg[2] = 2; // 3-bit: 0xF0, 0x21
        seg[16] = 0x00;
        seg[17] = 0x01;
        seg[18] = 0xF0;
        seg[19] = 0x21;
        jpg_build_huffcodes_with_mask(
            &seg[..16],
            &seg[16..],
            None,
            Some(&mut huff.trees[1][0]),
            None,
        );

        // Cases: (from, to, init_eobrun, bytes, nonzero slots)
        type SaCase<'a> = (usize, usize, i32, &'a [u8], &'a [(usize, i16)]);
        let cases: &[SaCase<'_>] = &[
            (63, 63, 0, &[0b1010_0000], &[]),
            (63, 63, 0, &[0b1000_0000], &[(63, -2)]),
            (63, 63, 0, &[0b0100_0000], &[(63, 3)]),
            (1, 30, 0, &[0b1101_0111, 0b1101_0000, 0xAA], &[(3, 2), (7, -4), (20, 1)]),
            (1, 10, 0, &[0b1101_1100, 0x55], &[(2, 5), (9, -5)]), // ZRL overflow past `to`
            (1, 20, 0, &[0b1111_1010, 0b0101_1100], &[(1, 3), (4, -3), (12, 2)]),
            (1, 20, 3, &[0b1010_1100], &[(2, 4), (5, -1), (15, 7)]), // eobrun > 0 tail
        ];

        for (ci, &(from, to, init_eob, bytes, slots)) in cases.iter().enumerate() {
            let mut blk_fast = [0i16; 64];
            let mut blk_ref = [0i16; 64];
            let mut nz_mask = 0u64;
            for &(idx, val) in slots {
                blk_fast[idx] = val;
                blk_ref[idx] = val;
                nz_mask |= 1u64 << idx;
            }
            let mut hr_fast = BitReader::new(bytes);
            let mut hr_ref = BitReader::new(bytes);
            let mut eob_fast = init_eob;
            let mut eob_ref = init_eob;
            let mut tz_fast = false;
            let mut tz_ref = false;

            let (ef, dmf) = jpg_decode_ac_prg_sa(
                &mut hr_fast,
                &huff.trees[1][0],
                &mut blk_fast,
                nz_mask,
                &mut eob_fast,
                from,
                to,
                &mut tz_fast,
            );
            let (er, dmr) = ref_sa(
                &mut hr_ref,
                &huff.trees[1][0],
                &mut blk_ref,
                &mut eob_ref,
                from,
                to,
                &mut tz_ref,
            );
            assert_eq!(ef, er, "case {ci} eob");
            if ef >= 0 {
                assert_eq!(dmf, dmr, "case {ci} delta_mask");
                assert_eq!(tz_fast, tz_ref, "case {ci} trailing_zrl");
                assert_eq!(eob_fast, eob_ref, "case {ci} eobrun");
                assert_eq!(hr_fast.getpos(), hr_ref.getpos(), "case {ci} pos");
                assert_eq!(hr_fast.getbitp(), hr_ref.getbitp(), "case {ci} bitp");
            }
            // Also verify jpg_decode_eobrun_sa matches ref_sa when init_eob > 0.
            if init_eob > 0 {
                let mut hr_eob = BitReader::new(bytes);
                let dm_eob = jpg_decode_eobrun_sa(&mut hr_eob, nz_mask);
                assert_eq!(dm_eob, dmr, "case {ci} eobrun_sa mask");
                assert_eq!(hr_eob.getpos(), hr_ref.getpos(), "case {ci} eobrun_sa pos");
                assert_eq!(hr_eob.getbitp(), hr_ref.getbitp(), "case {ci} eobrun_sa bitp");
            }
        }
    }
}
