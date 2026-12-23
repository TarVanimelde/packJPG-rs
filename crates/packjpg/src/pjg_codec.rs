use crate::aricoder::{
    decode_equiprobable_bit, encode_equiprobable_bit, recip_table, ArithmeticDecoder,
    ArithmeticEncoder, FlatModelB0, FlatModelB1, FlatModelB2, FlatModelB3, FlatModelS2, ModelB,
    ModelS, RecipTable,
};
use crate::bitops::ByteReader;
use crate::context::{
    compute_band_stride, read_header_segment, try_zeroed_vec, CodecSettings, CoeffStorage,
    IdctTables, ImageGeometry, JpegBuffers, ScanParams, APP_NAME, APP_VERSION, PJG_MAGIC,
};
use crate::error::{CodecError, StageId, WarningState};
use crate::jpeg_codec::{
    jpg_parse_dht_counts, jpg_rebuild_header_with_stage, jpg_setup_imginfo_with_alloc,
};
use crate::math::{
    abs_val_i16, bit_length_u32, bit_n_i32, bitlen_1024_u32, bitlen_1024p, clamped_i32,
    dct_rescale, lbits_u8,
};
use crate::tables::{
    ABS_CTX_WEIGHTS, ABS_CTX_WEIGHT_SUM, DCT_RSC_FACTOR, ICOS_BASE_COL0, ICOS_IDCT_1X8_ROW0,
    SEGM_TABLES, STD_HUFF_TABLES, UNZIGZAG, ZIGZAG,
};

const K_MAX_GENERIC_STREAM_BYTES: usize = 64 << 20;
const K_MAX_GENERIC_EXPANSION_PER_BYTE: usize = 2048;
const K_MAX_RST_ERR_BYTES: usize = 65_536;

#[inline(always)]
fn get_context_nnb(pos: usize, w: usize) -> (Option<usize>, Option<usize>) {
    if pos == 0 || w == 0 {
        (None, None)
    } else if pos.is_multiple_of(w) {
        let b = pos - w;
        let a = if pos >= (w << 1) { pos - (w << 1) } else { b };
        (Some(a), Some(b))
    } else if pos < w {
        let a = pos - 1;
        let b = if pos >= 2 { pos - 2 } else { a };
        (Some(a), Some(b))
    } else {
        (Some(pos - 1), Some(pos - w))
    }
}

#[inline(always)]
fn find_next_nonzero(bytes: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    let mut rest = bytes;
    while let Some(&chunk) = rest.first_chunk::<8>() {
        #[cfg(target_endian = "little")]
        {
            let word = u64::from_le_bytes(chunk);
            if word != 0 {
                return Some(i + (word.trailing_zeros() as usize >> 3));
            }
        }
        #[cfg(target_endian = "big")]
        {
            let word = u64::from_be_bytes(chunk);
            if word != 0 {
                return Some(i + (word.leading_zeros() as usize >> 3));
            }
        }
        i += 8;
        rest = &rest[8..];
    }
    for (off, &b) in rest.iter().enumerate() {
        if b != 0 {
            return Some(i + off);
        }
    }
    None
}

#[inline(always)]
fn pjg_aavrg_interior(prev2: &[u16], prev1: &[u16], curr_row: &[u16], p_x: usize) -> u32 {
    const W0: u32 = ABS_CTX_WEIGHTS[0];
    const W1: u32 = ABS_CTX_WEIGHTS[1];
    const W2: u32 = ABS_CTX_WEIGHTS[2];
    const W3: u32 = ABS_CTX_WEIGHTS[3];
    const W4: u32 = ABS_CTX_WEIGHTS[4];
    const W5: u32 = ABS_CTX_WEIGHTS[5];

    let p1 = &prev1[p_x - 1..p_x + 2];
    let cr = &curr_row[p_x - 2..p_x];
    let ctx_avr = u32::from(prev2[p_x]) * W0
        + u32::from(p1[0]) * W1
        + u32::from(p1[1]) * W2
        + u32::from(p1[2]) * W3
        + u32::from(cr[0]) * W4
        + u32::from(cr[1]) * W5;
    (ctx_avr + (ABS_CTX_WEIGHT_SUM / 2)) / ABS_CTX_WEIGHT_SUM
}

