use crate::aricoder::{
    decode_equiprobable_bit, encode_equiprobable_bit, ArithmeticDecoder, ArithmeticEncoder, ModelB,
    ModelS,
};
use crate::bitops::ByteReader;
use crate::context::{
    read_header_segment, try_zeroed_vec, CodecSettings, CoeffStorage, IdctTables, ImageGeometry,
    JpegBuffers, ScanParams, APP_NAME, APP_VERSION, PJG_MAGIC,
};
use crate::error::{CodecError, StageId, WarningState};
use crate::jpeg_codec::{jpg_parse_dht_counts, jpg_rebuild_header, jpg_setup_imginfo};
use crate::math::{
    abs_val_i16, abs_val_i32, bit_n_i32, bitlen_1024p, bitlen_2048n, clamped_i32, dct_rescale,
    lbits_u8,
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
    if pos == 0 {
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
fn pjg_aavrg_context(
    abs_store: &[u16],
    w: usize,
    pos: usize,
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
        let row_m1 = pos - w;
        let ctx_avr = u32::from(abs_store[pos - 2 * w]) * W0
            + u32::from(abs_store[row_m1 - 1]) * W1
            + u32::from(abs_store[row_m1]) * W2
            + u32::from(abs_store[row_m1 + 1]) * W3
            + u32::from(abs_store[pos - 2]) * W4
            + u32::from(abs_store[pos - 1]) * W5;
        return ((ctx_avr + (ABS_CTX_WEIGHT_SUM / 2)) / ABS_CTX_WEIGHT_SUM) as i32;
    }

    let mut ctx_avr = 0u32;
    let mut w_ctx = 0u32;

    if p_y >= 2 {
        let row_m1 = pos - w;
        ctx_avr += u32::from(abs_store[pos - 2 * w]) * W0;
        w_ctx += W0;
        ctx_avr += u32::from(abs_store[row_m1]) * W2;
        w_ctx += W2;
        if p_x >= 2 {
            ctx_avr += u32::from(abs_store[row_m1 - 1]) * W1;
            w_ctx += W1;
            ctx_avr += u32::from(abs_store[pos - 2]) * W4;
            w_ctx += W4;
            ctx_avr += u32::from(abs_store[pos - 1]) * W5;
            w_ctx += W5;
        } else if p_x == 1 {
            ctx_avr += u32::from(abs_store[row_m1 - 1]) * W1;
            w_ctx += W1;
            ctx_avr += u32::from(abs_store[pos - 1]) * W5;
            w_ctx += W5;
        }
        if r_x >= 1 {
            ctx_avr += u32::from(abs_store[row_m1 + 1]) * W3;
            w_ctx += W3;
        }
    } else if p_y == 1 {
        let row_m1 = pos - w;
        ctx_avr += u32::from(abs_store[row_m1]) * W2;
        w_ctx += W2;
        if p_x >= 2 {
            ctx_avr += u32::from(abs_store[row_m1 - 1]) * W1;
            w_ctx += W1;
            ctx_avr += u32::from(abs_store[pos - 2]) * W4;
            w_ctx += W4;
            ctx_avr += u32::from(abs_store[pos - 1]) * W5;
            w_ctx += W5;
        } else if p_x == 1 {
            ctx_avr += u32::from(abs_store[row_m1 - 1]) * W1;
            w_ctx += W1;
            ctx_avr += u32::from(abs_store[pos - 1]) * W5;
            w_ctx += W5;
        }
        if r_x >= 1 {
            ctx_avr += u32::from(abs_store[row_m1 + 1]) * W3;
            w_ctx += W3;
        }
    } else if p_x >= 2 {
        ctx_avr += u32::from(abs_store[pos - 2]) * W4;
        w_ctx += W4;
        ctx_avr += u32::from(abs_store[pos - 1]) * W5;
        w_ctx += W5;
    } else if p_x == 1 {
        ctx_avr += u32::from(abs_store[pos - 1]) * W5;
        w_ctx += W5;
    }

    (ctx_avr + (w_ctx / 2)).checked_div(w_ctx).unwrap_or(0) as i32
}

#[inline(always)]
fn pjg_lakh_context(
    nbr_b0: i16,
    coeffs_hi: &[&[i16]; 7],
    neighbor_off: usize,
    pred_cf: &[i32; 8],
    pos: usize,
) -> i32 {
    let npos = pos - neighbor_off;
    let mut pred: i64 = 0;

    pred -= (i64::from(coeffs_hi[0][pos]) + i64::from(coeffs_hi[0][npos])) * i64::from(pred_cf[1]);
    pred -= (i64::from(coeffs_hi[1][pos]) - i64::from(coeffs_hi[1][npos])) * i64::from(pred_cf[2]);
    pred -= (i64::from(coeffs_hi[2][pos]) + i64::from(coeffs_hi[2][npos])) * i64::from(pred_cf[3]);
    pred -= (i64::from(coeffs_hi[3][pos]) - i64::from(coeffs_hi[3][npos])) * i64::from(pred_cf[4]);
    pred -= (i64::from(coeffs_hi[4][pos]) + i64::from(coeffs_hi[4][npos])) * i64::from(pred_cf[5]);
    pred -= (i64::from(coeffs_hi[5][pos]) - i64::from(coeffs_hi[5][npos])) * i64::from(pred_cf[6]);
    pred -= (i64::from(coeffs_hi[6][pos]) + i64::from(coeffs_hi[6][npos])) * i64::from(pred_cf[7]);

    if pred_cf[0] != 0 {
        let p0 = i64::from(pred_cf[0]);
        let half = p0 / 2;
        pred = if pred > 0 { pred + half } else { pred - half } / p0;
    } else {
        pred = 0;
    }
    pred += i64::from(nbr_b0);

    pred.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn pjg_get_zerosort_scan(
    geom: &ImageGeometry,
    coeffs: &CoeffStorage,
    sv: &mut [u8; 64],
    cmp: usize,
) {
    let mut zdist = [0u32; 64];
    let bc = geom.cmpnfo[cmp].bc;

    for (i, slot) in sv.iter_mut().enumerate() {
        *slot = i as u8;
    }
    for bpos in 0..64 {
        let band = &coeffs.colldata[cmp][bpos][..bc];
        zdist[bpos] = band.iter().filter(|&&v| v == 0).count() as u32;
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
    let mut model = ModelS::new(8, 8, 2, 255)?;
    let bc = geom.cmpnfo[cmp].bc;
    let zdstls_x = &coeffs.zdstxlow[cmp][..bc];
    let zdstls_y = &coeffs.zdstylow[cmp][..bc];
    let ctx_eobx = &coeffs.eobxhigh[cmp][..bc];
    let ctx_eoby = &coeffs.eobyhigh[cmp][..bc];
    let ctx_zdst = &coeffs.zdstdata[cmp][..bc];

    for dpos in 0..bc {
        model.shift_context((i32::from(ctx_zdst[dpos]) + 3) / 7)?;
        model.shift_context(i32::from(ctx_eobx[dpos]))?;
        model.encode(enc, i32::from(zdstls_x[dpos]))?;
    }
    for dpos in 0..bc {
        model.shift_context((i32::from(ctx_zdst[dpos]) + 3) / 7)?;
        model.shift_context(i32::from(ctx_eoby[dpos]))?;
        model.encode(enc, i32::from(zdstls_y[dpos]))?;
    }
    Ok(())
}

fn pjg_decode_zdst_low(
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    dec: &mut ArithmeticDecoder<'_>,
    cmp: usize,
) -> Result<(), CodecError> {
    let mut model = ModelS::new(8, 8, 2, 255)?;
    let bc = geom.cmpnfo[cmp].bc;
    let zdstls_x = &mut coeffs.zdstxlow[cmp][..bc];
    let zdstls_y = &mut coeffs.zdstylow[cmp][..bc];
    let ctx_eobx = &coeffs.eobxhigh[cmp][..bc];
    let ctx_eoby = &coeffs.eobyhigh[cmp][..bc];
    let ctx_zdst = &coeffs.zdstdata[cmp][..bc];

    for dpos in 0..bc {
        model.shift_context((i32::from(ctx_zdst[dpos]) + 3) / 7)?;
        model.shift_context(i32::from(ctx_eobx[dpos]))?;
        zdstls_x[dpos] = model.decode(dec)? as u8;
    }
    for dpos in 0..bc {
        model.shift_context((i32::from(ctx_zdst[dpos]) + 3) / 7)?;
        model.shift_context(i32::from(ctx_eoby[dpos]))?;
        zdstls_y[dpos] = model.decode(dec)? as u8;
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

    let mut mod_len = ModelS::new(11, segm_cnt.max(11), 2, 255)?;
    let mut mod_res = ModelB::new(segm_cnt.max(16), 2, 255, -1)?;
    let mut mod_sgn = ModelB::new(9, 1, 255, -1)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;

    let mut absv_store: Vec<u16> = try_zeroed_vec(bc)?;
    let mut sgn_store: Vec<u8> = try_zeroed_vec(bc)?;
    let mut zdstls: Vec<u8> = try_zeroed_vec(bc)?;
    zdstls.copy_from_slice(&coeffs.zdstdata[cmp][..bc]);

    let eob_x = &mut coeffs.eobxhigh[cmp][..bc];
    let eob_y = &mut coeffs.eobyhigh[cmp][..bc];
    eob_x.fill(0);
    eob_y.fill(0);

    let zsrt = coeffs.zsrtscan[cmp];
    let bands = &coeffs.colldata[cmp];

    for &z in &zsrt[1..64] {
        let bpos = usize::from(z);
        let b_x = UNZIGZAG[bpos] % 8;
        let b_y = UNZIGZAG[bpos] / 8;
        if b_x == 0 || b_y == 0 {
            continue;
        }

        absv_store.fill(0);
        sgn_store.fill(0);

        let band = &bands[bpos][..bc];
        let max_val = geom.max_v(cmp, bpos);
        let max_len = bitlen_1024p(max_val);

        let mut dpos = 0usize;
        let mut p_y = 0usize;
        while dpos < bc {
            let row_w = w.min(bc - dpos);
            for p_x in 0..row_w {
                if zdstls[dpos] != 0 {
                    let r_x = w - (p_x + 1);
                    let snum = i32::from(segm_tab[usize::from(zdstls[dpos] & 63)]);
                    let ctx_avr = pjg_aavrg_context(&absv_store, w, dpos, p_y, p_x, r_x);
                    let ctx_len = bitlen_1024p(ctx_avr);
                    mod_len.shift_context(ctx_len)?;
                    mod_len.shift_context(snum)?;
                    mod_len.exclude_symbols(max_len);

                    let cval = band[dpos];
                    if cval == 0 {
                        mod_len.encode(enc, 0)?;
                    } else {
                        let absv = abs_val_i16(cval);
                        let clen = bitlen_1024p(absv);
                        let sgn = if cval > 0 { 0i32 } else { 1i32 };
                        mod_len.encode(enc, clen)?;
                        for bp in (0..=(clen - 2)).rev() {
                            mod_res.shift_context(snum)?;
                            mod_res.shift_context(bp)?;
                            let bt = bit_n_i32(absv, bp as u32);
                            mod_res.encode(enc, i32::from(bt))?;
                        }
                        let mut ctx_sgn = if p_x > 0 {
                            i32::from(sgn_store[dpos - 1])
                        } else {
                            0
                        };
                        if p_y > 0 {
                            ctx_sgn += 3 * i32::from(sgn_store[dpos - w]);
                        }
                        mod_sgn.shift_context(ctx_sgn)?;
                        mod_sgn.encode(enc, sgn)?;

                        absv_store[dpos] = absv as u16;
                        sgn_store[dpos] = (sgn + 1) as u8;
                        zdstls[dpos] -= 1;
                        if b_x > eob_x[dpos] {
                            eob_x[dpos] = b_x;
                        }
                        if b_y > eob_y[dpos] {
                            eob_y[dpos] = b_y;
                        }
                    }
                }
                dpos += 1;
            }
            p_y += 1;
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

    let mut mod_len = ModelS::new(11, segm_cnt.max(11), 2, 255)?;
    let mut mod_res = ModelB::new(segm_cnt.max(16), 2, 255, -1)?;
    let mut mod_sgn = ModelB::new(9, 1, 255, -1)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;

    let mut absv_store: Vec<u16> = try_zeroed_vec(bc)?;
    let mut sgn_store: Vec<u8> = try_zeroed_vec(bc)?;
    let mut zdstls: Vec<u8> = try_zeroed_vec(bc)?;
    zdstls.copy_from_slice(&coeffs.zdstdata[cmp][..bc]);

    let eob_x = &mut coeffs.eobxhigh[cmp][..bc];
    let eob_y = &mut coeffs.eobyhigh[cmp][..bc];
    eob_x.fill(0);
    eob_y.fill(0);

    let zsrt = coeffs.zsrtscan[cmp];
    let bands = &mut coeffs.colldata[cmp];

    for &z in &zsrt[1..64] {
        let bpos = usize::from(z);
        let b_x = UNZIGZAG[bpos] % 8;
        let b_y = UNZIGZAG[bpos] / 8;
        if b_x == 0 || b_y == 0 {
            continue;
        }

        absv_store.fill(0);
        sgn_store.fill(0);

        let band = &mut bands[bpos][..bc];
        let max_val = geom.max_v(cmp, bpos);
        let max_len = bitlen_1024p(max_val);

        let mut dpos = 0usize;
        let mut p_y = 0usize;
        while dpos < bc {
            let row_w = w.min(bc - dpos);
            for p_x in 0..row_w {
                if zdstls[dpos] != 0 {
                    let r_x = w - (p_x + 1);
                    let snum = i32::from(segm_tab[usize::from(zdstls[dpos] & 63)]);
                    let ctx_avr = pjg_aavrg_context(&absv_store, w, dpos, p_y, p_x, r_x);
                    let ctx_len = bitlen_1024p(ctx_avr);
                    mod_len.shift_context(ctx_len)?;
                    mod_len.shift_context(snum)?;
                    mod_len.exclude_symbols(max_len);

                    let clen = i32::from(mod_len.decode(dec)?);
                    if clen != 0 {
                        let mut absv = 1i32;
                        for bp in (0..=(clen - 2)).rev() {
                            mod_res.shift_context(snum)?;
                            mod_res.shift_context(bp)?;
                            let bt = mod_res.decode(dec)?;
                            absv = (absv << 1) | i32::from(bt);
                        }
                        let mut ctx_sgn = if p_x > 0 {
                            i32::from(sgn_store[dpos - 1])
                        } else {
                            0
                        };
                        if p_y > 0 {
                            ctx_sgn += 3 * i32::from(sgn_store[dpos - w]);
                        }
                        mod_sgn.shift_context(ctx_sgn)?;
                        let sgn = mod_sgn.decode(dec)?;

                        band[dpos] = if sgn == 0 { absv as i16 } else { -(absv as i16) };
                        absv_store[dpos] = absv as u16;
                        sgn_store[dpos] = sgn + 1;
                        zdstls[dpos] -= 1;
                        if b_x > eob_x[dpos] {
                            eob_x[dpos] = b_x;
                        }
                        if b_y > eob_y[dpos] {
                            eob_y[dpos] = b_y;
                        }
                    }
                }
                dpos += 1;
            }
            p_y += 1;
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

    let mut mod_len = ModelS::new(11, segm_cnt.max(11), 2, 255)?;
    let mut mod_res = ModelB::new(1 << 4, 2, 255, -1)?;
    let mut mod_top = ModelB::new(
        if nois_trs > 4 { 1 << nois_trs } else { 1 << 4 },
        3,
        255,
        16,
    )?;
    let mut mod_sgn = ModelB::new(11, 1, 255, -1)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;

    for i in 2..16 {
        let b_x = if i % 2 == 0 { i / 2 } else { 0 };
        let b_y = if i % 2 == 1 { i / 2 } else { 0 };
        let bpos = usize::from(ZIGZAG[b_x + 8 * b_y]);
        let check_x = b_x == 0;

        let mut zpos_arr = [0usize; 8];
        let mut pred_cf = [0i32; 8];
        if check_x {
            for k in 0..8 {
                let zpos = usize::from(ZIGZAG[k + 8 * b_y]);
                zpos_arr[k] = zpos;
                pred_cf[k] = ICOS_BASE_COL0[k] * i32::from(geom.quant(cmp, zpos));
            }
        } else {
            for k in 0..8 {
                let zpos = usize::from(ZIGZAG[b_x + 8 * k]);
                zpos_arr[k] = zpos;
                pred_cf[k] = ICOS_BASE_COL0[k] * i32::from(geom.quant(cmp, zpos));
            }
        }
        let neighbor_off = if check_x { 1 } else { w };

        let bands = &coeffs.colldata[cmp];
        let band_b0 = &bands[bpos][..bc];
        let coeffs_hi: [&[i16]; 7] = [
            &bands[zpos_arr[1]][..bc],
            &bands[zpos_arr[2]][..bc],
            &bands[zpos_arr[3]][..bc],
            &bands[zpos_arr[4]][..bc],
            &bands[zpos_arr[5]][..bc],
            &bands[zpos_arr[6]][..bc],
            &bands[zpos_arr[7]][..bc],
        ];
        let zdstls = if check_x {
            &mut coeffs.zdstylow[cmp][..bc]
        } else {
            &mut coeffs.zdstxlow[cmp][..bc]
        };

        let max_valp = geom.max_v(cmp, bpos);
        let max_valn = -max_valp;
        let max_len = bitlen_1024p(max_valp);
        let thrs_bp = if max_len > nois_trs {
            max_len - nois_trs
        } else {
            0
        };

        let mut dpos = 0usize;
        let mut p_y = 0usize;
        while dpos < bc {
            let row_w = w.min(bc - dpos);
            for p_x in 0..row_w {
                let zdst_cur = i32::from(zdstls[dpos]);
                if zdst_cur != 0 {
                    let has_nbr = if check_x { p_x > 0 } else { p_y > 0 };
                    let ctx_lak = if has_nbr {
                        let nbr_b0 = band_b0[dpos - neighbor_off];
                        pjg_lakh_context(nbr_b0, &coeffs_hi, neighbor_off, &pred_cf, dpos)
                    } else {
                        0
                    };
                    let ctx_lak = clamped_i32(max_valn, max_valp, ctx_lak);
                    let ctx_len = bitlen_2048n(ctx_lak);

                    mod_len.shift_context(ctx_len)?;
                    mod_len.shift_context(zdst_cur)?;
                    mod_len.exclude_symbols(max_len);

                    let cval = band_b0[dpos];
                    if cval == 0 {
                        mod_len.encode(enc, 0)?;
                    } else {
                        let absv = abs_val_i16(cval);
                        let clen = bitlen_2048n(absv);
                        let sgn = if cval > 0 { 0i32 } else { 1i32 };
                        mod_len.encode(enc, clen)?;

                        let mut bp = clen - 2;
                        let mut ctx_res = if bp >= thrs_bp { 1i32 } else { 0i32 };
                        let ctx_abs = abs_val_i32(ctx_lak);
                        let ctx_sgn = if ctx_lak == 0 {
                            0
                        } else if ctx_lak > 0 {
                            1
                        } else {
                            2
                        };

                        while bp >= thrs_bp {
                            mod_top.select_context_3(
                                ctx_abs >> (thrs_bp as u32),
                                ctx_res,
                                clen - thrs_bp,
                            )?;
                            let bt = bit_n_i32(absv, bp as u32);
                            mod_top.encode(enc, i32::from(bt))?;
                            ctx_res = (ctx_res << 1) | i32::from(bt);
                            bp -= 1;
                        }
                        while bp >= 0 {
                            mod_res.shift_context(zdst_cur)?;
                            mod_res.shift_context(bp)?;
                            let bt = bit_n_i32(absv, bp as u32);
                            mod_res.encode(enc, i32::from(bt))?;
                            bp -= 1;
                        }
                        mod_sgn.shift_context(ctx_sgn)?;
                        mod_sgn.encode(enc, sgn)?;
                        zdstls[dpos] -= 1;
                    }
                }
                dpos += 1;
            }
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

    let mut mod_len = ModelS::new(11, segm_cnt.max(11), 2, 255)?;
    let mut mod_res = ModelB::new(1 << 4, 2, 255, -1)?;
    let mut mod_top = ModelB::new(
        if nois_trs > 4 { 1 << nois_trs } else { 1 << 4 },
        3,
        255,
        16,
    )?;
    let mut mod_sgn = ModelB::new(11, 1, 255, -1)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;

    for i in 2..16 {
        let b_x = if i % 2 == 0 { i / 2 } else { 0 };
        let b_y = if i % 2 == 1 { i / 2 } else { 0 };
        let bpos = usize::from(ZIGZAG[b_x + 8 * b_y]);
        let check_x = b_x == 0;

        let mut zpos_arr = [0usize; 8];
        let mut pred_cf = [0i32; 8];
        if check_x {
            for k in 0..8 {
                let zpos = usize::from(ZIGZAG[k + 8 * b_y]);
                zpos_arr[k] = zpos;
                pred_cf[k] = ICOS_BASE_COL0[k] * i32::from(geom.quant(cmp, zpos));
            }
        } else {
            for k in 0..8 {
                let zpos = usize::from(ZIGZAG[b_x + 8 * k]);
                zpos_arr[k] = zpos;
                pred_cf[k] = ICOS_BASE_COL0[k] * i32::from(geom.quant(cmp, zpos));
            }
        }
        let neighbor_off = if check_x { 1 } else { w };

        // Move target band vec out temporarily so k=1..7 interior bands can be borrowed immutably.
        let mut target_band = std::mem::take(&mut coeffs.colldata[cmp][bpos]);
        let res = (|| -> Result<(), CodecError> {
            let bands = &coeffs.colldata[cmp];
            let coeffs_hi: [&[i16]; 7] = [
                &bands[zpos_arr[1]][..bc],
                &bands[zpos_arr[2]][..bc],
                &bands[zpos_arr[3]][..bc],
                &bands[zpos_arr[4]][..bc],
                &bands[zpos_arr[5]][..bc],
                &bands[zpos_arr[6]][..bc],
                &bands[zpos_arr[7]][..bc],
            ];
            let zdstls = if check_x {
                &mut coeffs.zdstylow[cmp][..bc]
            } else {
                &mut coeffs.zdstxlow[cmp][..bc]
            };

            let max_valp = geom.max_v(cmp, bpos);
            let max_valn = -max_valp;
            let max_len = bitlen_1024p(max_valp);
            let thrs_bp = if max_len > nois_trs {
                max_len - nois_trs
            } else {
                0
            };

            let mut dpos = 0usize;
            let mut p_y = 0usize;
            while dpos < bc {
                let row_w = w.min(bc - dpos);
                for p_x in 0..row_w {
                    let zdst_cur = i32::from(zdstls[dpos]);
                    if zdst_cur != 0 {
                        let has_nbr = if check_x { p_x > 0 } else { p_y > 0 };
                        let ctx_lak = if has_nbr {
                            let nbr_b0 = target_band[dpos - neighbor_off];
                            pjg_lakh_context(nbr_b0, &coeffs_hi, neighbor_off, &pred_cf, dpos)
                        } else {
                            0
                        };
                        let ctx_lak = clamped_i32(max_valn, max_valp, ctx_lak);
                        let ctx_len = bitlen_2048n(ctx_lak);

                        mod_len.shift_context(ctx_len)?;
                        mod_len.shift_context(zdst_cur)?;
                        mod_len.exclude_symbols(max_len);

                        let clen = i32::from(mod_len.decode(dec)?);
                        if clen != 0 {
                            let mut bp = clen - 2;
                            let mut ctx_res = if bp >= thrs_bp { 1i32 } else { 0i32 };
                            let ctx_abs = abs_val_i32(ctx_lak);
                            let ctx_sgn = if ctx_lak == 0 {
                                0
                            } else if ctx_lak > 0 {
                                1
                            } else {
                                2
                            };

                            while bp >= thrs_bp {
                                mod_top.select_context_3(
                                    ctx_abs >> (thrs_bp as u32),
                                    ctx_res,
                                    clen - thrs_bp,
                                )?;
                                let bt = mod_top.decode(dec)?;
                                ctx_res = (ctx_res << 1) | i32::from(bt);
                                bp -= 1;
                            }
                            let mut absv = if ctx_res == 0 { 1i32 } else { ctx_res };
                            while bp >= 0 {
                                mod_res.shift_context(zdst_cur)?;
                                mod_res.shift_context(bp)?;
                                let bt = mod_res.decode(dec)?;
                                absv = (absv << 1) | i32::from(bt);
                                bp -= 1;
                            }
                            mod_sgn.shift_context(ctx_sgn)?;
                            let sgn = mod_sgn.decode(dec)?;
                            target_band[dpos] =
                                if sgn == 0 { absv as i16 } else { -(absv as i16) };
                            zdstls[dpos] -= 1;
                        }
                    }
                    dpos += 1;
                }
                p_y += 1;
            }
            Ok(())
        })();
        coeffs.colldata[cmp][bpos] = target_band;
        res?;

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

    let mut mod_len = ModelS::new(max_len + 1, segm_cnt.max(max_len + 1), 2, 255)?;
    let mut mod_res = ModelB::new(segm_cnt.max(16), 2, 255, -1)?;
    let mut mod_sgn = ModelB::new(1, 0, 255, -1)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;

    let mut absv_store: Vec<u16> = try_zeroed_vec(bc)?;
    let dc_band = &coeffs.colldata[cmp][0][..bc];
    let zdstls = &coeffs.zdstdata[cmp][..bc];

    let mut dpos = 0usize;
    let mut p_y = 0usize;
    while dpos < bc {
        let row_w = w.min(bc - dpos);
        for p_x in 0..row_w {
            let r_x = w - (p_x + 1);
            let snum = i32::from(segm_tab[usize::from(zdstls[dpos] & 63)]);
            let ctx_avr = pjg_aavrg_context(&absv_store, w, dpos, p_y, p_x, r_x);
            let ctx_len = bitlen_1024p(ctx_avr);
            mod_len.shift_context(ctx_len)?;
            mod_len.shift_context(snum)?;

            let cval = dc_band[dpos];
            if cval == 0 {
                mod_len.encode(enc, 0)?;
            } else {
                let absv = abs_val_i16(cval);
                let clen = bitlen_1024p(absv);
                let sgn = if cval > 0 { 0i32 } else { 1i32 };
                mod_len.encode(enc, clen)?;
                for bp in (0..=(clen - 2)).rev() {
                    mod_res.shift_context(snum)?;
                    mod_res.shift_context(bp)?;
                    let bt = bit_n_i32(absv, bp as u32);
                    mod_res.encode(enc, i32::from(bt))?;
                }
                mod_sgn.encode(enc, sgn)?;
                absv_store[dpos] = absv as u16;
            }
            dpos += 1;
        }
        p_y += 1;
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

    let mut mod_len = ModelS::new(max_len + 1, segm_cnt.max(max_len + 1), 2, 255)?;
    let mut mod_res = ModelB::new(segm_cnt.max(16), 2, 255, -1)?;
    let mut mod_sgn = ModelB::new(1, 0, 255, -1)?;

    let bc = geom.cmpnfo[cmp].bc;
    let w = geom.cmpnfo[cmp].bch;

    let mut absv_store: Vec<u16> = try_zeroed_vec(bc)?;
    let dc_band = &mut coeffs.colldata[cmp][0][..bc];
    let zdstls = &coeffs.zdstdata[cmp][..bc];

    let mut dpos = 0usize;
    let mut p_y = 0usize;
    while dpos < bc {
        let row_w = w.min(bc - dpos);
        for p_x in 0..row_w {
            let r_x = w - (p_x + 1);
            let snum = i32::from(segm_tab[usize::from(zdstls[dpos] & 63)]);
            let ctx_avr = pjg_aavrg_context(&absv_store, w, dpos, p_y, p_x, r_x);
            let ctx_len = bitlen_1024p(ctx_avr);
            mod_len.shift_context(ctx_len)?;
            mod_len.shift_context(snum)?;

            let clen = i32::from(mod_len.decode(dec)?);
            if clen != 0 {
                let mut absv = 1i32;
                for bp in (0..=(clen - 2)).rev() {
                    mod_res.shift_context(snum)?;
                    mod_res.shift_context(bp)?;
                    let bt = mod_res.decode(dec)?;
                    absv = (absv << 1) | i32::from(bt);
                }
                let sgn = mod_sgn.decode(dec)?;
                dc_band[dpos] = if sgn == 0 { absv as i16 } else { -(absv as i16) };
                absv_store[dpos] = absv as u16;
            }
            dpos += 1;
        }
        p_y += 1;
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
fn idct_8x1_with_dc(bands: &[Vec<i16>; 64], w: &[i32; 8], dpos: usize) -> i32 {
    i32::from(bands[0][dpos]) * w[0]
        + i32::from(bands[1][dpos]) * w[1]
        + i32::from(bands[5][dpos]) * w[2]
        + i32::from(bands[6][dpos]) * w[3]
        + i32::from(bands[14][dpos]) * w[4]
        + i32::from(bands[15][dpos]) * w[5]
        + i32::from(bands[27][dpos]) * w[6]
        + i32::from(bands[28][dpos]) * w[7]
}

#[inline(always)]
fn idct_8x1_ac_only(bands: &[Vec<i16>; 64], w: &[i32; 8], dpos: usize) -> i32 {
    i32::from(bands[1][dpos]) * w[1]
        + i32::from(bands[5][dpos]) * w[2]
        + i32::from(bands[6][dpos]) * w[3]
        + i32::from(bands[14][dpos]) * w[4]
        + i32::from(bands[15][dpos]) * w[5]
        + i32::from(bands[27][dpos]) * w[6]
        + i32::from(bands[28][dpos]) * w[7]
}

#[inline(always)]
fn idct_1x8_with_dc(bands: &[Vec<i16>; 64], w: &[i32; 8], dpos: usize) -> i32 {
    i32::from(bands[0][dpos]) * w[0]
        + i32::from(bands[2][dpos]) * w[1]
        + i32::from(bands[3][dpos]) * w[2]
        + i32::from(bands[9][dpos]) * w[3]
        + i32::from(bands[10][dpos]) * w[4]
        + i32::from(bands[20][dpos]) * w[5]
        + i32::from(bands[21][dpos]) * w[6]
        + i32::from(bands[35][dpos]) * w[7]
}

#[inline(always)]
fn idct_1x8_ac_only(bands: &[Vec<i16>; 64], w: &[i32; 8], dpos: usize) -> i32 {
    i32::from(bands[2][dpos]) * w[1]
        + i32::from(bands[3][dpos]) * w[2]
        + i32::from(bands[9][dpos]) * w[3]
        + i32::from(bands[10][dpos]) * w[4]
        + i32::from(bands[20][dpos]) * w[5]
        + i32::from(bands[21][dpos]) * w[6]
        + i32::from(bands[35][dpos]) * w[7]
}

#[inline(always)]
fn dc_1ddct_predictor(
    geom: &ImageGeometry,
    idct: &IdctTables,
    bands: &[Vec<i16>; 64],
    cmp: usize,
    dpos: usize,
    px: usize,
    py: usize,
) -> i32 {
    let w = geom.cmpnfo[cmp].bch;
    let w8x1_0 = &idct.adpt_idct_8x1_r0[cmp];
    let w8x1_7 = &idct.adpt_idct_8x1_r7[cmp];
    let w1x8_0 = &idct.adpt_idct_1x8_r0[cmp];
    let w1x8_7 = &idct.adpt_idct_1x8_r7[cmp];

    let mut pred = if px > 0 && py > 0 {
        let pa = idct_8x1_with_dc(bands, w8x1_7, dpos - 1);
        let pb = idct_1x8_with_dc(bands, w1x8_7, dpos - w);
        let xa = idct_8x1_ac_only(bands, w8x1_0, dpos);
        let xb = idct_1x8_ac_only(bands, w1x8_0, dpos);
        ((pa - xa) + (pb - xb)) * 4
    } else if px > 0 {
        let pa = idct_8x1_with_dc(bands, w8x1_7, dpos - 1);
        let xa = idct_8x1_ac_only(bands, w8x1_0, dpos);
        (pa - xa) * 8
    } else if py > 0 {
        let pb = idct_1x8_with_dc(bands, w1x8_7, dpos - w);
        let xb = idct_1x8_ac_only(bands, w1x8_0, dpos);
        (pb - xb) * 8
    } else {
        0
    };

    pred = clamped_i32(-(1024 * DCT_RSC_FACTOR), 1016 * DCT_RSC_FACTOR, pred);
    pred /= i32::from(geom.quant(cmp, 0));
    dct_rescale(pred)
}

pub fn adapt_icos(geom: &ImageGeometry, idct: &mut IdctTables) {
    let mut quant = [0u16; 64];
    for cmp in 0..geom.cmpc {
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

pub fn check_value_range(geom: &ImageGeometry, coeffs: &CoeffStorage) -> Result<(), CodecError> {
    let stage = StageId::CheckValueRange;
    for cmp in 0..geom.cmpc {
        let bc = geom.cmpnfo[cmp].bc;
        for (bpos, band_vec) in coeffs.colldata[cmp].iter().enumerate() {
            let absmax = geom.max_v(cmp, bpos);
            let band = &band_vec[..bc];
            for &val in band {
                let v = i32::from(val);
                if v > absmax || v < -absmax {
                    return Err(CodecError::fatal(
                        stage,
                        format!("value out of range error: cmp{cmp}, frq{bpos}, val {v}, max {absmax}"),
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn predict_dc(geom: &ImageGeometry, idct: &IdctTables, coeffs: &mut CoeffStorage) {
    for cmp in 0..geom.cmpc {
        let bc = geom.cmpnfo[cmp].bc;
        let w = geom.cmpnfo[cmp].bch;
        let absmaxp = geom.max_v(cmp, 0);
        let absmaxn = -absmaxp;
        let corr_f = (2 * absmaxp) + 1;

        for dpos in (1..bc).rev() {
            let px = dpos % w;
            let py = dpos / w;
            let pred = dc_1ddct_predictor(geom, idct, &coeffs.colldata[cmp], cmp, dpos, px, py);
            let mut val = i32::from(coeffs.colldata[cmp][0][dpos]) - pred;
            if val > absmaxp {
                val -= corr_f;
            } else if val < absmaxn {
                val += corr_f;
            }
            coeffs.colldata[cmp][0][dpos] = val as i16;
        }
    }
}

pub fn unpredict_dc(geom: &ImageGeometry, idct: &IdctTables, coeffs: &mut CoeffStorage) {
    for cmp in 0..geom.cmpc {
        let bc = geom.cmpnfo[cmp].bc;
        let w = geom.cmpnfo[cmp].bch;
        let absmaxp = geom.max_v(cmp, 0);
        let absmaxn = -absmaxp;
        let corr_f = (2 * absmaxp) + 1;

        for dpos in 1..bc {
            let px = dpos % w;
            let py = dpos / w;
            let pred = dc_1ddct_predictor(geom, idct, &coeffs.colldata[cmp], cmp, dpos, px, py);
            let mut val = i32::from(coeffs.colldata[cmp][0][dpos]) + pred;
            if val > absmaxp {
                val -= corr_f;
            } else if val < absmaxn {
                val += corr_f;
            }
            coeffs.colldata[cmp][0][dpos] = val as i16;
        }
    }
}

pub fn calc_zdst_lists(geom: &ImageGeometry, coeffs: &mut CoeffStorage) {
    for cmp in 0..geom.cmpc {
        let bc = geom.cmpnfo[cmp].bc;
        coeffs.zdstdata[cmp][..bc].fill(0);
        coeffs.zdstxlow[cmp][..bc].fill(0);
        coeffs.zdstylow[cmp][..bc].fill(0);

        for bpos in 1..64 {
            let b_x = UNZIGZAG[bpos] % 8;
            let b_y = UNZIGZAG[bpos] / 8;
            let band = &coeffs.colldata[cmp][bpos][..bc];
            if b_x == 0 {
                let dst = &mut coeffs.zdstylow[cmp][..bc];
                for (d, &v) in dst.iter_mut().zip(band.iter()) {
                    if v != 0 {
                        *d += 1;
                    }
                }
            } else if b_y == 0 {
                let dst = &mut coeffs.zdstxlow[cmp][..bc];
                for (d, &v) in dst.iter_mut().zip(band.iter()) {
                    if v != 0 {
                        *d += 1;
                    }
                }
            } else {
                let dst = &mut coeffs.zdstdata[cmp][..bc];
                for (d, &v) in dst.iter_mut().zip(band.iter()) {
                    if v != 0 {
                        *d += 1;
                    }
                }
            }
        }
    }
}

pub fn pack_pjg(
    bufs: &mut JpegBuffers,
    geom: &ImageGeometry,
    coeffs: &mut CoeffStorage,
    settings: &CodecSettings,
    out: &mut Vec<u8>,
) -> Result<(), CodecError> {
    let stage = StageId::PackPjg;
    if settings.disc_meta {
        jpg_rebuild_header(&mut bufs.hdrdata)?;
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

    let mut opt_hdr = try_zeroed_vec::<u8>(bufs.hdrdata.len())?;
    opt_hdr.copy_from_slice(&bufs.hdrdata);
    pjg_optimize_header(&mut opt_hdr, stage)?;

    if bufs.padbit == -1 {
        bufs.padbit = 1;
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
    settings.auto_set = true;

    loop {
        let Some(hcode) = reader.read_byte() else {
            return Err(CodecError::fatal(
                stage,
                "unexpected end of data encountered",
            ));
        };
        if hcode == 0x00 {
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
        jpg_rebuild_header(&mut bufs.hdrdata)?;
    }
    jpg_setup_imginfo(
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
    )?;

    for cmp in 0..geom.cmpc {
        pjg_decode_zstscan(coeffs, &mut decoder, cmp, stage)?;
        pjg_decode_zdst_high(geom, coeffs, &mut decoder, cmp)?;
        pjg_decode_ac_high(geom, coeffs, settings, &mut decoder, cmp)?;
        pjg_decode_zdst_low(geom, coeffs, &mut decoder, cmp)?;
        pjg_decode_ac_low(geom, coeffs, settings, &mut decoder, cmp)?;
        pjg_decode_dc(geom, coeffs, settings, &mut decoder, cmp)?;
    }

    let has_grbg = decode_equiprobable_bit(&mut decoder)?;
    if has_grbg == 0 {
        bufs.grbgdata.clear();
    } else {
        let Some(grbg) = pjg_decode_generic(&mut decoder, max_generic)? else {
            return Err(CodecError::fatal(
                stage,
                "corrupted or oversized trailing data",
            ));
        };
        bufs.grbgdata = grbg;
    }

    Ok(())
}