#[cold]
#[inline(never)]
fn pjg_aavrg_row(
    prev2: &[u16],
    prev1: &[u16],
    curr: &[u16],
    p_y: usize,
    p_x: usize,
    r_x: usize,
) -> i32 {
    const W0: u32 = ABS_CTX_WEIGHTS[0];
    const W1: u32 = ABS_CTX_WEIGHTS[1];
    const W2: u32 = ABS_CTX_WEIGHTS[2];
    const W3: u32 = ABS_CTX_WEIGHTS[3];
    const W4: u32 = ABS_CTX_WEIGHTS[4];
    const W5: u32 = ABS_CTX_WEIGHTS[5];

    if p_y >= 2 && p_x >= 2 && r_x >= 1 {
        return pjg_aavrg_interior(prev2, prev1, curr, p_x) as i32;
    }

    let mut ctx_avr = 0u32;
    let mut w_ctx = 0u32;

    if p_y >= 2 {
        ctx_avr += u32::from(prev2[p_x]) * W0;
        w_ctx += W0;
        ctx_avr += u32::from(prev1[p_x]) * W2;
        w_ctx += W2;
        if p_x >= 2 {
            ctx_avr += u32::from(prev1[p_x - 1]) * W1;
            w_ctx += W1;
            ctx_avr += u32::from(curr[p_x - 2]) * W4;
            w_ctx += W4;
            ctx_avr += u32::from(curr[p_x - 1]) * W5;
            w_ctx += W5;
        } else if p_x == 1 {
            ctx_avr += u32::from(prev1[0]) * W1;
            w_ctx += W1;
            ctx_avr += u32::from(curr[0]) * W5;
            w_ctx += W5;
        }
        if r_x >= 1 {
            ctx_avr += u32::from(prev1[p_x + 1]) * W3;
            w_ctx += W3;
        }
    } else if p_y == 1 {
        ctx_avr += u32::from(prev1[p_x]) * W2;
        w_ctx += W2;
        if p_x >= 2 {
            ctx_avr += u32::from(prev1[p_x - 1]) * W1;
            w_ctx += W1;
            ctx_avr += u32::from(curr[p_x - 2]) * W4;
            w_ctx += W4;
            ctx_avr += u32::from(curr[p_x - 1]) * W5;
            w_ctx += W5;
        } else if p_x == 1 {
            ctx_avr += u32::from(prev1[0]) * W1;
            w_ctx += W1;
            ctx_avr += u32::from(curr[0]) * W5;
            w_ctx += W5;
        }
        if r_x >= 1 {
            ctx_avr += u32::from(prev1[p_x + 1]) * W3;
            w_ctx += W3;
        }
    } else if p_x >= 2 {
        ctx_avr += u32::from(curr[p_x - 2]) * W4;
        w_ctx += W4;
        ctx_avr += u32::from(curr[p_x - 1]) * W5;
        w_ctx += W5;
    } else if p_x == 1 {
        ctx_avr += u32::from(curr[0]) * W5;
        w_ctx += W5;
    }

    (ctx_avr + (w_ctx / 2)).checked_div(w_ctx).unwrap_or(0) as i32
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn pjg_lakh_context_rows(
    nbr_b0: i16,
    cur_hi: &[&[i16]; 7],
    nbr_hi: &[&[i16]; 7],
    p_x: usize,
    n_x: usize,
    pred_cf: &[i64; 8],
    q0: u16,
    q0_recip: Option<u64>,
    max_valn: i32,
    max_valp: i32,
) -> i32 {
    let mut pred: i64 = 0;

    pred -= (i64::from(cur_hi[0][p_x]) + i64::from(nbr_hi[0][n_x])) * pred_cf[1];
    pred -= (i64::from(cur_hi[1][p_x]) - i64::from(nbr_hi[1][n_x])) * pred_cf[2];
    pred -= (i64::from(cur_hi[2][p_x]) + i64::from(nbr_hi[2][n_x])) * pred_cf[3];
    pred -= (i64::from(cur_hi[3][p_x]) - i64::from(nbr_hi[3][n_x])) * pred_cf[4];
    pred -= (i64::from(cur_hi[4][p_x]) + i64::from(nbr_hi[4][n_x])) * pred_cf[5];
    pred -= (i64::from(cur_hi[5][p_x]) - i64::from(nbr_hi[5][n_x])) * pred_cf[6];
    pred -= (i64::from(cur_hi[6][p_x]) + i64::from(nbr_hi[6][n_x])) * pred_cf[7];

    if q0 != 0 && pred != 0 {
        let a = pred.unsigned_abs();
        let num = ((a >> 12) + u64::from(q0)) >> 1;
        let q = u64::from(q0);
        let mag = if num <= (1u64 << 31) {
            if let Some(entry) = q0_recip {
                u64::from(RecipTable::div_u32_packed(num as u32, entry))
            } else {
                num / q
            }
        } else {
            num / q
        };
        pred = if pred > 0 { mag as i64 } else { -(mag as i64) };
    } else {
        pred = 0;
    }
    pred += i64::from(nbr_b0);

    pred.clamp(i64::from(max_valn), i64::from(max_valp)) as i32
}

enum TopBitModel {
    Flat(FlatModelB3),
    Tree(ModelB),
}

impl TopBitModel {
    fn new(nois_trs: i32) -> Result<Self, CodecError> {
        if !(0..=10).contains(&nois_trs) {
            return Err(CodecError::fatal(
                StageId::PackPjg,
                "invalid compression settings",
            ));
        }
        if nois_trs <= 6 {
            Ok(Self::Flat(FlatModelB3::new(nois_trs.max(4) as u32, 255)?))
        } else {
            Ok(Self::Tree(ModelB::new(1 << nois_trs, 3, 255, 16)?))
        }
    }

    #[cold]
    #[inline(never)]
    fn encode_tree(
        m: &mut ModelB,
        enc: &mut ArithmeticEncoder,
        c1: i32,
        c2: i32,
        c3: i32,
        bt: u8,
    ) -> Result<(), CodecError> {
        m.select_context_3(c1, c2, c3)?;
        m.encode(enc, i32::from(bt))?;
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn decode_tree(
        m: &mut ModelB,
        dec: &mut ArithmeticDecoder<'_>,
        c1: i32,
        c2: i32,
        c3: i32,
    ) -> Result<u8, CodecError> {
        m.select_context_3(c1, c2, c3)?;
        Ok(m.decode(dec)?)
    }

    #[inline(always)]
    fn encode_ctx3(
        &mut self,
        enc: &mut ArithmeticEncoder,
        c1: i32,
        c2: i32,
        c3: i32,
        bt: u8,
    ) -> Result<(), CodecError> {
        match self {
            Self::Flat(m) => Ok(m.encode_ctx3(enc, c1, c2, c3, bt)?),
            Self::Tree(m) => Self::encode_tree(m, enc, c1, c2, c3, bt),
        }
    }

    #[inline(always)]
    fn decode_ctx3(
        &mut self,
        dec: &mut ArithmeticDecoder<'_>,
        c1: i32,
        c2: i32,
        c3: i32,
    ) -> Result<u8, CodecError> {
        match self {
            Self::Flat(m) => Ok(m.decode_ctx3(dec, c1, c2, c3)?),
            Self::Tree(m) => Self::decode_tree(m, dec, c1, c2, c3),
        }
    }

    fn flush_model(&mut self) {
        match self {
            Self::Flat(m) => m.flush_model(),
            Self::Tree(m) => m.flush_model(),
        }
    }
}

fn pjg_get_zerosort_scan(
    geom: &ImageGeometry,
    coeffs: &CoeffStorage,
    sv: &mut [u8; 64],
    cmp: usize,
) {
    let mut zdist = if coeffs.zdist_valid {
        coeffs.zdist[cmp]
    } else {
        let bc = geom.cmpnfo[cmp].bc;
        let mut zd = [0u32; 64];
        for (bpos, slot) in zd.iter_mut().enumerate() {
            let band = coeffs.band(cmp, bpos, bc);
            *slot = band.iter().filter(|&&v| v == 0).count() as u32;
        }
        zd
    };

    for (i, slot) in sv.iter_mut().enumerate() {
        *slot = i as u8;
    }

    let mut done = false;
    while !done {
        done = true;
        for i in 2..64 {
            if zdist[i] < zdist[i - 1] {
                zdist.swap(i, i - 1);
                sv.swap(i, i - 1);
                done = false;
            }
        }
    }
}

fn pjg_optimize_header(hdrdata: &mut [u8], stage: StageId) -> Result<(), CodecError> {
    let mut hpos = 0usize;
    while hpos < hdrdata.len() {
        let (seg_type, len) = read_header_segment(hdrdata, hpos)
            .map_err(|e| CodecError::fatal(stage, e.message().to_string()))?;
        if seg_type == 0xC4 {
            let fpos = hpos + len;
            hpos += 4;
            while hpos < fpos {
                if hpos + 17 > fpos {
                    return Err(CodecError::fatal(stage, "size mismatch in dht marker"));
                }
                hpos += 1;
                let Some(sym_count) = jpg_parse_dht_counts(&hdrdata[hpos..]) else {
                    return Err(CodecError::fatal(stage, "size mismatch in dht marker"));
                };
                let skip = 16 + sym_count;
                if hpos + skip > fpos {
                    return Err(CodecError::fatal(stage, "size mismatch in dht marker"));
                }
                for (i, &std_tbl) in STD_HUFF_TABLES.iter().enumerate() {
                    if hpos + std_tbl.len() > fpos {
                        continue;
                    }
                    if &hdrdata[hpos..hpos + std_tbl.len()] == std_tbl {
                        hdrdata[hpos] = (std_tbl.len() - 16 - i) as u8;
                        hdrdata[hpos + 1] = i as u8;
                        hdrdata[hpos + 2..hpos + std_tbl.len()].fill(0);
                        break;
                    }
                }
                hpos += skip;
            }
        } else if seg_type == 0xDB {
            let fpos = hpos + len;
            hpos += 4;
            while hpos < fpos {
                let prec = lbits_u8(hdrdata[hpos], 4);
                hpos += 1;
                if prec == 1 {
                    if hpos + 128 > fpos {
                        return Err(CodecError::fatal(stage, "size mismatch in dqt marker"));
                    }
                    hpos += 128;
                    continue;
                }
                if hpos + 64 > fpos {
                    return Err(CodecError::fatal(stage, "size mismatch in dqt marker"));
                }
                for spos in (1..64).rev() {
                    hdrdata[hpos + spos] = hdrdata[hpos + spos].wrapping_sub(hdrdata[hpos + spos - 1]);
                }
                hpos += 64;
            }
        } else {
            hpos += len;
        }
    }
    Ok(())
}

fn pjg_unoptimize_header(hdrdata: &mut [u8], stage: StageId) -> Result<(), CodecError> {
    let mut hpos = 0usize;
    while hpos < hdrdata.len() {
        let (seg_type, len) = read_header_segment(hdrdata, hpos)
            .map_err(|e| CodecError::fatal(stage, e.message().to_string()))?;
        if seg_type == 0xC4 {
            let fpos = hpos + len;
            hpos += 4;
            while hpos < fpos {
                if hpos + 17 > fpos {
                    return Err(CodecError::fatal(stage, "size mismatch in dht marker"));
                }
                hpos += 1;
                if hdrdata[hpos] > 2 {
                    let i = usize::from(hdrdata[hpos + 1]);
                    if i >= 4 || hpos + STD_HUFF_TABLES[i].len() > fpos {
                        return Err(CodecError::fatal(stage, "size mismatch in dht marker"));
                    }
                    let std_tbl = STD_HUFF_TABLES[i];
                    hdrdata[hpos..hpos + std_tbl.len()].copy_from_slice(std_tbl);
                }

                let mut skip = 16usize;
                for &b in &hdrdata[hpos..hpos + 16] {
                    skip += usize::from(b);
                }
                if hpos + skip > fpos {
                    return Err(CodecError::fatal(stage, "size mismatch in dht marker"));
                }
                hpos += skip;
            }
        } else if seg_type == 0xDB {
            let fpos = hpos + len;
            hpos += 4;
            while hpos < fpos {
                let prec = lbits_u8(hdrdata[hpos], 4);
                hpos += 1;
                if prec == 1 {
                    if hpos + 128 > fpos {
                        return Err(CodecError::fatal(stage, "size mismatch in dqt marker"));
                    }
                    hpos += 128;
                    continue;
                }
                if hpos + 64 > fpos {
                    return Err(CodecError::fatal(stage, "size mismatch in dqt marker"));
                }
                for spos in 1..64 {
                    hdrdata[hpos + spos] = hdrdata[hpos + spos].wrapping_add(hdrdata[hpos + spos - 1]);
                }
                hpos += 64;
            }
        } else {
            hpos += len;
        }
    }
    Ok(())
}

fn pjg_encode_zstscan(
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    enc: &mut ArithmeticEncoder,
    cmp: usize,
) -> Result<(), CodecError> {
    let mut zsrt = [0u8; 64];
    pjg_get_zerosort_scan(geom, coeffs, &mut zsrt, cmp);
    coeffs.zsrtscan[cmp] = zsrt;

    let mut freqlist = [0u8; 64];
    for (i, slot) in freqlist.iter_mut().enumerate() {
        *slot = i as u8;
    }

    let mut model = ModelS::new(64, 64, 1, 255)?;

    for i in 1..64 {
        model.exclude_symbols(64 - (i as i32));

        let mut tpos = 0usize;
        let mut c = i;
        while c < 64 {
            tpos += 1;
            while freqlist[tpos] == 0 {
                tpos += 1;
            }
            if freqlist[tpos] != zsrt[c] {
                break;
            }
            c += 1;
        }
        if c == 64 {
            model.encode(enc, 0)?;
            break;
        }

        let mut cpos = 1i32;
        tpos = 0;
        while freqlist[tpos] != zsrt[i] {
            if freqlist[tpos] != 0 {
                cpos += 1;
            }
            tpos += 1;
        }
        freqlist[tpos] = 0;

        model.encode(enc, cpos)?;
        model.shift_context(cpos)?;
    }

    Ok(())
}

fn pjg_decode_zstscan(
    coeffs: &mut CoeffStorage,
    dec: &mut ArithmeticDecoder<'_>,
    cmp: usize,
    stage: StageId,
) -> Result<(), CodecError> {
    let mut freqlist = [0u8; 64];
    for (i, slot) in freqlist.iter_mut().enumerate() {
        *slot = i as u8;
    }
    coeffs.zsrtscan[cmp][0] = 0;

    let mut model = ModelS::new(64, 64, 1, 255)?;

    for i in 1..64 {
        model.exclude_symbols(64 - (i as i32));

        let mut cpos = i32::from(model.decode(dec)?);
        model.shift_context(cpos)?;

        if cpos == 0 {
            let mut tpos = 0usize;
            for slot in &mut coeffs.zsrtscan[cmp][i..64] {
                tpos += 1;
                while tpos < 64 && freqlist[tpos] == 0 {
                    tpos += 1;
                }
                if tpos >= 64 {
                    return Err(CodecError::fatal(stage, "corrupted arithmetic stream"));
                }
                *slot = freqlist[tpos];
            }
            break;
        }

        let mut tpos = 0usize;
        while tpos < 64 {
            if freqlist[tpos] != 0 {
                cpos -= 1;
            }
            if cpos == 0 {
                break;
            }
            tpos += 1;
        }
        if tpos >= 64 {
            return Err(CodecError::fatal(stage, "corrupted arithmetic stream"));
        }

        coeffs.zsrtscan[cmp][i] = freqlist[tpos];
        freqlist[tpos] = 0;
    }

    Ok(())
}

fn pjg_encode_zdst_high(
    geom: &ImageGeometry,
    coeffs: &CoeffStorage,
    enc: &mut ArithmeticEncoder,
    cmp: usize,
) -> Result<(), CodecError> {
    let mut model = ModelS::new(50, 26, 1, 255)?;
    let zdstls = &coeffs.zdstdata[cmp];
    let w = geom.cmpnfo[cmp].bch;
    let bc = geom.cmpnfo[cmp].bc;

    for dpos in 0..bc {
        let (oa, ob) = get_context_nnb(dpos, w);
        let a = oa.map_or(0, |idx| i32::from(zdstls[idx]));
        let b = ob.map_or(0, |idx| i32::from(zdstls[idx]));
        model.shift_context((a + b + 2) / 4)?;
        model.encode(enc, i32::from(zdstls[dpos]))?;
    }
    Ok(())
}

fn pjg_decode_zdst_high(
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    dec: &mut ArithmeticDecoder<'_>,
    cmp: usize,
) -> Result<(), CodecError> {
    let mut model = ModelS::new(50, 26, 1, 255)?;
    let zdstls = &mut coeffs.zdstdata[cmp];
    let w = geom.cmpnfo[cmp].bch;
    let bc = geom.cmpnfo[cmp].bc;

    for dpos in 0..bc {
        let (oa, ob) = get_context_nnb(dpos, w);
        let a = oa.map_or(0, |idx| i32::from(zdstls[idx]));
        let b = ob.map_or(0, |idx| i32::from(zdstls[idx]));
        model.shift_context((a + b + 2) / 4)?;
        zdstls[dpos] = model.decode(dec)? as u8;
    }
    Ok(())
}

fn pjg_encode_zdst_low(
    geom: &ImageGeometry,
    coeffs: &CoeffStorage,
    enc: &mut ArithmeticEncoder,
    cmp: usize,
) -> Result<(), CodecError> {
    let mut model = FlatModelS2::new(8, 8, 255)?;
    let bc = geom.cmpnfo[cmp].bc;
    let zdstls_x = &coeffs.zdstxlow[cmp][..bc];
    let zdstls_y = &coeffs.zdstylow[cmp][..bc];
    let ctx_eobx = &coeffs.eobxhigh[cmp][..bc];
    let ctx_eoby = &coeffs.eobyhigh[cmp][..bc];
    let ctx_zdst = &coeffs.zdstdata[cmp][..bc];

    for dpos in 0..bc {
        model.encode_ctx2_fast(
            enc,
            (i32::from(ctx_zdst[dpos]) + 3) / 7,
            i32::from(ctx_eobx[dpos]),
            0,
            8,
            i32::from(zdstls_x[dpos]),
        )?;
    }
    for dpos in 0..bc {
        model.encode_ctx2_fast(
            enc,
            (i32::from(ctx_zdst[dpos]) + 3) / 7,
            i32::from(ctx_eoby[dpos]),
            0,
            8,
            i32::from(zdstls_y[dpos]),
        )?;
    }
    Ok(())
}

fn pjg_decode_zdst_low(
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    dec: &mut ArithmeticDecoder<'_>,
    cmp: usize,
) -> Result<(), CodecError> {
    let mut model = FlatModelS2::new(8, 8, 255)?;
    let bc = geom.cmpnfo[cmp].bc;
    let zdstls_x = &mut coeffs.zdstxlow[cmp][..bc];
    let zdstls_y = &mut coeffs.zdstylow[cmp][..bc];
    let ctx_eobx = &coeffs.eobxhigh[cmp][..bc];
    let ctx_eoby = &coeffs.eobyhigh[cmp][..bc];
    let ctx_zdst = &coeffs.zdstdata[cmp][..bc];

    for dpos in 0..bc {
        zdstls_x[dpos] = model.decode_ctx2_fast(
            dec,
            (i32::from(ctx_zdst[dpos]) + 3) / 7,
            i32::from(ctx_eobx[dpos]),
            0,
            8,
        )? as u8;
    }
    for dpos in 0..bc {
        zdstls_y[dpos] = model.decode_ctx2_fast(
            dec,
            (i32::from(ctx_zdst[dpos]) + 3) / 7,
            i32::from(ctx_eoby[dpos]),
            0,
            8,
        )? as u8;
    }
    Ok(())
}

fn pjg_encode_ac_high(
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    settings: &CodecSettings,
    enc: &mut ArithmeticEncoder,
    cmp: usize,
) -> Result<(), CodecError> {
    let segm_cnt = i32::from(settings.segm_cnt[cmp]);
    let segm_tab = &SEGM_TABLES[usize::from(settings.segm_cnt[cmp] - 1)];

    let mut mod_len = FlatModelS2::new(11, segm_cnt.max(11), 255)?;
    let mut mod_res = FlatModelB2::new(segm_cnt as usize, 255)?;
    let mut mod_sgn = FlatModelB1::<9>::new(255)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;

    let row_cap = w.max(1);
    let mut prev2: Vec<u16> = try_zeroed_vec(row_cap)?;
    let mut prev1: Vec<u16> = try_zeroed_vec(row_cap)?;
    let mut curr: Vec<u16> = try_zeroed_vec(row_cap)?;
    let mut prev_sgn: Vec<u8> = try_zeroed_vec(row_cap + 1)?;
    let mut curr_sgn: Vec<u8> = try_zeroed_vec(row_cap + 1)?;
    let (mut p2_dirty, mut p1_dirty, mut curr_dirty) = (false, false, false);
    let (mut prev_sgn_dirty, mut curr_sgn_dirty) = (false, false);
    let mut zdstls: Vec<u8> = Vec::new();
    zdstls
        .try_reserve_exact(bc)
        .map_err(|_| CodecError::OutOfMemory)?;
    zdstls.extend_from_slice(&coeffs.zdstdata[cmp][..bc]);
    let mut remaining_nonzero = zdstls.iter().filter(|&&z| z != 0).count();

    let zsrt = coeffs.zsrtscan[cmp];
    coeffs.eobxhigh[cmp][..bc].fill(0);
    coeffs.eobyhigh[cmp][..bc].fill(0);

    for &z in &zsrt[1..64] {
        let bpos = usize::from(z);
        let b_x = UNZIGZAG[bpos] % 8;
        let b_y = UNZIGZAG[bpos] / 8;
        if b_x == 0 || b_y == 0 {
            continue;
        }
        if remaining_nonzero == 0 {
            break;
        }

        if p2_dirty {
            prev2.fill(0);
            p2_dirty = false;
        }
        if p1_dirty {
            prev1.fill(0);
            p1_dirty = false;
        }
        if curr_dirty {
            curr.fill(0);
            curr_dirty = false;
        }
        if prev_sgn_dirty {
            prev_sgn.fill(0);
            prev_sgn_dirty = false;
        }
        if curr_sgn_dirty {
            curr_sgn.fill(0);
            curr_sgn_dirty = false;
        }

        let max_val = geom.max_v(cmp, bpos);
        let max_len = bitlen_1024p(max_val);
        let (excl_mask, excl_sb0) = mod_len.exclusion_mask(max_len);

        let stride = coeffs.band_stride(cmp, bc);
        let band = &coeffs.colldata[cmp][bpos * stride..bpos * stride + bc];
        let eob_x = &mut coeffs.eobxhigh[cmp][..bc];
        let eob_y = &mut coeffs.eobyhigh[cmp][..bc];

        let mut dpos = 0usize;
        let mut p_y = 0usize;
        while dpos < bc {
            let row_w = w.min(bc - dpos);
            if row_w == 0 {
                break;
            }
            let band_row = &band[dpos..dpos + row_w];
            let zdst_row = &mut zdstls[dpos..dpos + row_w];
            let eob_x_row = &mut eob_x[dpos..dpos + row_w];
            let eob_y_row = &mut eob_y[dpos..dpos + row_w];
            let prev2_r = &prev2[..w];
            let prev1_r = &prev1[..w];
            let curr_r = &mut curr[..w];
            let prev_sgn_r = &prev_sgn[1..w + 1];
            let curr_sgn_r = &mut curr_sgn[..w + 1];
            let interior_row = p_y >= 2;

            let mut p_x = 0usize;
            if interior_row && row_w >= 4 {
                while p_x < 2 {
                    let z_cur = zdst_row[p_x];
                    if z_cur != 0 {
                        let snum = i32::from(segm_tab[usize::from(z_cur & 63)]);
                        let r_x = w - (p_x + 1);
                        let ctx_len =
                            bitlen_1024p(pjg_aavrg_row(prev2_r, prev1_r, curr_r, p_y, p_x, r_x));
                        let cval = band_row[p_x];
                        let absv = abs_val_i16(cval);
                        let clen = bitlen_1024_u32(absv as u32);
                        mod_len.encode_ctx2_fast(enc, ctx_len, snum, excl_mask, excl_sb0, clen)?;
                        if cval != 0 {
                            let sgn = u8::from(cval <= 0);
                            for bp in (0..=(clen - 2)).rev() {
                                let bt = bit_n_i32(absv, bp as u32);
                                mod_res.encode_ctx(enc, snum, bp, bt)?;
                            }
                            let ctx_sgn = i32::from(curr_sgn_r[p_x]) + 3 * i32::from(prev_sgn_r[p_x]);
                            mod_sgn.encode_ctx(enc, ctx_sgn, sgn)?;
                            curr_r[p_x] = absv as u16;
                            curr_dirty = true;
                            curr_sgn_r[p_x + 1] = sgn + 1;
                            curr_sgn_dirty = true;
                            let rem_z = z_cur - 1;
                            zdst_row[p_x] = rem_z;
                            if rem_z == 0 {
                                remaining_nonzero -= 1;
                            }
                            eob_x_row[p_x] = eob_x_row[p_x].max(b_x);
                            eob_y_row[p_x] = eob_y_row[p_x].max(b_y);
                        }
                    }
                    p_x += 1;
                }
                let int_end = row_w - 1;
                while p_x < int_end {
                    let mut z_cur = zdst_row[p_x];
                    if z_cur == 0 {
                        p_x += 1;
                        let Some(off) = find_next_nonzero(&zdst_row[p_x..int_end]) else {
                            p_x = int_end;
                            break;
                        };
                        p_x += off;
                        z_cur = zdst_row[p_x];
                    }
                    let snum = i32::from(segm_tab[usize::from(z_cur & 63)]);
                    let ctx_len =
                        bitlen_1024_u32(pjg_aavrg_interior(prev2_r, prev1_r, curr_r, p_x));
                    let cval = band_row[p_x];
                    let absv = abs_val_i16(cval);
                    let clen = bitlen_1024_u32(absv as u32);
                    mod_len.encode_ctx2_fast(enc, ctx_len, snum, excl_mask, excl_sb0, clen)?;
                    if cval != 0 {
                        let sgn = u8::from(cval <= 0);
                        for bp in (0..=(clen - 2)).rev() {
                            let bt = bit_n_i32(absv, bp as u32);
                            mod_res.encode_ctx(enc, snum, bp, bt)?;
                        }
                        let ctx_sgn = i32::from(curr_sgn_r[p_x]) + 3 * i32::from(prev_sgn_r[p_x]);
                        mod_sgn.encode_ctx(enc, ctx_sgn, sgn)?;
                        curr_r[p_x] = absv as u16;
                        curr_dirty = true;
                        curr_sgn_r[p_x + 1] = sgn + 1;
                        curr_sgn_dirty = true;
                        let rem_z = z_cur - 1;
                        zdst_row[p_x] = rem_z;
                        if rem_z == 0 {
                            remaining_nonzero -= 1;
                        }
                        eob_x_row[p_x] = eob_x_row[p_x].max(b_x);
                        eob_y_row[p_x] = eob_y_row[p_x].max(b_y);
                    }
                    p_x += 1;
                }
                if p_x < row_w {
                    let z_cur = zdst_row[p_x];
                    if z_cur != 0 {
                        let snum = i32::from(segm_tab[usize::from(z_cur & 63)]);
                        let r_x = w - (p_x + 1);
                        let ctx_len =
                            bitlen_1024p(pjg_aavrg_row(prev2_r, prev1_r, curr_r, p_y, p_x, r_x));
                        let cval = band_row[p_x];
                        let absv = abs_val_i16(cval);
                        let clen = bitlen_1024_u32(absv as u32);
                        mod_len.encode_ctx2_fast(enc, ctx_len, snum, excl_mask, excl_sb0, clen)?;
                        if cval != 0 {
                            let sgn = u8::from(cval <= 0);
                            for bp in (0..=(clen - 2)).rev() {
                                let bt = bit_n_i32(absv, bp as u32);
                                mod_res.encode_ctx(enc, snum, bp, bt)?;
                            }
                            let ctx_sgn = i32::from(curr_sgn_r[p_x]) + 3 * i32::from(prev_sgn_r[p_x]);
                            mod_sgn.encode_ctx(enc, ctx_sgn, sgn)?;
                            curr_r[p_x] = absv as u16;
                            curr_dirty = true;
                            curr_sgn_r[p_x + 1] = sgn + 1;
                            curr_sgn_dirty = true;
                            let rem_z = z_cur - 1;
                            zdst_row[p_x] = rem_z;
                            if rem_z == 0 {
                                remaining_nonzero -= 1;
                            }
                            eob_x_row[p_x] = eob_x_row[p_x].max(b_x);
                            eob_y_row[p_x] = eob_y_row[p_x].max(b_y);
                        }
                    }
                }
            } else {
                while p_x < row_w {
                    let mut z_cur = zdst_row[p_x];
                    if z_cur == 0 {
                        p_x += 1;
                        let Some(off) = find_next_nonzero(&zdst_row[p_x..]) else {
                            break;
                        };
                        p_x += off;
                        z_cur = zdst_row[p_x];
                    }
                    let snum = i32::from(segm_tab[usize::from(z_cur & 63)]);
                    let r_x = w - (p_x + 1);
                    let ctx_len =
                        bitlen_1024p(pjg_aavrg_row(prev2_r, prev1_r, curr_r, p_y, p_x, r_x));
                    let cval = band_row[p_x];
                    let absv = abs_val_i16(cval);
                    let clen = bitlen_1024_u32(absv as u32);
                    mod_len.encode_ctx2_fast(enc, ctx_len, snum, excl_mask, excl_sb0, clen)?;
                    if cval != 0 {
                        let sgn = u8::from(cval <= 0);
                        for bp in (0..=(clen - 2)).rev() {
                            let bt = bit_n_i32(absv, bp as u32);
                            mod_res.encode_ctx(enc, snum, bp, bt)?;
                        }
                        let ctx_sgn = i32::from(curr_sgn_r[p_x]) + 3 * i32::from(prev_sgn_r[p_x]);
                        mod_sgn.encode_ctx(enc, ctx_sgn, sgn)?;
                        curr_r[p_x] = absv as u16;
                        curr_dirty = true;
                        curr_sgn_r[p_x + 1] = sgn + 1;
                        curr_sgn_dirty = true;
                        let rem_z = z_cur - 1;
                        zdst_row[p_x] = rem_z;
                        if rem_z == 0 {
                            remaining_nonzero -= 1;
                        }
                        eob_x_row[p_x] = eob_x_row[p_x].max(b_x);
                        eob_y_row[p_x] = eob_y_row[p_x].max(b_y);
                    }
                    p_x += 1;
                }
            }
            dpos += row_w;
            p_y += 1;
            if dpos < bc {
                std::mem::swap(&mut prev2, &mut prev1);
                std::mem::swap(&mut prev1, &mut curr);
                (p2_dirty, p1_dirty, curr_dirty) = (p1_dirty, curr_dirty, p2_dirty);
                if curr_dirty {
                    curr.fill(0);
                    curr_dirty = false;
                }
                std::mem::swap(&mut prev_sgn, &mut curr_sgn);
                std::mem::swap(&mut prev_sgn_dirty, &mut curr_sgn_dirty);
                if curr_sgn_dirty {
                    curr_sgn.fill(0);
                    curr_sgn_dirty = false;
                }
            }
        }

        mod_len.flush_model();
        mod_res.flush_model();
        mod_sgn.flush_model();
    }

    Ok(())
}

fn pjg_decode_ac_high(
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    settings: &CodecSettings,
    dec: &mut ArithmeticDecoder<'_>,
    cmp: usize,
) -> Result<(), CodecError> {
    let segm_cnt = i32::from(settings.segm_cnt[cmp]);
    let segm_tab = &SEGM_TABLES[usize::from(settings.segm_cnt[cmp] - 1)];

    let mut mod_len = FlatModelS2::new(11, segm_cnt.max(11), 255)?;
    let mut mod_res = FlatModelB2::new(segm_cnt as usize, 255)?;
    let mut mod_sgn = FlatModelB1::<9>::new(255)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;

    let row_cap = w.max(1);
    let mut prev2: Vec<u16> = try_zeroed_vec(row_cap)?;
    let mut prev1: Vec<u16> = try_zeroed_vec(row_cap)?;
    let mut curr: Vec<u16> = try_zeroed_vec(row_cap)?;
    let mut prev_sgn: Vec<u8> = try_zeroed_vec(row_cap + 1)?;
    let mut curr_sgn: Vec<u8> = try_zeroed_vec(row_cap + 1)?;
    let (mut p2_dirty, mut p1_dirty, mut curr_dirty) = (false, false, false);
    let (mut prev_sgn_dirty, mut curr_sgn_dirty) = (false, false);
    let mut zdstls: Vec<u8> = Vec::new();
    zdstls
        .try_reserve_exact(bc)
        .map_err(|_| CodecError::OutOfMemory)?;
    zdstls.extend_from_slice(&coeffs.zdstdata[cmp][..bc]);
    let mut remaining_nonzero = zdstls.iter().filter(|&&z| z != 0).count();

    let zsrt = coeffs.zsrtscan[cmp];

    for &z in &zsrt[1..64] {
        let bpos = usize::from(z);
        let b_x = UNZIGZAG[bpos] % 8;
        let b_y = UNZIGZAG[bpos] / 8;
        if b_x == 0 || b_y == 0 {
            continue;
        }
        if remaining_nonzero == 0 {
            break;
        }

        if p2_dirty {
            prev2.fill(0);
            p2_dirty = false;
        }
        if p1_dirty {
            prev1.fill(0);
            p1_dirty = false;
        }
        if curr_dirty {
            curr.fill(0);
            curr_dirty = false;
        }
        if prev_sgn_dirty {
            prev_sgn.fill(0);
            prev_sgn_dirty = false;
        }
        if curr_sgn_dirty {
            curr_sgn.fill(0);
            curr_sgn_dirty = false;
        }

        let max_val = geom.max_v(cmp, bpos);
        let max_len = bitlen_1024p(max_val);
        let (excl_mask, excl_sb0) = mod_len.exclusion_mask(max_len);

        let stride = coeffs.band_stride(cmp, bc);
        let band = &mut coeffs.colldata[cmp][bpos * stride..bpos * stride + bc];
        let eob_x = &mut coeffs.eobxhigh[cmp][..bc];
        let eob_y = &mut coeffs.eobyhigh[cmp][..bc];

        let mut dpos = 0usize;
        let mut p_y = 0usize;
        while dpos < bc {
            let row_w = w.min(bc - dpos);
            if row_w == 0 {
                break;
            }
            let band_row = &mut band[dpos..dpos + row_w];
            let zdst_row = &mut zdstls[dpos..dpos + row_w];
            let eob_x_row = &mut eob_x[dpos..dpos + row_w];
            let eob_y_row = &mut eob_y[dpos..dpos + row_w];
            let prev2_r = &prev2[..w];
            let prev1_r = &prev1[..w];
            let curr_r = &mut curr[..w];
            let prev_sgn_r = &prev_sgn[1..w + 1];
            let curr_sgn_r = &mut curr_sgn[..w + 1];
            let interior_row = p_y >= 2;

            let mut p_x = 0usize;
            macro_rules! decode_high_cell {
                ($p_x:expr, $z_cur:expr, $ctx_len:expr) => {{
                    let px = $p_x;
                    let zc = $z_cur;
                    let snum = i32::from(segm_tab[usize::from(zc & 63)]);
                    let clen = i32::from(mod_len.decode_ctx2_fast(
                        dec,
                        $ctx_len,
                        snum,
                        excl_mask,
                        excl_sb0,
                    )?);
                    if clen != 0 {
                        let mut absv = 1i32;
                        for bp in (0..=(clen - 2)).rev() {
                            let bt = mod_res.decode_ctx(dec, snum, bp)?;
                            absv = (absv << 1) | i32::from(bt);
                        }
                        let ctx_sgn = i32::from(curr_sgn_r[px]) + 3 * i32::from(prev_sgn_r[px]);
                        let sgn = mod_sgn.decode_ctx(dec, ctx_sgn)?;

                        band_row[px] = if sgn == 0 { absv as i16 } else { -(absv as i16) };
                        curr_r[px] = absv as u16;
                        curr_dirty = true;
                        curr_sgn_r[px + 1] = sgn + 1;
                        curr_sgn_dirty = true;
                        let rem_z = zc - 1;
                        zdst_row[px] = rem_z;
                        if rem_z == 0 {
                            remaining_nonzero -= 1;
                        }
                        eob_x_row[px] = eob_x_row[px].max(b_x);
                        eob_y_row[px] = eob_y_row[px].max(b_y);
                    }
                }};
            }
            if interior_row && row_w >= 4 {
                while p_x < 2 {
                    let z_cur = zdst_row[p_x];
                    if z_cur != 0 {
                        let r_x = w - (p_x + 1);
                        let ctx_len =
                            bitlen_1024p(pjg_aavrg_row(prev2_r, prev1_r, curr_r, p_y, p_x, r_x));
                        decode_high_cell!(p_x, z_cur, ctx_len);
                    }
                    p_x += 1;
                }
                let int_end = row_w - 1;
                while p_x < int_end {
                    let mut z_cur = zdst_row[p_x];
                    if z_cur == 0 {
                        p_x += 1;
                        let Some(off) = find_next_nonzero(&zdst_row[p_x..int_end]) else {
                            p_x = int_end;
                            break;
                        };
                        p_x += off;
                        z_cur = zdst_row[p_x];
                    }
                    let ctx_len =
                        bitlen_1024_u32(pjg_aavrg_interior(prev2_r, prev1_r, curr_r, p_x));
                    decode_high_cell!(p_x, z_cur, ctx_len);
                    p_x += 1;
                }
                if p_x < row_w {
                    let z_cur = zdst_row[p_x];
                    if z_cur != 0 {
                        let r_x = w - (p_x + 1);
                        let ctx_len =
                            bitlen_1024p(pjg_aavrg_row(prev2_r, prev1_r, curr_r, p_y, p_x, r_x));
                        decode_high_cell!(p_x, z_cur, ctx_len);
                    }
                }
            } else {
                while p_x < row_w {
                    let mut z_cur = zdst_row[p_x];
                    if z_cur == 0 {
                        p_x += 1;
                        let Some(off) = find_next_nonzero(&zdst_row[p_x..]) else {
                            break;
                        };
                        p_x += off;
                        z_cur = zdst_row[p_x];
                    }
                    let r_x = w - (p_x + 1);
                    let ctx_len =
                        bitlen_1024p(pjg_aavrg_row(prev2_r, prev1_r, curr_r, p_y, p_x, r_x));
                    decode_high_cell!(p_x, z_cur, ctx_len);
                    p_x += 1;
                }
            }
            dpos += row_w;
            p_y += 1;
            if dpos < bc {
                std::mem::swap(&mut prev2, &mut prev1);
                std::mem::swap(&mut prev1, &mut curr);
                (p2_dirty, p1_dirty, curr_dirty) = (p1_dirty, curr_dirty, p2_dirty);
                if curr_dirty {
                    curr.fill(0);
                    curr_dirty = false;
                }
                std::mem::swap(&mut prev_sgn, &mut curr_sgn);
                std::mem::swap(&mut prev_sgn_dirty, &mut curr_sgn_dirty);
                if curr_sgn_dirty {
                    curr_sgn.fill(0);
                    curr_sgn_dirty = false;
                }
            }
        }

        mod_len.flush_model();
        mod_res.flush_model();
        mod_sgn.flush_model();
    }

    Ok(())
}

fn pjg_encode_ac_low(
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    settings: &CodecSettings,
    enc: &mut ArithmeticEncoder,
    cmp: usize,
) -> Result<(), CodecError> {
    let segm_cnt = i32::from(settings.segm_cnt[cmp]);
    let nois_trs = i32::from(settings.nois_trs[cmp]);

    let mut mod_len = FlatModelS2::new(11, segm_cnt.max(11), 255)?;
    let mut mod_res = FlatModelB2::new(16, 255)?;
    let mut mod_top = TopBitModel::new(nois_trs)?;
    let mut mod_sgn = FlatModelB1::<11>::new(255)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;
    let recip = recip_table();

    let mut rem_x = coeffs.zdstxlow[cmp][..bc].iter().filter(|&&z| z != 0).count();
    let mut rem_y = coeffs.zdstylow[cmp][..bc].iter().filter(|&&z| z != 0).count();

    for i in 2..16 {
        if rem_x == 0 && rem_y == 0 {
            break;
        }
        let b_x = if i % 2 == 0 { i / 2 } else { 0 };
        let b_y = if i % 2 == 1 { i / 2 } else { 0 };
        let check_x = b_x == 0;
        let dir_rem = if check_x { &mut rem_y } else { &mut rem_x };
        if *dir_rem == 0 {
            mod_len.flush_model();
            mod_res.flush_model();
            mod_top.flush_model();
            mod_sgn.flush_model();
            continue;
        }

        let bpos = usize::from(ZIGZAG[b_x + 8 * b_y]);
        let mut zpos_arr = [0usize; 8];
        let mut pred_cf = [0i64; 8];
        if check_x {
            for k in 0..8 {
                let zpos = usize::from(ZIGZAG[k + 8 * b_y]);
                zpos_arr[k] = zpos;
                pred_cf[k] = i64::from(ICOS_BASE_COL0[k]) * i64::from(geom.quant(cmp, zpos));
            }
        } else {
            for k in 0..8 {
                let zpos = usize::from(ZIGZAG[b_x + 8 * k]);
                zpos_arr[k] = zpos;
                pred_cf[k] = i64::from(ICOS_BASE_COL0[k]) * i64::from(geom.quant(cmp, zpos));
            }
        }
        let q0 = geom.quant(cmp, bpos);
        let q0_recip = recip.packed_entry(u32::from(q0));

        let stride = coeffs.band_stride(cmp, bc);
        let flat = &coeffs.colldata[cmp];
        let band_b0 = &flat[bpos * stride..bpos * stride + bc];
        let coeffs_hi: [&[i16]; 7] = [
            &flat[zpos_arr[1] * stride..zpos_arr[1] * stride + bc],
            &flat[zpos_arr[2] * stride..zpos_arr[2] * stride + bc],
            &flat[zpos_arr[3] * stride..zpos_arr[3] * stride + bc],
            &flat[zpos_arr[4] * stride..zpos_arr[4] * stride + bc],
            &flat[zpos_arr[5] * stride..zpos_arr[5] * stride + bc],
            &flat[zpos_arr[6] * stride..zpos_arr[6] * stride + bc],
            &flat[zpos_arr[7] * stride..zpos_arr[7] * stride + bc],
        ];
        let zdstls = if check_x {
            &mut coeffs.zdstylow[cmp][..bc]
        } else {
            &mut coeffs.zdstxlow[cmp][..bc]
        };

        let max_valp = geom.max_v(cmp, bpos);
        let max_valn = -max_valp;
        let max_len = bitlen_1024p(max_valp);
        let (excl_mask, excl_sb0) = mod_len.exclusion_mask(max_len);
        let thrs_bp = if max_len > nois_trs {
            max_len - nois_trs
        } else {
            0
        };

        let mut dpos = 0usize;
        let mut p_y = 0usize;
        while dpos < bc {
            let row_w = w.min(bc - dpos);
            if row_w == 0 {
                break;
            }
            let zdst_row = &mut zdstls[dpos..dpos + row_w];
            let b0_row = &band_b0[dpos..dpos + row_w];
            let cur_hi: [&[i16]; 7] = [
                &coeffs_hi[0][dpos..dpos + row_w],
                &coeffs_hi[1][dpos..dpos + row_w],
                &coeffs_hi[2][dpos..dpos + row_w],
                &coeffs_hi[3][dpos..dpos + row_w],
                &coeffs_hi[4][dpos..dpos + row_w],
                &coeffs_hi[5][dpos..dpos + row_w],
                &coeffs_hi[6][dpos..dpos + row_w],
            ];
            let has_prev_row = !check_x && p_y > 0;
            let prev_b0_row: &[i16] = if has_prev_row {
                &band_b0[dpos - w..dpos - w + row_w]
            } else {
                &[]
            };
            let prev_hi: [&[i16]; 7] = if has_prev_row {
                let p = dpos - w;
                [
                    &coeffs_hi[0][p..p + row_w],
                    &coeffs_hi[1][p..p + row_w],
                    &coeffs_hi[2][p..p + row_w],
                    &coeffs_hi[3][p..p + row_w],
                    &coeffs_hi[4][p..p + row_w],
                    &coeffs_hi[5][p..p + row_w],
                    &coeffs_hi[6][p..p + row_w],
                ]
            } else {
                [&[]; 7]
            };

            let mut p_x = 0usize;
            while p_x < row_w {
                let mut z_u8 = zdst_row[p_x];
                if z_u8 == 0 {
                    p_x += 1;
                    let Some(off) = find_next_nonzero(&zdst_row[p_x..]) else {
                        break;
                    };
                    p_x += off;
                    z_u8 = zdst_row[p_x];
                }
                let zdst_cur = i32::from(z_u8);
                let ctx_lak = if check_x {
                    if p_x > 0 {
                        pjg_lakh_context_rows(
                            b0_row[p_x - 1],
                            &cur_hi,
                            &cur_hi,
                            p_x,
                            p_x - 1,
                            &pred_cf,
                            q0,
                            q0_recip,
                            max_valn,
                            max_valp,
                        )
                    } else {
                        0
                    }
                } else if p_y > 0 {
                    pjg_lakh_context_rows(
                        prev_b0_row[p_x],
                        &cur_hi,
                        &prev_hi,
                        p_x,
                        p_x,
                        &pred_cf,
                        q0,
                        q0_recip,
                        max_valn,
                        max_valp,
                    )
                } else {
                    0
                };
                debug_assert!(max_valp <= 2047 && (-2047..=2047).contains(&ctx_lak));
                let ctx_abs = ctx_lak.unsigned_abs();
                let ctx_len = bit_length_u32(ctx_abs);

                let cval = b0_row[p_x];
                let absv = abs_val_i16(cval);
                debug_assert!((0..=2047).contains(&absv));
                let clen = bit_length_u32(absv as u32);
                mod_len.encode_ctx2_fast(enc, ctx_len, zdst_cur, excl_mask, excl_sb0, clen)?;
                if cval != 0 {
                    let sgn = u8::from(cval <= 0);

                    let mut bp = clen - 2;
                    let mut ctx_res = if bp >= thrs_bp { 1i32 } else { 0i32 };
                    let ctx_abs = ctx_abs as i32;
                    let ctx_sgn = if ctx_lak == 0 {
                        0
                    } else if ctx_lak > 0 {
                        1
                    } else {
                        2
                    };

                    while bp >= thrs_bp {
                        let bt = bit_n_i32(absv, bp as u32);
                        mod_top.encode_ctx3(
                            enc,
                            ctx_abs >> (thrs_bp as u32),
                            ctx_res,
                            clen - thrs_bp,
                            bt,
                        )?;
                        ctx_res = (ctx_res << 1) | i32::from(bt);
                        bp -= 1;
                    }
                    while bp >= 0 {
                        let bt = bit_n_i32(absv, bp as u32);
                        mod_res.encode_ctx(enc, zdst_cur, bp, bt)?;
                        bp -= 1;
                    }
                    mod_sgn.encode_ctx(enc, ctx_sgn, sgn)?;
                    let rem_z = z_u8 - 1;
                    zdst_row[p_x] = rem_z;
                    if rem_z == 0 {
                        *dir_rem -= 1;
                    }
                }
                p_x += 1;
            }
            dpos += row_w;
            p_y += 1;
        }

        mod_len.flush_model();
        mod_res.flush_model();
        mod_top.flush_model();
        mod_sgn.flush_model();
    }

    Ok(())
}

fn pjg_decode_ac_low(
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    settings: &CodecSettings,
    dec: &mut ArithmeticDecoder<'_>,
    cmp: usize,
) -> Result<(), CodecError> {
    let segm_cnt = i32::from(settings.segm_cnt[cmp]);
    let nois_trs = i32::from(settings.nois_trs[cmp]);

    let mut mod_len = FlatModelS2::new(11, segm_cnt.max(11), 255)?;
    let mut mod_res = FlatModelB2::new(16, 255)?;
    let mut mod_top = TopBitModel::new(nois_trs)?;
    let mut mod_sgn = FlatModelB1::<11>::new(255)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;
    let recip = recip_table();

    let mut rem_x = coeffs.zdstxlow[cmp][..bc].iter().filter(|&&z| z != 0).count();
    let mut rem_y = coeffs.zdstylow[cmp][..bc].iter().filter(|&&z| z != 0).count();

    for i in 2..16 {
        if rem_x == 0 && rem_y == 0 {
            break;
        }
        let b_x = if i % 2 == 0 { i / 2 } else { 0 };
        let b_y = if i % 2 == 1 { i / 2 } else { 0 };
        let check_x = b_x == 0;
        let dir_rem = if check_x { &mut rem_y } else { &mut rem_x };
        if *dir_rem == 0 {
            mod_len.flush_model();
            mod_res.flush_model();
            mod_top.flush_model();
            mod_sgn.flush_model();
            continue;
        }

        let bpos = usize::from(ZIGZAG[b_x + 8 * b_y]);
        let mut zpos_arr = [0usize; 8];
        let mut pred_cf = [0i64; 8];
        if check_x {
            for k in 0..8 {
                let zpos = usize::from(ZIGZAG[k + 8 * b_y]);
                zpos_arr[k] = zpos;
                pred_cf[k] = i64::from(ICOS_BASE_COL0[k]) * i64::from(geom.quant(cmp, zpos));
            }
        } else {
            for k in 0..8 {
                let zpos = usize::from(ZIGZAG[b_x + 8 * k]);
                zpos_arr[k] = zpos;
                pred_cf[k] = i64::from(ICOS_BASE_COL0[k]) * i64::from(geom.quant(cmp, zpos));
            }
        }
        let q0 = geom.quant(cmp, bpos);
        let q0_recip = recip.packed_entry(u32::from(q0));

        let max_valp = geom.max_v(cmp, bpos);
        let max_valn = -max_valp;
        let max_len = bitlen_1024p(max_valp);
        let (excl_mask, excl_sb0) = mod_len.exclusion_mask(max_len);
        let thrs_bp = if max_len > nois_trs {
            max_len - nois_trs
        } else {
            0
        };

        let stride = coeffs.band_stride(cmp, bc);
        let split = (bpos + 1) * stride;
        let (lo, higher_flat) = coeffs.colldata[cmp].split_at_mut(split);
        let start = bpos * stride;
        let target_band = &mut lo[start..start + bc];
        let hi_slice = |zpos: usize| -> &[i16] {
            let off = (zpos - (bpos + 1)) * stride;
            &higher_flat[off..off + bc]
        };
        let coeffs_hi: [&[i16]; 7] = [
            hi_slice(zpos_arr[1]),
            hi_slice(zpos_arr[2]),
            hi_slice(zpos_arr[3]),
            hi_slice(zpos_arr[4]),
            hi_slice(zpos_arr[5]),
            hi_slice(zpos_arr[6]),
            hi_slice(zpos_arr[7]),
        ];
        let zdstls = if check_x {
            &mut coeffs.zdstylow[cmp][..bc]
        } else {
            &mut coeffs.zdstxlow[cmp][..bc]
        };

        let mut dpos = 0usize;
        let mut p_y = 0usize;
        while dpos < bc {
            let row_w = w.min(bc - dpos);
            if row_w == 0 {
                break;
            }
            let zdst_row = &mut zdstls[dpos..dpos + row_w];
            let (prev_bands, rest) = target_band.split_at_mut(dpos);
            let b0_row = &mut rest[..row_w];
            let has_prev_row = !check_x && p_y > 0;
            let prev_b0_row: &[i16] = if has_prev_row {
                &prev_bands[dpos - w..dpos - w + row_w]
            } else {
                &[]
            };
            let cur_hi: [&[i16]; 7] = [
                &coeffs_hi[0][dpos..dpos + row_w],
                &coeffs_hi[1][dpos..dpos + row_w],
                &coeffs_hi[2][dpos..dpos + row_w],
                &coeffs_hi[3][dpos..dpos + row_w],
                &coeffs_hi[4][dpos..dpos + row_w],
                &coeffs_hi[5][dpos..dpos + row_w],
                &coeffs_hi[6][dpos..dpos + row_w],
            ];
            let prev_hi: [&[i16]; 7] = if has_prev_row {
                let p = dpos - w;
                [
                    &coeffs_hi[0][p..p + row_w],
                    &coeffs_hi[1][p..p + row_w],
                    &coeffs_hi[2][p..p + row_w],
                    &coeffs_hi[3][p..p + row_w],
                    &coeffs_hi[4][p..p + row_w],
                    &coeffs_hi[5][p..p + row_w],
                    &coeffs_hi[6][p..p + row_w],
                ]
            } else {
                [&[]; 7]
            };

            let mut p_x = 0usize;
            while p_x < row_w {
                let mut z_u8 = zdst_row[p_x];
                if z_u8 == 0 {
                    p_x += 1;
                    let Some(off) = find_next_nonzero(&zdst_row[p_x..]) else {
                        break;
                    };
                    p_x += off;
                    z_u8 = zdst_row[p_x];
                }
                let zdst_cur = i32::from(z_u8);
                let ctx_lak = if check_x {
                    if p_x > 0 {
                        pjg_lakh_context_rows(
                            b0_row[p_x - 1],
                            &cur_hi,
                            &cur_hi,
                            p_x,
                            p_x - 1,
                            &pred_cf,
                            q0,
                            q0_recip,
                            max_valn,
                            max_valp,
                        )
                    } else {
                        0
                    }
                } else if p_y > 0 {
                    pjg_lakh_context_rows(
                        prev_b0_row[p_x],
                        &cur_hi,
                        &prev_hi,
                        p_x,
                        p_x,
                        &pred_cf,
                        q0,
                        q0_recip,
                        max_valn,
                        max_valp,
                    )
                } else {
                    0
                };
                debug_assert!(max_valp <= 2047 && (-2047..=2047).contains(&ctx_lak));
                let ctx_abs = ctx_lak.unsigned_abs();
                let ctx_len = bit_length_u32(ctx_abs);

                let clen = i32::from(mod_len.decode_ctx2_fast(
                    dec,
                    ctx_len,
                    zdst_cur,
                    excl_mask,
                    excl_sb0,
                )?);
                if clen != 0 {
                    let mut bp = clen - 2;
                    let mut ctx_res = if bp >= thrs_bp { 1i32 } else { 0i32 };
                    let ctx_abs = ctx_abs as i32;
                    let ctx_sgn = if ctx_lak == 0 {
                        0
                    } else if ctx_lak > 0 {
                        1
                    } else {
                        2
                    };

                    while bp >= thrs_bp {
                        let bt = mod_top.decode_ctx3(
                            dec,
                            ctx_abs >> (thrs_bp as u32),
                            ctx_res,
                            clen - thrs_bp,
                        )?;
                        ctx_res = (ctx_res << 1) | i32::from(bt);
                        bp -= 1;
                    }
                    let mut absv = if ctx_res == 0 { 1i32 } else { ctx_res };
                    while bp >= 0 {
                        let bt = mod_res.decode_ctx(dec, zdst_cur, bp)?;
                        absv = (absv << 1) | i32::from(bt);
                        bp -= 1;
                    }
                    let sgn = mod_sgn.decode_ctx(dec, ctx_sgn)?;
                    b0_row[p_x] = if sgn == 0 { absv as i16 } else { -(absv as i16) };
                    let rem_z = z_u8 - 1;
                    zdst_row[p_x] = rem_z;
                    if rem_z == 0 {
                        *dir_rem -= 1;
                    }
                }
                p_x += 1;
            }
            dpos += row_w;
            p_y += 1;
        }

        mod_len.flush_model();
        mod_res.flush_model();
        mod_top.flush_model();
        mod_sgn.flush_model();
    }

    Ok(())
}

fn pjg_encode_dc(
    geom: &ImageGeometry,
    coeffs: &CoeffStorage,
    settings: &CodecSettings,
    enc: &mut ArithmeticEncoder,
    cmp: usize,
) -> Result<(), CodecError> {
    let segm_cnt = i32::from(settings.segm_cnt[cmp]);
    let segm_tab = &SEGM_TABLES[usize::from(settings.segm_cnt[cmp] - 1)];

    let max_val = geom.max_v(cmp, 0);
    let max_len = bitlen_1024p(max_val);

    let dc_syms = (max_len + 1) as usize;

    let mut mod_len = FlatModelS2::new(max_len + 1, segm_cnt.max(max_len + 1), 255)?;
    let mut mod_res = FlatModelB2::new(segm_cnt as usize, 255)?;
    let mut mod_sgn = FlatModelB0::new(255)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;

    let row_cap = w.max(1);
    let mut prev2: Vec<u16> = try_zeroed_vec(row_cap)?;
    let mut prev1: Vec<u16> = try_zeroed_vec(row_cap)?;
    let mut curr: Vec<u16> = try_zeroed_vec(row_cap)?;
    let (mut p2_dirty, mut p1_dirty, mut curr_dirty) = (false, false, false);
    let dc_band = coeffs.band(cmp, 0, bc);
    let zdstls = &coeffs.zdstdata[cmp][..bc];

    let mut dpos = 0usize;
    let mut p_y = 0usize;
    while dpos < bc {
        let row_w = w.min(bc - dpos);
        if row_w == 0 {
            break;
        }
        let dc_row = &dc_band[dpos..dpos + row_w];
        let zdst_row = &zdstls[dpos..dpos + row_w];
        let interior_row = p_y >= 2;
        for p_x in 0..row_w {
            let snum = i32::from(segm_tab[usize::from(zdst_row[p_x] & 63)]);
            let ctx_len = if interior_row && p_x >= 2 && p_x + 1 < w {
                bitlen_1024_u32(pjg_aavrg_interior(&prev2, &prev1, &curr, p_x))
            } else {
                let r_x = w - (p_x + 1);
                bitlen_1024p(pjg_aavrg_row(&prev2, &prev1, &curr, p_y, p_x, r_x))
            };

            let cval = dc_row[p_x];
            if cval == 0 {
                mod_len.encode_ctx2_fast(enc, ctx_len, snum, 0, dc_syms, 0)?;
            } else {
                let absv = abs_val_i16(cval);
                let clen = bitlen_1024_u32(absv as u32);
                let sgn = u8::from(cval <= 0);
                mod_len.encode_ctx2_fast(enc, ctx_len, snum, 0, dc_syms, clen)?;
                for bp in (0..=(clen - 2)).rev() {
                    let bt = bit_n_i32(absv, bp as u32);
                    mod_res.encode_ctx(enc, snum, bp, bt)?;
                }
                mod_sgn.encode(enc, sgn)?;
                curr[p_x] = absv as u16;
                curr_dirty = true;
            }
        }
        dpos += row_w;
        p_y += 1;
        if dpos < bc {
            std::mem::swap(&mut prev2, &mut prev1);
            std::mem::swap(&mut prev1, &mut curr);
            (p2_dirty, p1_dirty, curr_dirty) = (p1_dirty, curr_dirty, p2_dirty);
            if curr_dirty {
                curr.fill(0);
                curr_dirty = false;
            }
        }
    }

    Ok(())
}

fn pjg_decode_dc(
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    settings: &CodecSettings,
    dec: &mut ArithmeticDecoder<'_>,
    cmp: usize,
) -> Result<(), CodecError> {
    let segm_cnt = i32::from(settings.segm_cnt[cmp]);
    let segm_tab = &SEGM_TABLES[usize::from(settings.segm_cnt[cmp] - 1)];

    let max_val = geom.max_v(cmp, 0);
    let max_len = bitlen_1024p(max_val);

    let dc_syms = (max_len + 1) as usize;

    let mut mod_len = FlatModelS2::new(max_len + 1, segm_cnt.max(max_len + 1), 255)?;
    let mut mod_res = FlatModelB2::new(segm_cnt as usize, 255)?;
    let mut mod_sgn = FlatModelB0::new(255)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;

    let row_cap = w.max(1);
    let mut prev2: Vec<u16> = try_zeroed_vec(row_cap)?;
    let mut prev1: Vec<u16> = try_zeroed_vec(row_cap)?;
    let mut curr: Vec<u16> = try_zeroed_vec(row_cap)?;
    let (mut p2_dirty, mut p1_dirty, mut curr_dirty) = (false, false, false);
    let dc_band = &mut coeffs.colldata[cmp][..bc];
    let zdstls = &coeffs.zdstdata[cmp][..bc];

    let mut dpos = 0usize;
    let mut p_y = 0usize;
    while dpos < bc {
        let row_w = w.min(bc - dpos);
        if row_w == 0 {
            break;
        }
        let dc_row = &mut dc_band[dpos..dpos + row_w];
        let zdst_row = &zdstls[dpos..dpos + row_w];
        let interior_row = p_y >= 2;
        for p_x in 0..row_w {
            let snum = i32::from(segm_tab[usize::from(zdst_row[p_x] & 63)]);
            let ctx_len = if interior_row && p_x >= 2 && p_x + 1 < w {
                bitlen_1024_u32(pjg_aavrg_interior(&prev2, &prev1, &curr, p_x))
            } else {
                let r_x = w - (p_x + 1);
                bitlen_1024p(pjg_aavrg_row(&prev2, &prev1, &curr, p_y, p_x, r_x))
            };

            let clen = i32::from(mod_len.decode_ctx2_fast(dec, ctx_len, snum, 0, dc_syms)?);
            if clen != 0 {
                let mut absv = 1i32;
                for bp in (0..=(clen - 2)).rev() {
                    let bt = mod_res.decode_ctx(dec, snum, bp)?;
                    absv = (absv << 1) | i32::from(bt);
                }
                let sgn = mod_sgn.decode(dec)?;
                dc_row[p_x] = if sgn == 0 { absv as i16 } else { -(absv as i16) };
                curr[p_x] = absv as u16;
                curr_dirty = true;
            }
        }
        dpos += row_w;
        p_y += 1;
        if dpos < bc {
            std::mem::swap(&mut prev2, &mut prev1);
            std::mem::swap(&mut prev1, &mut curr);
            (p2_dirty, p1_dirty, curr_dirty) = (p1_dirty, curr_dirty, p2_dirty);
            if curr_dirty {
                curr.fill(0);
                curr_dirty = false;
            }
        }
    }

    Ok(())
}

fn pjg_encode_generic(enc: &mut ArithmeticEncoder, data: &[u8]) -> Result<(), CodecError> {
    let mut model = ModelS::new(257, 256, 1, 255)?;
    for &b in data {
        model.encode(enc, i32::from(b))?;
        model.shift_context(i32::from(b))?;
    }
    model.encode(enc, 256)?;
    Ok(())
}

fn pjg_decode_generic(
    dec: &mut ArithmeticDecoder<'_>,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, CodecError> {
    let mut out = Vec::new();
    let mut model = ModelS::new(257, 256, 1, 255)?;
    loop {
        let c = model.decode(dec)?;
        if c == 256 {
            break;
        }
        if out.len() >= max_bytes {
            return Ok(None);
        }
        if out.len() == out.capacity() {
            let grow = out.capacity().max(256).min(max_bytes - out.len()).max(1);
            out.try_reserve(grow)
                .map_err(|_| CodecError::OutOfMemory)?;
        }
        out.push(c as u8);
        model.shift_context(i32::from(c))?;
    }
    Ok(Some(out))
}

#[inline(always)]
fn idct_ac_dot(bands: &[&[i16]; 7], w: &[i32; 8], dpos: usize) -> i32 {
    i32::from(bands[0][dpos]) * w[1]
        + i32::from(bands[1][dpos]) * w[2]
        + i32::from(bands[2][dpos]) * w[3]
        + i32::from(bands[3][dpos]) * w[4]
        + i32::from(bands[4][dpos]) * w[5]
        + i32::from(bands[5][dpos]) * w[6]
        + i32::from(bands[6][dpos]) * w[7]
}

#[inline(always)]
fn idct_with_dc(dc: &[i16], bands: &[&[i16]; 7], w: &[i32; 8], dpos: usize) -> i32 {
    i32::from(dc[dpos]) * w[0] + idct_ac_dot(bands, w, dpos)
}

#[inline(always)]
fn scale_dc_pred(mut pred: i32, q0: u32, recip: &RecipTable) -> i32 {
    pred = clamped_i32(-(1024 * DCT_RSC_FACTOR), 1016 * DCT_RSC_FACTOR, pred);
    if q0 == 0 {
        return 0;
    } else {
        let mag = recip.div_u32(pred.unsigned_abs(), q0) as i32;
        pred = if pred < 0 { -mag } else { mag };
    }
    dct_rescale(pred)
}

#[inline(always)]
fn wrap_dc_delta(mut val: i32, absmaxp: i32, absmaxn: i32, corr_f: i32) -> i16 {
    if val > absmaxp {
        val -= corr_f;
    } else if val < absmaxn {
        val += corr_f;
    }
    val as i16
}

#[cold]
#[inline(never)]
fn validate_coeff_layout(
    geom: &ImageGeometry,
    coeffs: &CoeffStorage,
    stage: StageId,
    require_zdst: bool,
    require_bch_and_eob: bool,
) -> Result<(), CodecError> {
    if geom.cmpc > 4 {
        return Err(CodecError::fatal(stage, "invalid component count"));
    }
    for cmp in 0..geom.cmpc {
        let ci = &geom.cmpnfo[cmp];
        let bc = ci.bc;
        let stride = coeffs.band_stride(cmp, bc);
        if stride < bc {
            return Err(CodecError::fatal(stage, "coefficient buffer size mismatch"));
        }
        let total = stride
            .checked_mul(64)
            .ok_or_else(|| CodecError::fatal(stage, "component block count overflow"))?;
        if ci.qtable_idx.is_some_and(|q| q >= 4) {
            return Err(CodecError::fatal(stage, "quantization table index out of range"));
        }
        if coeffs.colldata[cmp].len() < total
            || (require_zdst
                && (coeffs.zdstdata[cmp].len() < bc
                    || coeffs.zdstxlow[cmp].len() < bc
                    || coeffs.zdstylow[cmp].len() < bc))
            || (require_bch_and_eob
                && ((bc > 0 && (ci.bch == 0 || ci.bch > bc))
                    || coeffs.eobxhigh[cmp].len() < bc
                    || coeffs.eobyhigh[cmp].len() < bc))
        {
            return Err(CodecError::fatal(stage, "coefficient buffer size mismatch"));
        }
    }
    Ok(())
}

#[inline(never)]
fn valid_dc_cmp(
    geom: &ImageGeometry,
    coeffs: &CoeffStorage,
    cmp: usize,
) -> Option<(usize, usize, u32)> {
    let ci = &geom.cmpnfo[cmp];
    let bc = ci.bc;
    let w = ci.bch;
    if bc <= 1 || w == 0 || ci.qtable_idx.is_some_and(|q| q >= 4) {
        return None;
    }
    let stride = coeffs.band_stride(cmp, bc);
    if stride < bc {
        return None;
    }
    let total = stride.checked_mul(64)?;
    if coeffs.colldata[cmp].len() < total {
        return None;
    }
    let q0 = u32::from(geom.quant(cmp, 0));
    (q0 != 0).then_some((bc, w, q0))
}

pub fn adapt_icos(geom: &ImageGeometry, idct: &mut IdctTables) {
    let mut quant = [0u16; 64];
    for cmp in 0..geom.cmpc.min(4) {
        if geom.cmpnfo[cmp].qtable_idx.is_some_and(|q| q >= 4) {
            continue;
        }
        for ipos in 0..64 {
            let q = geom.quant(cmp, usize::from(ZIGZAG[ipos]));
            quant[ipos] = if q >= 2048 { 0 } else { q };
        }
        for k in 0..8 {
            let r0 = ICOS_IDCT_1X8_ROW0[k];
            let r7 = if (k & 1) == 0 { r0 } else { -r0 };
            let q_col = i32::from(quant[k * 8]);
            let q_row = i32::from(quant[k]);
            idct.adpt_idct_1x8_r0[cmp][k] = r0 * q_col;
            idct.adpt_idct_1x8_r7[cmp][k] = r7 * q_col;
            idct.adpt_idct_8x1_r0[cmp][k] = r0 * q_row;
            idct.adpt_idct_8x1_r7[cmp][k] = r7 * q_row;
        }
    }
}

#[cold]
#[inline(never)]
fn find_oob_err(cmp: usize, bpos: usize, band: &[i16], absmax: i32) -> CodecError {
    for &val in band {
        let v = i32::from(val);
        if v > absmax || v < -absmax {
            return CodecError::fatal(
                StageId::CheckValueRange,
                format!("value out of range error: cmp{cmp}, frq{bpos}, val {v}, max {absmax}"),
            );
        }
    }
    unreachable!()
}

#[inline(always)]
fn check_band_range(cmp: usize, bpos: usize, band: &[i16], absmax: i32) -> Result<(), CodecError> {
    if absmax <= i32::from(i16::MAX) {
        let lo = (-absmax) as i16;
        let hi = absmax as i16;
        let mut oob = false;
        for &val in band {
            oob |= (val < lo) | (val > hi);
        }
        if oob {
            return Err(find_oob_err(cmp, bpos, band, absmax));
        }
    }
    Ok(())
}

pub fn check_value_range(geom: &ImageGeometry, coeffs: &CoeffStorage) -> Result<(), CodecError> {
    validate_coeff_layout(geom, coeffs, StageId::CheckValueRange, false, false)?;
    for cmp in 0..geom.cmpc {
        let bc = geom.cmpnfo[cmp].bc;
        for bpos in 0..64 {
            check_band_range(cmp, bpos, coeffs.band(cmp, bpos, bc), geom.max_v(cmp, bpos))?;
        }
    }
    Ok(())
}

pub fn predict_dc(geom: &ImageGeometry, idct: &IdctTables, coeffs: &mut CoeffStorage) {
    let recip = recip_table();
    for cmp in 0..geom.cmpc.min(4) {
        let Some((bc, w, q0)) = valid_dc_cmp(geom, coeffs, cmp) else {
            continue;
        };
        let h = geom.cmpnfo[cmp].bcv;
        let absmaxp = geom.max_v(cmp, 0);
        let absmaxn = -absmaxp;
        let corr_f = (2 * absmaxp) + 1;

        let w8x1_0 = &idct.adpt_idct_8x1_r0[cmp];
        let w8x1_7 = &idct.adpt_idct_8x1_r7[cmp];
        let w1x8_0 = &idct.adpt_idct_1x8_r0[cmp];
        let w1x8_7 = &idct.adpt_idct_1x8_r7[cmp];

        let stride = coeffs.band_stride(cmp, bc);
        let (dc_band, ac_flat) = coeffs.split_band_and_higher(cmp, 0, bc);
        let ac = |b: usize| -> &[i16] {
            let start = (b - 1) * stride;
            &ac_flat[start..start + bc]
        };
        let row_ac = [ac(1), ac(5), ac(6), ac(14), ac(15), ac(27), ac(28)];
        let col_ac = [ac(2), ac(3), ac(9), ac(10), ac(20), ac(21), ac(35)];

        if h > 0 && w.checked_mul(h) == Some(bc) {
            for py in (1..h).rev() {
                let row_off = py * w;
                for px in (1..w).rev() {
                    let dpos = row_off + px;
                    let pa = idct_with_dc(dc_band, &row_ac, w8x1_7, dpos - 1);
                    let pb = idct_with_dc(dc_band, &col_ac, w1x8_7, dpos - w);
                    let xa = idct_ac_dot(&row_ac, w8x1_0, dpos);
                    let xb = idct_ac_dot(&col_ac, w1x8_0, dpos);
                    let pred = scale_dc_pred(((pa - xa) + (pb - xb)) * 4, q0, recip);
                    dc_band[dpos] = wrap_dc_delta(i32::from(dc_band[dpos]) - pred, absmaxp, absmaxn, corr_f);
                }
                let dpos = row_off;
                let pb = idct_with_dc(dc_band, &col_ac, w1x8_7, dpos - w);
                let xb = idct_ac_dot(&col_ac, w1x8_0, dpos);
                let pred = scale_dc_pred((pb - xb) * 8, q0, recip);
                dc_band[dpos] = wrap_dc_delta(i32::from(dc_band[dpos]) - pred, absmaxp, absmaxn, corr_f);
            }
            for dpos in (1..w).rev() {
                let pa = idct_with_dc(dc_band, &row_ac, w8x1_7, dpos - 1);
                let xa = idct_ac_dot(&row_ac, w8x1_0, dpos);
                let pred = scale_dc_pred((pa - xa) * 8, q0, recip);
                dc_band[dpos] = wrap_dc_delta(i32::from(dc_band[dpos]) - pred, absmaxp, absmaxn, corr_f);
            }
        } else {
            for dpos in (1..bc).rev() {
                let px = dpos % w;
                let py = dpos / w;
                let raw = if px > 0 && py > 0 {
                    let pa = idct_with_dc(dc_band, &row_ac, w8x1_7, dpos - 1);
                    let pb = idct_with_dc(dc_band, &col_ac, w1x8_7, dpos - w);
                    let xa = idct_ac_dot(&row_ac, w8x1_0, dpos);
                    let xb = idct_ac_dot(&col_ac, w1x8_0, dpos);
                    ((pa - xa) + (pb - xb)) * 4
                } else if px > 0 {
                    let pa = idct_with_dc(dc_band, &row_ac, w8x1_7, dpos - 1);
                    let xa = idct_ac_dot(&row_ac, w8x1_0, dpos);
                    (pa - xa) * 8
                } else {
                    let pb = idct_with_dc(dc_band, &col_ac, w1x8_7, dpos - w);
                    let xb = idct_ac_dot(&col_ac, w1x8_0, dpos);
                    (pb - xb) * 8
                };
                let pred = scale_dc_pred(raw, q0, recip);
                dc_band[dpos] = wrap_dc_delta(i32::from(dc_band[dpos]) - pred, absmaxp, absmaxn, corr_f);
            }
        }
    }
}

pub fn unpredict_dc(geom: &ImageGeometry, idct: &IdctTables, coeffs: &mut CoeffStorage) {
    let recip = recip_table();
    for cmp in 0..geom.cmpc.min(4) {
        let Some((bc, w, q0)) = valid_dc_cmp(geom, coeffs, cmp) else {
            continue;
        };
        let h = geom.cmpnfo[cmp].bcv;
        let absmaxp = geom.max_v(cmp, 0);
        let absmaxn = -absmaxp;
        let corr_f = (2 * absmaxp) + 1;

        let w8x1_0 = &idct.adpt_idct_8x1_r0[cmp];
        let w8x1_7 = &idct.adpt_idct_8x1_r7[cmp];
        let w1x8_0 = &idct.adpt_idct_1x8_r0[cmp];
        let w1x8_7 = &idct.adpt_idct_1x8_r7[cmp];

        let stride = coeffs.band_stride(cmp, bc);
        let (dc_band, ac_flat) = coeffs.split_band_and_higher(cmp, 0, bc);
        let ac = |b: usize| -> &[i16] {
            let start = (b - 1) * stride;
            &ac_flat[start..start + bc]
        };
        let row_ac = [ac(1), ac(5), ac(6), ac(14), ac(15), ac(27), ac(28)];
        let col_ac = [ac(2), ac(3), ac(9), ac(10), ac(20), ac(21), ac(35)];

        if h > 0 && w.checked_mul(h) == Some(bc) {
            for dpos in 1..w {
                let pa = idct_with_dc(dc_band, &row_ac, w8x1_7, dpos - 1);
                let xa = idct_ac_dot(&row_ac, w8x1_0, dpos);
                let pred = scale_dc_pred((pa - xa) * 8, q0, recip);
                dc_band[dpos] = wrap_dc_delta(i32::from(dc_band[dpos]) + pred, absmaxp, absmaxn, corr_f);
            }
            for py in 1..h {
                let row_off = py * w;
                let dpos = row_off;
                let pb = idct_with_dc(dc_band, &col_ac, w1x8_7, dpos - w);
                let xb = idct_ac_dot(&col_ac, w1x8_0, dpos);
                let pred = scale_dc_pred((pb - xb) * 8, q0, recip);
                dc_band[dpos] = wrap_dc_delta(i32::from(dc_band[dpos]) + pred, absmaxp, absmaxn, corr_f);

                for px in 1..w {
                    let dpos = row_off + px;
                    let pa = idct_with_dc(dc_band, &row_ac, w8x1_7, dpos - 1);
                    let pb = idct_with_dc(dc_band, &col_ac, w1x8_7, dpos - w);
                    let xa = idct_ac_dot(&row_ac, w8x1_0, dpos);
                    let xb = idct_ac_dot(&col_ac, w1x8_0, dpos);
                    let pred = scale_dc_pred(((pa - xa) + (pb - xb)) * 4, q0, recip);
                    dc_band[dpos] = wrap_dc_delta(i32::from(dc_band[dpos]) + pred, absmaxp, absmaxn, corr_f);
                }
            }
        } else {
            for dpos in 1..bc {
                let px = dpos % w;
                let py = dpos / w;
                let raw = if px > 0 && py > 0 {
                    let pa = idct_with_dc(dc_band, &row_ac, w8x1_7, dpos - 1);
                    let pb = idct_with_dc(dc_band, &col_ac, w1x8_7, dpos - w);
                    let xa = idct_ac_dot(&row_ac, w8x1_0, dpos);
                    let xb = idct_ac_dot(&col_ac, w1x8_0, dpos);
                    ((pa - xa) + (pb - xb)) * 4
                } else if px > 0 {
                    let pa = idct_with_dc(dc_band, &row_ac, w8x1_7, dpos - 1);
                    let xa = idct_ac_dot(&row_ac, w8x1_0, dpos);
                    (pa - xa) * 8
                } else {
                    let pb = idct_with_dc(dc_band, &col_ac, w1x8_7, dpos - w);
                    let xb = idct_ac_dot(&col_ac, w1x8_0, dpos);
                    (pb - xb) * 8
                };
                let pred = scale_dc_pred(raw, q0, recip);
                dc_band[dpos] = wrap_dc_delta(i32::from(dc_band[dpos]) + pred, absmaxp, absmaxn, corr_f);
            }
        }
    }
}

pub fn calc_zdst_lists(geom: &ImageGeometry, coeffs: &mut CoeffStorage) {
    if geom.cmpc > 4 {
        return;
    }
    for cmp in 0..geom.cmpc {
        let bc = geom.cmpnfo[cmp].bc;
        let stride = coeffs.band_stride(cmp, bc);
        if stride < bc {
            return;
        }
        let Some(total) = stride.checked_mul(64) else {
            return;
        };
        if coeffs.colldata[cmp].len() < total
            || coeffs.zdstdata[cmp].len() < bc
            || coeffs.zdstxlow[cmp].len() < bc
            || coeffs.zdstylow[cmp].len() < bc
        {
            return;
        }
        coeffs.zdstdata[cmp][..bc].fill(0);
        coeffs.zdstxlow[cmp][..bc].fill(0);
        coeffs.zdstylow[cmp][..bc].fill(0);

        for bpos in 1..64 {
            let b_x = UNZIGZAG[bpos] % 8;
            let b_y = UNZIGZAG[bpos] / 8;
            let start = bpos * stride;
            let band = &coeffs.colldata[cmp][start..start + bc];
            let dst = if b_x == 0 {
                &mut coeffs.zdstylow[cmp][..bc]
            } else if b_y == 0 {
                &mut coeffs.zdstxlow[cmp][..bc]
            } else {
                &mut coeffs.zdstdata[cmp][..bc]
            };
            let mut nonzero_cnt = 0u32;
            for (d, &v) in dst.iter_mut().zip(band.iter()) {
                let nz = u8::from(v != 0);
                *d += nz;
                nonzero_cnt += u32::from(nz);
            }
            coeffs.zdist[cmp][bpos] = (bc as u32) - nonzero_cnt;
        }
    }
    coeffs.zdist_valid = true;
}

pub fn check_range_and_build_zdst(
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
) -> Result<(), CodecError> {
    validate_coeff_layout(geom, coeffs, StageId::CheckValueRange, true, false)?;
    for cmp in 0..geom.cmpc {
        let bc = geom.cmpnfo[cmp].bc;
        let stride = coeffs.band_stride(cmp, bc);
        check_band_range(cmp, 0, coeffs.band(cmp, 0, bc), geom.max_v(cmp, 0))?;

        coeffs.zdstdata[cmp][..bc].fill(0);
        coeffs.zdstxlow[cmp][..bc].fill(0);
        coeffs.zdstylow[cmp][..bc].fill(0);

        for bpos in 1..64 {
            let absmax = geom.max_v(cmp, bpos);
            let b_x = UNZIGZAG[bpos] % 8;
            let b_y = UNZIGZAG[bpos] / 8;
            let dst = if b_x == 0 {
                &mut coeffs.zdstylow[cmp][..bc]
            } else if b_y == 0 {
                &mut coeffs.zdstxlow[cmp][..bc]
            } else {
                &mut coeffs.zdstdata[cmp][..bc]
            };
            let start = bpos * stride;
            let band = &coeffs.colldata[cmp][start..start + bc];

            let mut oob = false;
            let mut nonzero_cnt = 0u32;
            if absmax <= i32::from(i16::MAX) {
                let lo = (-absmax) as i16;
                let hi = absmax as i16;
                for (d, &v) in dst.iter_mut().zip(band.iter()) {
                    oob |= (v < lo) | (v > hi);
                    let nz = u8::from(v != 0);
                    *d += nz;
                    nonzero_cnt += u32::from(nz);
                }
            } else {
                for (d, &v) in dst.iter_mut().zip(band.iter()) {
                    let nz = u8::from(v != 0);
                    *d += nz;
                    nonzero_cnt += u32::from(nz);
                }
            }
            if oob {
                return Err(find_oob_err(cmp, bpos, band, absmax));
            }
            coeffs.zdist[cmp][bpos] = (bc as u32) - nonzero_cnt;
        }
    }
    coeffs.zdist_valid = true;
    Ok(())
}

pub fn pack_pjg(
    bufs: &mut JpegBuffers,
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    settings: &CodecSettings,
    out: &mut Vec<u8>,
) -> Result<(), CodecError> {
    let stage = StageId::PackPjg;
    settings.validate(stage)?;
    pack_pjg_inner(bufs, geom, coeffs, settings, out, stage)
        .map_err(|e| e.with_stage_if_none(stage))
}

fn pack_pjg_inner(
    bufs: &mut JpegBuffers,
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    settings: &CodecSettings,
    out: &mut Vec<u8>,
    stage: StageId,
) -> Result<(), CodecError> {
    validate_coeff_layout(geom, coeffs, stage, true, true)?;
    if settings.disc_meta {
        jpg_rebuild_header_with_stage(&mut bufs.hdrdata, stage)?;
    }

    if bufs.hdrdata.len() > K_MAX_GENERIC_STREAM_BYTES
        || bufs.grbgdata.len() > K_MAX_GENERIC_STREAM_BYTES
        || bufs.scnc > K_MAX_RST_ERR_BYTES
    {
        return Err(CodecError::fatal(
            stage,
            "header or trailing data exceeds maximum supported size",
        ));
    }

    let mut opt_hdr = Vec::new();
    opt_hdr
        .try_reserve_exact(bufs.hdrdata.len())
        .map_err(|_| CodecError::OutOfMemory)?;
    opt_hdr.extend_from_slice(&bufs.hdrdata);
    pjg_optimize_header(&mut opt_hdr, stage)?;

    if bufs.padbit == -1 {
        bufs.padbit = 1;
    } else if bufs.padbit != 0 && bufs.padbit != 1 {
        return Err(CodecError::fatal(StageId::PackPjg, "invalid padbit value"));
    }

    let mut prefix = Vec::new();
    prefix
        .try_reserve(12)
        .map_err(|_| CodecError::OutOfMemory)?;
    prefix.extend_from_slice(&PJG_MAGIC);
    if !settings.auto_set {
        prefix.push(0x00);
        prefix.extend_from_slice(&settings.nois_trs);
        prefix.extend_from_slice(&settings.segm_cnt);
    }
    prefix.push(APP_VERSION);

    let mut encoder = ArithmeticEncoder::with_buffer(prefix);

    pjg_encode_generic(&mut encoder, &opt_hdr)?;
    encode_equiprobable_bit(&mut encoder, bufs.padbit as u8)?;
    encode_equiprobable_bit(&mut encoder, u8::from(bufs.has_rst_err))?;
    if bufs.has_rst_err {
        if bufs.rst_err.len() < bufs.scnc {
            bufs.rst_err
                .try_reserve(bufs.scnc - bufs.rst_err.len())
                .map_err(|_| CodecError::OutOfMemory)?;
            bufs.rst_err.resize(bufs.scnc, 0);
        }
        pjg_encode_generic(&mut encoder, &bufs.rst_err[..bufs.scnc])?;
    }

    for cmp in 0..geom.cmpc {
        pjg_encode_zstscan(geom, coeffs, &mut encoder, cmp)?;
        pjg_encode_zdst_high(geom, coeffs, &mut encoder, cmp)?;
        pjg_encode_ac_high(geom, coeffs, settings, &mut encoder, cmp)?;
        pjg_encode_zdst_low(geom, coeffs, &mut encoder, cmp)?;
        pjg_encode_ac_low(geom, coeffs, settings, &mut encoder, cmp)?;
        pjg_encode_dc(geom, coeffs, settings, &mut encoder, cmp)?;
    }

    encode_equiprobable_bit(&mut encoder, u8::from(!bufs.grbgdata.is_empty()))?;
    if !bufs.grbgdata.is_empty() {
        pjg_encode_generic(&mut encoder, &bufs.grbgdata)?;
    }

    *out = encoder.finalize()?;
    Ok(())
}

pub fn unpack_pjg(
    reader: &mut ByteReader<'_>,
    bufs: &mut JpegBuffers,
    geom: &mut ImageGeometry,
    scan: &mut ScanParams,
    coeffs: &mut CoeffStorage,
    settings: &mut CodecSettings,
    warnings: &mut WarningState,
) -> Result<(), CodecError> {
    let stage = StageId::UnpackPjg;
    unpack_pjg_inner(reader, bufs, geom, scan, coeffs, settings, warnings, stage)
        .map_err(|e| e.with_stage_if_none(stage))
}

#[allow(clippy::too_many_arguments)]
fn unpack_pjg_inner(
    reader: &mut ByteReader<'_>,
    bufs: &mut JpegBuffers,
    geom: &mut ImageGeometry,
    scan: &mut ScanParams,
    coeffs: &mut CoeffStorage,
    settings: &mut CodecSettings,
    warnings: &mut WarningState,
    stage: StageId,
) -> Result<(), CodecError> {
    let mut seen_custom = false;
    settings.auto_set = true;

    loop {
        let Some(hcode) = reader.read_byte() else {
            return Err(CodecError::fatal(
                stage,
                "unexpected end of data encountered",
            ));
        };
        if hcode == 0x00 {
            if seen_custom {
                return Err(CodecError::fatal(
                    stage,
                    "duplicate custom settings in header",
                ));
            }
            seen_custom = true;
            let Some(custom) = reader.read_exact_slice(8) else {
                return Err(CodecError::fatal(
                    stage,
                    "unexpected end of data encountered",
                ));
            };
            settings.nois_trs.copy_from_slice(&custom[0..4]);
            settings.segm_cnt.copy_from_slice(&custom[4..8]);
            for cmp in 0..4 {
                if settings.nois_trs[cmp] > 10
                    || settings.segm_cnt[cmp] < 1
                    || settings.segm_cnt[cmp] > 49
                {
                    return Err(CodecError::fatal(
                        stage,
                        "invalid compression settings in header",
                    ));
                }
            }
            settings.auto_set = false;
        } else if hcode >= 0x14 {
            if hcode != APP_VERSION {
                return Err(CodecError::fatal(
                    stage,
                    format!(
                        "incompatible file, use {APP_NAME} v{}.{}",
                        hcode / 10,
                        hcode % 10
                    ),
                ));
            }
            break;
        } else {
            return Err(CodecError::fatal(
                stage,
                format!("unknown header code, use newer version of {APP_NAME}"),
            ));
        }
    }

    let in_bytes = reader.total_len();
    let max_generic = if in_bytes <= (K_MAX_GENERIC_STREAM_BYTES / K_MAX_GENERIC_EXPANSION_PER_BYTE)
    {
        (in_bytes * K_MAX_GENERIC_EXPANSION_PER_BYTE).clamp(4096, K_MAX_GENERIC_STREAM_BYTES)
    } else {
        K_MAX_GENERIC_STREAM_BYTES
    };

    let mut decoder = ArithmeticDecoder::new(reader.remaining())?;

    let Some(hdrdata) = pjg_decode_generic(&mut decoder, max_generic)? else {
        return Err(CodecError::fatal(stage, "corrupted or oversized header data"));
    };
    bufs.hdrdata = hdrdata;

    bufs.padbit = decode_equiprobable_bit(&mut decoder)? as i8;
    let has_rst_err_bit = decode_equiprobable_bit(&mut decoder)?;
    bufs.has_rst_err = has_rst_err_bit == 1;
    if bufs.has_rst_err {
        let Some(rst_err) = pjg_decode_generic(&mut decoder, K_MAX_RST_ERR_BYTES)? else {
            return Err(CodecError::fatal(stage, "corrupted restart error data"));
        };
        bufs.rst_err = rst_err;
    } else {
        bufs.rst_err.clear();
    }

    pjg_unoptimize_header(&mut bufs.hdrdata, stage)?;
    if settings.disc_meta {
        let mut hpos = 0usize;
        while hpos < bufs.hdrdata.len() {
            let (seg_type, len) = read_header_segment(&bufs.hdrdata, hpos)
                .map_err(|e| e.with_stage_if_none(stage))?;
            if !matches!(seg_type, 0xDA | 0xC4 | 0xDB | 0xC0 | 0xC1 | 0xC2 | 0xDD) {
                crate::jpeg_codec::jpg_parse_jfif(
                    geom,
                    scan,
                    None,
                    warnings,
                    &bufs.hdrdata[hpos..hpos + len],
                    true,
                    stage,
                )?;
            }
            hpos += len;
        }
        jpg_rebuild_header_with_stage(&mut bufs.hdrdata, stage)?;
    }
    jpg_setup_imginfo_with_alloc(
        &bufs.hdrdata,
        0,
        reader.total_len(),
        geom,
        scan,
        coeffs,
        settings,
        warnings,
        true,
        stage,
        false,
    )?;

    let res = unpack_pjg_body(
        geom,
        coeffs,
        settings,
        bufs,
        &mut decoder,
        max_generic,
        stage,
    );
    if res.is_err() {
        clear_coeffs(coeffs);
    }
    res
}

fn unpack_pjg_body(
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    settings: &CodecSettings,
    bufs: &mut JpegBuffers,
    decoder: &mut ArithmeticDecoder<'_>,
    max_generic: usize,
    stage: StageId,
) -> Result<(), CodecError> {
    for cmp in 0..geom.cmpc {
        let bc = geom.cmpnfo[cmp].bc;
        pjg_decode_zstscan(coeffs, decoder, cmp, stage)?;
        coeffs.zdstdata[cmp] = try_zeroed_vec(bc)?;
        pjg_decode_zdst_high(geom, coeffs, decoder, cmp)?;
        let stride = compute_band_stride(bc);
        let total = stride.checked_mul(64).ok_or(CodecError::OutOfMemory)?;
        coeffs.band_stride[cmp] = stride;
        coeffs.colldata[cmp] = try_zeroed_vec(total)?;
        coeffs.eobxhigh[cmp] = try_zeroed_vec(bc)?;
        coeffs.eobyhigh[cmp] = try_zeroed_vec(bc)?;
        pjg_decode_ac_high(geom, coeffs, settings, decoder, cmp)?;
        coeffs.zdstxlow[cmp] = try_zeroed_vec(bc)?;
        coeffs.zdstylow[cmp] = try_zeroed_vec(bc)?;
        pjg_decode_zdst_low(geom, coeffs, decoder, cmp)?;
        pjg_decode_ac_low(geom, coeffs, settings, decoder, cmp)?;
        pjg_decode_dc(geom, coeffs, settings, decoder, cmp)?;
    }

    let has_grbg = decode_equiprobable_bit(decoder)?;
    if has_grbg == 0 {
        bufs.grbgdata.clear();
    } else {
        let Some(grbg) = pjg_decode_generic(decoder, max_generic)? else {
            return Err(CodecError::fatal(
                stage,
                "corrupted or oversized trailing data",
            ));
        };
        bufs.grbgdata = grbg;
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn clear_coeffs(coeffs: &mut CoeffStorage) {
    *coeffs = CoeffStorage::default();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{convert, CodecOptions, ErrorTolerance};

    fn build_crafted_pjg(hdrdata: &[u8], padbit: u8, rst_err: Option<&[u8]>) -> Vec<u8> {
        let mut enc = ArithmeticEncoder::new();
        pjg_encode_generic(&mut enc, hdrdata).unwrap();
        encode_equiprobable_bit(&mut enc, padbit).unwrap();
        encode_equiprobable_bit(&mut enc, u8::from(rst_err.is_some())).unwrap();
        if let Some(re) = rst_err {
            pjg_encode_generic(&mut enc, re).unwrap();
        }
        let body = enc.finalize().unwrap();
        let mut pjg = Vec::with_capacity(3 + body.len());
        pjg.extend_from_slice(b"JS\x19");
        pjg.extend_from_slice(&body);
        pjg
    }

    fn minimal_valid_pjg_header() -> Vec<u8> {
        let mut hdr = Vec::new();
        // DQT id=0, prec=0; delta-encoded [0x10; 64] => [0x10, 0x00 * 63]
        hdr.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00, 0x10]);
        hdr.extend(std::iter::repeat_n(0x00u8, 63));
        // SOF0 8x8 1 component
        hdr.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        ]);
        // Minimal DHTs (DC 0 and AC 0)
        for tc_th in [0x00u8, 0x10] {
            hdr.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, tc_th, 1]);
            hdr.extend(std::iter::repeat_n(0x00u8, 15));
            hdr.push(0x00);
        }
        // SOS
        hdr.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
        hdr
    }

    fn assert_all_modes_reject(pjg: &[u8]) {
        let modes = [
            CodecOptions::default(),
            CodecOptions {
                error_tolerance: ErrorTolerance::Permissive,
                ..CodecOptions::default()
            },
            CodecOptions {
                discard_meta: true,
                ..CodecOptions::default()
            },
            CodecOptions {
                discard_meta: true,
                error_tolerance: ErrorTolerance::Permissive,
                ..CodecOptions::default()
            },
        ];
        for opts in &modes {
            assert!(convert(pjg, opts).is_err(), "expected error for {opts:?}");
        }
    }

    #[test]
    fn pjg_crafted_adversarial_bombs_reject_cleanly() {
        // 1. 65535x65535 SOF0 4-cmp H=4,V=4 OOM/dimension bomb inside valid arithmetic header
        let mut hdr_oom = Vec::new();
        hdr_oom.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00, 0x10]);
        hdr_oom.extend(std::iter::repeat_n(0x00u8, 63));
        hdr_oom.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x14, 0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0x04, 0x01, 0x44, 0x00, 0x02,
            0x44, 0x00, 0x03, 0x44, 0x00, 0x04, 0x44, 0x00,
        ]);
        hdr_oom.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
        let pjg_oom = build_crafted_pjg(&hdr_oom, 0, None);
        assert_all_modes_reject(&pjg_oom);

        // 2. Highly compressible 200k zero hdrdata expands ~1000x yet still rejects cleanly
        let hdr_bomb = vec![0x00u8; 200_000];
        let pjg_hdr_bomb = build_crafted_pjg(&hdr_bomb, 0, None);
        assert!(pjg_hdr_bomb.len() < 512, "got {} bytes", pjg_hdr_bomb.len());
        assert_all_modes_reject(&pjg_hdr_bomb);

        // 3. rst_err expansion bomb exceeding K_MAX_RST_ERR_BYTES (65_536)
        let valid_hdr = minimal_valid_pjg_header();
        let rst_bomb = vec![0x00u8; K_MAX_RST_ERR_BYTES + 1024];
        let pjg_rst_bomb = build_crafted_pjg(&valid_hdr, 1, Some(&rst_bomb));
        assert_all_modes_reject(&pjg_rst_bomb);

        // 4. Corrupt DHT unoptimize patterns: bad std_tbl index >= 4 and truncated std_tbl slice
        let mut hdr_bad_idx = vec![0xFF, 0xC4, 0x00, 0x15, 0x00, 0x05, 0x04];
        hdr_bad_idx.extend(std::iter::repeat_n(0x00u8, 16));
        assert_all_modes_reject(&build_crafted_pjg(&hdr_bad_idx, 0, None));

        let mut hdr_trunc_std = vec![0xFF, 0xC4, 0x00, 0x16, 0x00, 0x05, 0x00];
        hdr_trunc_std.extend(std::iter::repeat_n(0x00u8, 17));
        assert_all_modes_reject(&build_crafted_pjg(&hdr_trunc_std, 0, None));

        let hdr_short_dht = vec![0xFF, 0xC4, 0x00, 0x05, 0x00, 0x05, 0x00];
        assert_all_modes_reject(&build_crafted_pjg(&hdr_short_dht, 0, None));
    }

    #[test]
    fn pa5_internal_preconditions_and_mid_stream_cleanup() {
        use crate::context::CodecContext;

        // 1. pack_pjg rejects cmpc > 4, empty colldata, and bch == 0 with bc > 0
        let mut ctx = CodecContext::new(&CodecOptions::default());
        ctx.geom.cmpc = 5;
        let mut out = Vec::new();
        assert!(pack_pjg(&mut ctx.bufs, &ctx.geom, &mut ctx.coeffs, &ctx.settings, &mut out).is_err());

        ctx.geom.cmpc = 1;
        ctx.geom.cmpnfo[0].bc = 1;
        ctx.geom.cmpnfo[0].bch = 1;
        ctx.geom.cmpnfo[0].qtable_idx = Some(0);
        ctx.geom.qtables[0] = [16; 64];
        ctx.coeffs.zdstdata[0] = vec![0; 1];
        assert!(pack_pjg(&mut ctx.bufs, &ctx.geom, &mut ctx.coeffs, &ctx.settings, &mut out).is_err());

        ctx.geom.cmpnfo[0].bc = 2;
        ctx.geom.cmpnfo[0].bch = 0;
        ctx.coeffs.colldata[0] = vec![0; 128];
        ctx.coeffs.zdstdata[0] = vec![0; 2];
        ctx.coeffs.zdstxlow[0] = vec![0; 2];
        ctx.coeffs.zdstylow[0] = vec![0; 2];
        ctx.coeffs.eobxhigh[0] = vec![0; 2];
        ctx.coeffs.eobyhigh[0] = vec![0; 2];
        assert!(pack_pjg(&mut ctx.bufs, &ctx.geom, &mut ctx.coeffs, &ctx.settings, &mut out).is_err());
        assert_eq!(get_context_nnb(1, 0), (None, None));

        // 2. predict_dc / unpredict_dc / adapt_icos / calc_zdst_lists / check_value_range guard bad ctx
        let mut bad = CodecContext::new(&CodecOptions::default());
        bad.geom.cmpc = 1;
        bad.geom.cmpnfo[0].bc = 2;
        bad.geom.cmpnfo[0].bch = 2;
        bad.geom.cmpnfo[0].bcv = 1;
        bad.geom.cmpnfo[0].qtable_idx = Some(0);
        bad.geom.qtables[0] = [0; 64];
        bad.coeffs.colldata[0] = vec![0; 128];
        adapt_icos(&bad.geom, &mut bad.idct);
        predict_dc(&bad.geom, &bad.idct, &mut bad.coeffs);
        unpredict_dc(&bad.geom, &bad.idct, &mut bad.coeffs);

        bad.geom.qtables[0] = [16; 64];
        bad.coeffs.colldata[0] = vec![0; 64];
        predict_dc(&bad.geom, &bad.idct, &mut bad.coeffs);
        unpredict_dc(&bad.geom, &bad.idct, &mut bad.coeffs);
        calc_zdst_lists(&bad.geom, &mut bad.coeffs);
        assert!(check_value_range(&bad.geom, &bad.coeffs).is_err());

        bad.geom.cmpc = 5;
        adapt_icos(&bad.geom, &mut bad.idct);
        predict_dc(&bad.geom, &bad.idct, &mut bad.coeffs);
        unpredict_dc(&bad.geom, &bad.idct, &mut bad.coeffs);
        calc_zdst_lists(&bad.geom, &mut bad.coeffs);
        assert!(check_value_range(&bad.geom, &bad.coeffs).is_err());

        // 3. unpack_pjg releases earlier-component lazy vecs on mid-stream error
        let mut hdr_2c = Vec::new();
        hdr_2c.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00, 0x10]);
        hdr_2c.extend(std::iter::repeat_n(0x00u8, 63));
        hdr_2c.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x0E, 0x08, 0x00, 0x08, 0x00, 0x08, 0x02, 0x01, 0x11, 0x00, 0x02,
            0x11, 0x00,
        ]);
        for tc_th in [0x00u8, 0x10] {
            hdr_2c.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, tc_th, 1]);
            hdr_2c.extend(std::iter::repeat_n(0x00u8, 15));
            hdr_2c.push(0x00);
        }
        hdr_2c.extend_from_slice(&[
            0xFF, 0xDA, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x02, 0x00, 0x00, 0x3F, 0x00,
        ]);
        let mut g_geom = ImageGeometry::default();
        let mut g_scan = ScanParams::default();
        let mut g_coeffs = CoeffStorage::default();
        let mut g_set = CodecSettings::from(&CodecOptions::default());
        let mut g_warn = WarningState::default();
        let mut hdr_raw = hdr_2c.clone();
        pjg_unoptimize_header(&mut hdr_raw, StageId::UnpackPjg).unwrap();
        jpg_setup_imginfo_with_alloc(
            &hdr_raw,
            0,
            1024,
            &mut g_geom,
            &mut g_scan,
            &mut g_coeffs,
            &mut g_set,
            &mut g_warn,
            true,
            StageId::UnpackPjg,
            true,
        )
        .unwrap();
        let mut enc3 = ArithmeticEncoder::new();
        pjg_encode_generic(&mut enc3, &hdr_2c).unwrap();
        encode_equiprobable_bit(&mut enc3, 1).unwrap();
        encode_equiprobable_bit(&mut enc3, 0).unwrap();
        for cmp in 0..2 {
            pjg_encode_zstscan(&g_geom, &mut g_coeffs, &mut enc3, cmp).unwrap();
            pjg_encode_zdst_high(&g_geom, &g_coeffs, &mut enc3, cmp).unwrap();
            pjg_encode_ac_high(&g_geom, &mut g_coeffs, &g_set, &mut enc3, cmp).unwrap();
            pjg_encode_zdst_low(&g_geom, &g_coeffs, &mut enc3, cmp).unwrap();
            pjg_encode_ac_low(&g_geom, &mut g_coeffs, &g_set, &mut enc3, cmp).unwrap();
            pjg_encode_dc(&g_geom, &g_coeffs, &g_set, &mut enc3, cmp).unwrap();
        }
        encode_equiprobable_bit(&mut enc3, 1).unwrap(); // has_grbg = 1 with no stop symbol (256)
        let mut pjg_fail = b"JS\x19".to_vec();
        pjg_fail.extend_from_slice(&enc3.finalize().unwrap());
        let mut reader3 = ByteReader::new(&pjg_fail[2..]);
        let mut uctx3 = CodecContext::new(&CodecOptions::default());
        let mut warnings3 = WarningState::default();
        assert!(unpack_pjg(
            &mut reader3,
            &mut uctx3.bufs,
            &mut uctx3.geom,
            &mut uctx3.scan,
            &mut uctx3.coeffs,
            &mut uctx3.settings,
            &mut warnings3
        )
        .is_err());
        assert!(uctx3.coeffs.colldata[0].is_empty());
        assert!(uctx3.coeffs.colldata[1].is_empty());
        assert!(uctx3.coeffs.zdstdata[0].is_empty());
        assert!(!uctx3.coeffs.zdist_valid);
    }
}
