use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use packjpg::bitops::{BitWriter, ByteReader};
use packjpg::context::{CodecContext, CodecOptions, CustomSettings, HuffCodes, HuffTree};
use packjpg::error::{ErrorTolerance, StageId, WarningState};
use packjpg::jpeg_codec::{decode_jpeg, jpg_build_huffcodes, jpg_setup_imginfo, merge_jpeg, read_jpeg};
use packjpg::math::{bitlen_2048n, dct_rescale, envli};
use packjpg::pjg_codec::{adapt_icos, calc_zdst_lists, check_value_range, pack_pjg, predict_dc};
use packjpg::tables::STD_HUFF_TABLES;
use packjpg::{compress, convert, convert_with_details, decompress, VERSION};

fn make_minimal_jpeg() -> Vec<u8> {
    let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    jpg.extend(std::iter::repeat_n(16u8, 64));
    jpg.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x1F, 0x00,
        0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
        0xFF, 0xC4, 0x00, 0x14, 0x10,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        0x1F, 0xFF, 0xD9,
    ]);
    jpg
}

fn make_td0_ta1_jpeg(dc_val: i32) -> Vec<u8> {
    let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    jpg.extend(std::iter::repeat_n(8u8, 64));
    jpg.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
    ]);
    jpg.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x1F, 0x00]);
    jpg.extend_from_slice(STD_HUFF_TABLES[0]);
    jpg.extend_from_slice(&[0xFF, 0xC4, 0x00, (3 + STD_HUFF_TABLES[3].len()) as u8, 0x11]);
    jpg.extend_from_slice(STD_HUFF_TABLES[3]);

    let mut dc_hc = HuffCodes::default();
    let mut ac_hc = HuffCodes::default();
    let mut dc_ht = HuffTree::default();
    let mut ac_ht = HuffTree::default();
    jpg_build_huffcodes(
        &STD_HUFF_TABLES[0][..16],
        &STD_HUFF_TABLES[0][16..],
        Some(&mut dc_hc),
        Some(&mut dc_ht),
        None,
    );
    jpg_build_huffcodes(
        &STD_HUFF_TABLES[3][..16],
        &STD_HUFF_TABLES[3][16..],
        Some(&mut ac_hc),
        Some(&mut ac_ht),
        None,
    );

    let mut bw = BitWriter::new(1, 1 << 20);
    let dc_s = bitlen_2048n(dc_val);
    let dc_su = usize::try_from(dc_s).unwrap();
    assert!(bw.write_u16(dc_hc.cval[dc_su], usize::from(dc_hc.clen[dc_su])));
    assert!(bw.write_u16(envli(dc_s as u32, dc_val) as u16, dc_su));
    assert!(bw.write_u16(ac_hc.cval[0x02], usize::from(ac_hc.clen[0x02])));
    assert!(bw.write_u16(envli(2, -2) as u16, 2));
    assert!(bw.write_u16(ac_hc.cval[0x00], usize::from(ac_hc.clen[0x00])));
    let scan_raw = bw.into_bytes().unwrap();

    jpg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x01, 0x00, 0x3F, 0x00]);
    for b in scan_raw {
        jpg.push(b);
        if b == 0xFF {
            jpg.push(0x00);
        }
    }
    jpg.extend_from_slice(&[0xFF, 0xD9]);
    jpg
}

#[test]
fn version_subnormals_minimal_and_256sym_huffman() {
    assert_eq!(VERSION, "packJPG v2.5o");
    let subnormal = f64::from_bits(1);
    assert!(std::hint::black_box(subnormal * 1.0) > 0.0);

    let opts = CodecOptions::default();
    let min_jpg = make_minimal_jpeg();
    let pjg = compress(&min_jpg, &opts).expect("minimal compress");
    assert_eq!(&pjg[..2], b"JS");
    let rt = decompress(&pjg, &opts).expect("minimal decompress");
    assert_eq!(rt, min_jpg);

    // Recovery after invalid input
    assert!(convert(b"INVALID", &opts).is_err());
    assert_eq!(convert(&pjg, &opts).expect("recover after error"), min_jpg);

    // TC5: valid 256-symbol depth-16 AC Huffman table (262 internal nodes)
    let mut jpg256 = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    jpg256.extend(std::iter::repeat_n(16u8, 64));
    jpg256.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00,
        0xFF, 0xC4, 0x01, 0x13, 0x10,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0xFF,
    ]);
    jpg256.extend(0u8..=255);
    jpg256.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        0x00, 0x00,
        0xFF, 0xD9,
    ]);
    let pjg256 = convert(&jpg256, &opts).expect("256-sym compress");
    let rt256 = convert(&pjg256, &opts).expect("256-sym decompress");
    assert_eq!(rt256, jpg256);
}

#[test]
fn stage7_vga_640x480_and_bidirectional_discard_meta() {
    let vga_w = 640usize;
    let vga_h = 480usize;
    let vga_blocks = (vga_w / 8) * (vga_h / 8); // 4800 > 4096
    let mut vga_jpg = vec![0xFF, 0xD8];
    vga_jpg.extend_from_slice(b"\xff\xe0\x00\x10JFIF\x00\x01\x01\x01\x00\x48\x00\x48\x00\x00");
    vga_jpg.extend_from_slice(b"\xff\xfe\x00\x0cpackJPG-p4");
    vga_jpg.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
    vga_jpg.extend(std::iter::repeat_n(0x10u8, 64));
    vga_jpg.extend_from_slice(&[
        0xFF,
        0xC0,
        0x00,
        0x0B,
        0x08,
        (vga_h >> 8) as u8,
        (vga_h & 0xFF) as u8,
        (vga_w >> 8) as u8,
        (vga_w & 0xFF) as u8,
        0x01,
        0x01,
        0x11,
        0x00,
    ]);
    vga_jpg.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01]);
    vga_jpg.extend(std::iter::repeat_n(0x00u8, 16));
    vga_jpg.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01]);
    vga_jpg.extend(std::iter::repeat_n(0x00u8, 16));
    vga_jpg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
    vga_jpg.extend(std::iter::repeat_n(0x00u8, (vga_blocks * 2) / 8));
    vga_jpg.extend_from_slice(&[0xFF, 0xD9]);

    let strict = CodecOptions::default();
    let dm = CodecOptions {
        discard_meta: true,
        ..CodecOptions::default()
    };

    let vga_pjg = convert(&vga_jpg, &strict).expect("vga compress");
    let vga_rt = convert(&vga_pjg, &strict).expect("vga decompress");
    assert_eq!(vga_rt, vga_jpg);

    let dm_pjg = convert(&vga_jpg, &dm).expect("vga discard_meta compress");
    let dm_rt_from_dm = convert(&dm_pjg, &strict).expect("dm pjg decompress");
    assert!(!dm_rt_from_dm.windows(4).any(|w| w == b"JFIF"));
    assert!(!dm_rt_from_dm.windows(10).any(|w| w == b"packJPG-p4"));

    let stripped_from_pjg = convert(&vga_pjg, &dm).expect("vga discard_meta decompress");
    assert!(!stripped_from_pjg.windows(4).any(|w| w == b"JFIF"));
    assert!(!stripped_from_pjg.windows(10).any(|w| w == b"packJPG-p4"));
    assert_eq!(stripped_from_pjg, dm_rt_from_dm);
}

#[test]
fn td0_ta1_and_multithreaded_concurrency() {
    let jpg = make_td0_ta1_jpeg(12);
    let opts = CodecOptions::default();
    let d1 = convert_with_details(&jpg, &opts).expect("td0_ta1 compress");
    assert!(d1.warning.is_none());
    let rt = convert(&d1.output, &opts).expect("td0_ta1 decompress");
    assert_eq!(rt, jpg);

    let inputs: Arc<Vec<Vec<u8>>> = Arc::new((0..8).map(|i| make_td0_ta1_jpeg((i - 4) * 9)).collect());
    let failures = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::with_capacity(inputs.len());

    for t in 0..inputs.len() {
        let inputs = Arc::clone(&inputs);
        let failures = Arc::clone(&failures);
        handles.push(std::thread::spawn(move || {
            let src = &inputs[t];
            for _ in 0..12 {
                let Ok(pjg) = convert(src, &CodecOptions::default()) else {
                    failures.fetch_add(1, Ordering::Relaxed);
                    return;
                };
                let Ok(rt) = convert(&pjg, &CodecOptions::default()) else {
                    failures.fetch_add(1, Ordering::Relaxed);
                    return;
                };
                if &rt != src {
                    failures.fetch_add(1, Ordering::Relaxed);
                    return;
                }
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(failures.load(Ordering::Relaxed), 0);
}

#[test]
fn core_codec_regressions_solid_trailer_dqt16_custom_and_markers() {
    let strict = CodecOptions::default();
    let permissive = CodecOptions {
        error_tolerance: ErrorTolerance::Permissive,
        ..CodecOptions::default()
    };

    // 1. Solid 3072x3072 RGB 4:4:4 (>442,368 blocks)
    let mut solid_rgb = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    solid_rgb.extend(std::iter::repeat_n(16u8, 64));
    solid_rgb.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x11, 0x08, 0x0C, 0x00, 0x0C, 0x00, 0x03,
        0x01, 0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x00, 0x03, 0x00, 0x00, 0x3F, 0x00,
    ]);
    solid_rgb.extend(std::iter::repeat_n(0x00u8, 110_592));
    solid_rgb.extend_from_slice(&[0xFF, 0xD9]);
    let solid_pjg = convert(&solid_rgb, &strict).expect("solid 3072x3072 compress");
    assert!(solid_pjg.len() < 4096);
    assert_eq!(convert(&solid_pjg, &strict).unwrap(), solid_rgb);

    // Direct jpg_setup_imginfo with from_pjg = true and stream_bytes = 0 allows >65536 blocks
    let mut hdr_ctx = CodecContext::new(&strict);
    jpg_setup_imginfo(
        &solid_rgb[2..2 + 69 + 19],
        0,
        0,
        &mut hdr_ctx.geom,
        &mut hdr_ctx.scan,
        &mut hdr_ctx.coeffs,
        &mut hdr_ctx.settings,
        &mut WarningState::default(),
        true,
        StageId::ReadJpeg,
    )
    .expect("jpg_setup_imginfo from_pjg");
    assert_eq!(hdr_ctx.geom.cmpnfo[0].bc, 147_456);

    // 2. 320 KB zero-filled trailer
    let mut jpg_trailer = make_td0_ta1_jpeg(3);
    jpg_trailer.extend(std::iter::repeat_n(0x00u8, 320 * 1024));
    let pjg_trailer = convert(&jpg_trailer, &strict).expect("320KB trailer compress");
    assert!(pjg_trailer.len() < 1024);
    assert_eq!(convert(&pjg_trailer, &strict).unwrap(), jpg_trailer);

    // 3. 16-bit DQT (Pq=1, quant=50000) SOF1 16x16 JPEG
    let mut jpg16 = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x83, 0x10];
    for i in 0..64 {
        let q: u16 = if i == 0 { 16 } else { 50000 };
        jpg16.push((q >> 8) as u8);
        jpg16.push((q & 0xFF) as u8);
    }
    jpg16.extend_from_slice(&[
        0xFF, 0xC1, 0x00, 0x0B, 0x08, 0x00, 0x10, 0x00, 0x10, 0x01, 0x01, 0x11, 0x00,
    ]);
    jpg16.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x1F, 0x00]);
    jpg16.extend_from_slice(STD_HUFF_TABLES[0]);
    jpg16.extend_from_slice(&[0xFF, 0xC4, 0x00, (3 + STD_HUFF_TABLES[2].len()) as u8, 0x10]);
    jpg16.extend_from_slice(STD_HUFF_TABLES[2]);
    let mut dc_hc = HuffCodes::default();
    let mut ac_hc = HuffCodes::default();
    jpg_build_huffcodes(
        &STD_HUFF_TABLES[0][..16],
        &STD_HUFF_TABLES[0][16..],
        Some(&mut dc_hc),
        None,
        None,
    );
    jpg_build_huffcodes(
        &STD_HUFF_TABLES[2][..16],
        &STD_HUFF_TABLES[2][16..],
        Some(&mut ac_hc),
        None,
        None,
    );
    let mut bw16 = BitWriter::new(1, 1 << 20);
    for _ in 0..4 {
        assert!(bw16.write_u16(dc_hc.cval[0], usize::from(dc_hc.clen[0])));
        for _ in 1..=15 {
            assert!(bw16.write_u16(ac_hc.cval[0x01], usize::from(ac_hc.clen[0x01])));
            assert!(bw16.write_bit(1));
        }
        assert!(bw16.write_u16(ac_hc.cval[0x00], usize::from(ac_hc.clen[0x00])));
    }
    let scan16 = bw16.into_bytes().unwrap();
    jpg16.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
    for b in scan16 {
        jpg16.push(b);
        if b == 0xFF {
            jpg16.push(0x00);
        }
    }
    jpg16.extend_from_slice(&[0xFF, 0xD9]);
    let pjg16 = convert(&jpg16, &strict).expect("SOF1 16-bit DQT compress");
    assert_eq!(convert(&pjg16, &strict).unwrap(), jpg16);

    // 4. Custom settings header vs standard header
    let base_jpg = make_td0_ta1_jpeg(19);
    let custom_opts = CodecOptions {
        custom_settings: Some(CustomSettings {
            nois_trs: [2; 4],
            segm_cnt: [25; 4],
        }),
        ..CodecOptions::default()
    };
    let custom_pjg = compress(&base_jpg, &custom_opts).expect("custom compress");
    assert_eq!(custom_pjg[2], 0x00);
    let std_pjg = compress(&base_jpg, &strict).expect("std compress");
    assert_eq!(std_pjg[2], 25);
    assert_eq!(decompress(&custom_pjg, &strict).unwrap(), base_jpg);
    assert_eq!(decompress(&std_pjg, &strict).unwrap(), base_jpg);

    // 5. Progressive AC refinement scan referencing missing AC table rejected cleanly
    let mut bad_prog = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    bad_prog.extend(std::iter::repeat_n(16u8, 64));
    bad_prog.extend_from_slice(&[
        0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x02, 0x01, 0x3F, 0x10, 0x00,
        0xFF, 0xD9,
    ]);
    assert!(convert(&bad_prog, &permissive).is_err());

    // 6. Unknown marker FF F0 under permissive, strict round-trip back to original
    let mut quirky = make_td0_ta1_jpeg(7);
    quirky.splice(2..2, [0xFF, 0xF0, 0x00, 0x04, b'A', b'B']);
    assert!(convert(&quirky, &strict).is_err());
    let q_pjg = convert(&quirky, &permissive).expect("quirky permissive compress");
    assert_eq!(convert(&q_pjg, &strict).unwrap(), quirky);

    // 7. Duplicate DHT filler symbol at length 16 under permissive, strict round-trip
    let mut dup_dht = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    dup_dht.extend(std::iter::repeat_n(16u8, 64));
    dup_dht.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xC4, 0x00, 0x15, 0x10, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01,
        0x00, 0x00,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        0x3F,
        0xFF, 0xD9,
    ]);
    assert!(convert(&dup_dht, &strict).is_err());
    let dup_pjg = convert(&dup_dht, &permissive).expect("dup dht permissive compress");
    assert_eq!(convert(&dup_pjg, &strict).unwrap(), dup_dht);

    // 8. dct_rescale overflow safety
    assert_eq!(dct_rescale(0), 0);
    assert_eq!(dct_rescale(4096), 1);
    assert_eq!(dct_rescale(-4096), -1);
    assert_eq!(dct_rescale(i32::MAX), 262_144);
    assert_eq!(dct_rescale(i32::MIN), -262_144);

    // 9. FF FF fill byte rejection, truncated huge-SOF rejection, and slow18_pjg rejection
    let mut fill_jpg = make_td0_ta1_jpeg(4);
    fill_jpg.insert(2, 0xFF);
    assert!(convert(&fill_jpg, &permissive).is_err());

    let mut trunc_huge = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    trunc_huge.extend(std::iter::repeat_n(16u8, 64));
    trunc_huge.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x40, 0x00, 0x40, 0x00, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        0x00, 0x00,
        0xFF, 0xD9,
    ]);
    assert!(convert(&trunc_huge, &permissive).is_err());

    let slow18_pjg = [
        0x4A, 0x53, 0x19, 0xFA, 0xFF, 0x00, 0x1B, 0x01, 0x07,
        0xFF, 0xFF, 0xFF, 0x1B, 0x01, 0x00, 0x7F, 0x77, 0xFF,
    ];
    assert!(convert(&slow18_pjg, &strict).is_err());
}

#[test]
fn pass3_pass4_and_convergence_regressions() {
    let strict = CodecOptions::default();
    let permissive = CodecOptions {
        error_tolerance: ErrorTolerance::Permissive,
        ..CodecOptions::default()
    };

    // 1. AC-only 65535x2048 4x4 SOF2 rejected before allocating colldata
    let mut ac_only_sof2 = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    ac_only_sof2.extend(std::iter::repeat_n(16u8, 64));
    ac_only_sof2.extend_from_slice(&[
        0xFF, 0xC2, 0x00, 0x14, 0x08, 0x08, 0x00, 0xFF, 0xFF, 0x04,
        0x01, 0x44, 0x00, 0x02, 0x44, 0x00, 0x03, 0x44, 0x00, 0x04, 0x44, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xE0,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00,
        0, 0, 0, 0,
        0xFF, 0xD9,
    ]);
    assert!(convert(&ac_only_sof2, &strict).is_err());
    assert!(convert(&ac_only_sof2, &permissive).is_err());

    // 2. Leading + consecutive + trailing RST reconstruction in merge_jpeg
    let mut rst_jpg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    rst_jpg.extend(std::iter::repeat_n(8u8, 64));
    rst_jpg.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x10, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xDD, 0x00, 0x04, 0x00, 0x01,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        0xFF, 0xD0, 0x3F, 0xFF, 0xD1, 0xFF, 0xD2, 0x3F, 0xFF, 0xD3, 0xFF, 0xD9,
    ]);
    let mut ctx = CodecContext::new(&permissive);
    let mut warnings = WarningState::default();
    let mut reader = ByteReader::new(&rst_jpg);
    assert_eq!(reader.read_exact_slice(2), Some(&[0xFF, 0xD8][..]));
    read_jpeg(
        &mut reader,
        &mut ctx.bufs,
        &mut ctx.geom,
        &mut ctx.scan,
        &mut ctx.coeffs,
        &mut ctx.settings,
        &mut warnings,
    )
    .expect("read leading rst jpeg");
    assert!(warnings.message.is_some());
    assert!(!ctx.bufs.rstp.is_empty());
    assert_eq!(ctx.bufs.rstp[0], u32::MAX);
    let mut merged = Vec::new();
    merge_jpeg(&ctx.bufs, &mut merged).expect("merge leading rst jpeg");
    assert_eq!(merged, rst_jpg);

    // 3. Exact-sized hdrdata ending in 8-byte truncated SOS bounds safety
    for sof_marker in [0xC0u8, 0xC2u8] {
        let mut tctx = CodecContext::new(&strict);
        tctx.bufs.hdrdata = vec![0xFF, 0xDB, 0x00, 0x43, 0x00];
        tctx.bufs.hdrdata.extend(std::iter::repeat_n(16u8, 64));
        tctx.bufs.hdrdata.extend_from_slice(&[
            0xFF, sof_marker, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
            0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0xFF, 0xDA, 0x00, 0x06, 0x01, 0x01, 0x00, 0x00,
        ]);
        tctx.bufs.huffdata = vec![0x00];
        let mut tw = WarningState::default();
        let res = jpg_setup_imginfo(
            &tctx.bufs.hdrdata,
            tctx.bufs.huffdata.len(),
            0,
            &mut tctx.geom,
            &mut tctx.scan,
            &mut tctx.coeffs,
            &mut tctx.settings,
            &mut tw,
            false,
            StageId::DecodeJpeg,
        );
        if sof_marker == 0xC2 {
            assert!(res.is_err());
        } else {
            assert!(res.is_ok());
            assert!(decode_jpeg(
                &mut tctx.bufs,
                &mut tctx.geom,
                &mut tctx.scan,
                &mut tctx.coeffs,
                tctx.settings.err_tol,
                &mut tw,
            )
            .is_err());
        }
    }

    // 4. 576x576 (>4096 blocks = 5,184 blocks) round-trip
    let k_dim = 576usize;
    let k_blocks = (k_dim / 8) * (k_dim / 8);
    let mut big_jpg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    big_jpg.extend(std::iter::repeat_n(16u8, 64));
    big_jpg.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, (k_dim >> 8) as u8, (k_dim & 0xFF) as u8,
        (k_dim >> 8) as u8, (k_dim & 0xFF) as u8, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
    ]);
    big_jpg.extend(std::iter::repeat_n(0x00u8, (k_blocks * 2) / 8));
    big_jpg.extend_from_slice(&[0xFF, 0xD9]);
    let big_pjg = convert(&big_jpg, &strict).expect("576x576 compress");
    assert_eq!(convert(&big_pjg, &strict).unwrap(), big_jpg);

    // 5. pack_pjg rejects L_1 > 2 DHT and recode_jpeg rejects duplicate progressive SOS in crafted PJG
    let mut prog_jpg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    prog_jpg.extend(std::iter::repeat_n(8u8, 64));
    prog_jpg.extend_from_slice(&[
        0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x7F,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00, 0x7F,
        0xFF, 0xD9,
    ]);
    let mut pctx = CodecContext::new(&strict);
    let mut pw = WarningState::default();
    let mut prdr = ByteReader::new(&prog_jpg);
    prdr.read_exact_slice(2).unwrap();
    read_jpeg(
        &mut prdr,
        &mut pctx.bufs,
        &mut pctx.geom,
        &mut pctx.scan,
        &mut pctx.coeffs,
        &mut pctx.settings,
        &mut pw,
    )
    .unwrap();
    decode_jpeg(
        &mut pctx.bufs,
        &mut pctx.geom,
        &mut pctx.scan,
        &mut pctx.coeffs,
        pctx.settings.err_tol,
        &mut pw,
    )
    .unwrap();
    check_value_range(&pctx.geom, &pctx.coeffs).unwrap();
    adapt_icos(&pctx.geom, &mut pctx.idct);
    predict_dc(&pctx.geom, &pctx.idct, &mut pctx.coeffs);
    calc_zdst_lists(&pctx.geom, &mut pctx.coeffs);

    let clean_hdr = pctx.bufs.hdrdata.clone();
    for i in 0..pctx.bufs.hdrdata.len().saturating_sub(5) {
        if pctx.bufs.hdrdata[i] == 0xFF && pctx.bufs.hdrdata[i + 1] == 0xC4 {
            pctx.bufs.hdrdata[i + 5] = 5;
            break;
        }
    }
    let mut bad_out = Vec::new();
    assert!(pack_pjg(
        &mut pctx.bufs,
        &pctx.geom,
        &mut pctx.coeffs,
        &pctx.settings,
        &mut bad_out,
    )
    .is_err());

    pctx.bufs.hdrdata = clean_hdr;
    pctx.bufs
        .hdrdata
        .extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00]);
    let mut crafted_pjg = Vec::new();
    pack_pjg(
        &mut pctx.bufs,
        &pctx.geom,
        &mut pctx.coeffs,
        &pctx.settings,
        &mut crafted_pjg,
    )
    .unwrap();
    assert!(convert(&crafted_pjg, &permissive).is_err());

    // 6. Truncated Scan 1 (512x528, peof > 65536) Variant A pass + Variant B fail under permissive
    let mut trunc_multi = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    trunc_multi.extend(std::iter::repeat_n(8u8, 64));
    trunc_multi.extend_from_slice(&[
        0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x02, 0x00, 0x02, 0x10, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x10,
        0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
    ]);
    trunc_multi.extend(std::iter::repeat_n(0x00u8, 66));

    let mut valid_trunc = trunc_multi.clone();
    valid_trunc.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00,
        0x00, 0xFF, 0xD9,
    ]);
    let pjg_trunc = convert(&valid_trunc, &permissive).expect("valid_trunc compress");
    assert!(convert(&pjg_trunc, &permissive).is_ok());

    let mut bad_trunc = trunc_multi;
    bad_trunc.extend_from_slice(&[
        0xFF, 0xC4, 0x00, 0x18, 0x10,
        0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0x00, 0x01, 0x02, 0x03, 0x04,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00,
        0x00, 0xFF, 0xD9,
    ]);
    assert!(convert(&bad_trunc, &permissive).is_err());

    // 7. Custom nois_trs = 10 + segm_cnt = 12 round-trip
    let src7 = make_td0_ta1_jpeg(7);
    let custom10 = CodecOptions {
        custom_settings: Some(CustomSettings {
            nois_trs: [10; 4],
            segm_cnt: [12; 4],
        }),
        ..CodecOptions::default()
    };
    let pjg10 = compress(&src7, &custom10).expect("nois_trs=10 compress");
    assert_eq!(convert(&pjg10, &strict).unwrap(), src7);

    // 8. Inflated DRI (Lr=6) and SOS (Ls=10) rejected under permissive
    let mut bad_dri = make_td0_ta1_jpeg(3);
    bad_dri.splice(2..2, [0xFF, 0xDD, 0x00, 0x06, 0x00, 0x01, 0x00, 0x00]);
    assert!(convert(&bad_dri, &permissive).is_err());

    let mut bad_sos = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    bad_sos.extend(std::iter::repeat_n(16u8, 64));
    bad_sos.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xDA, 0x00, 0x0A, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0x00, 0x00,
        0x00, 0xFF, 0xD9,
    ]);
    assert!(convert(&bad_sos, &permissive).is_err());

    // 9. Convergence regressions: prog_eob0 strict, prog_sparse permissive, trailing RST crst=2 & 260
    let mut prog_eob0 = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    prog_eob0.extend(std::iter::repeat_n(8u8, 64));
    prog_eob0.extend_from_slice(&[
        0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x00, 0x10, 0x00, 0x10, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x0F,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00, 0x0F,
        0xFF, 0xD9,
    ]);
    let pjg_eob0 = convert(&prog_eob0, &strict).expect("prog_eob0 compress");
    assert_eq!(convert(&pjg_eob0, &strict).unwrap(), prog_eob0);

    let mut prog_sparse = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    prog_sparse.extend(std::iter::repeat_n(8u8, 64));
    prog_sparse.extend_from_slice(&[
        0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x00, 0x10, 0x00, 0x10, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x0F,
        0xFF, 0xC4, 0x00, 0x15, 0x10,
        0x01, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0x00, 0x30,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00, 0x0F,
        0xFF, 0xD9,
    ]);
    let pjg_sparse = convert(&prog_sparse, &permissive).expect("prog_sparse compress");
    assert_eq!(convert(&pjg_sparse, &permissive).unwrap(), prog_sparse);

    let make_trailing_rst_jpg = |trailing_rst_count: usize| {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
        v.extend(std::iter::repeat_n(16u8, 64));
        v.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x10, 0x01, 0x01, 0x11, 0x00,
            0xFF, 0xDD, 0x00, 0x04, 0x00, 0x01,
            0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
            0x3F, 0xFF, 0xD0, 0x3F,
        ]);
        for r in 0..trailing_rst_count {
            v.push(0xFF);
            v.push(0xD0 + ((r + 1) & 7) as u8);
        }
        v.extend_from_slice(&[0xFF, 0xD9]);
        v
    };

    let tr2_jpg = make_trailing_rst_jpg(2);
    let tr2_pjg = convert(&tr2_jpg, &strict).expect("crst=2 compress");
    assert_eq!(convert(&tr2_pjg, &strict).unwrap(), tr2_jpg);

    let tr260_jpg = make_trailing_rst_jpg(260);
    assert!(convert(&tr260_jpg, &strict).is_err());
    let tr260_pjg = convert(&tr260_jpg, &permissive).expect("crst=260 permissive compress");
    let tr260_rt = convert(&tr260_pjg, &permissive).expect("crst=260 permissive decompress");
    assert_eq!(tr260_rt.len(), make_trailing_rst_jpg(255).len());
}

#[test]
fn convert_verified_discard_meta_and_custom_settings_regressions() {
    use packjpg::{convert_verified, CodecOptions, CustomSettings, ErrorTolerance, Format};

    let base = make_td0_ta1_jpeg(5);
    let mut with_com = vec![0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x06, b'a', b'b', b'c', b'd'];
    with_com.extend_from_slice(&base[2..]);

    let dm_opts = CodecOptions {
        discard_meta: true,
        error_tolerance: ErrorTolerance::Strict,
        custom_settings: None,
    };
    let res_c = convert_verified(&with_com, &dm_opts).expect("verified dm compress");
    assert_eq!(res_c.format, Format::Jpg);

    let full_pjg = convert(&with_com, &CodecOptions::default()).unwrap();
    let res_d = convert_verified(&full_pjg, &dm_opts).expect("verified dm decompress");
    assert_eq!(res_d.format, Format::Pjg);
    assert_eq!(res_d.output, base);

    let custom_opts = CodecOptions {
        discard_meta: false,
        error_tolerance: ErrorTolerance::Strict,
        custom_settings: Some(CustomSettings {
            nois_trs: [4, 6, 8, 10],
            segm_cnt: [1, 15, 33, 49],
        }),
    };
    let custom_pjg = convert(&base, &custom_opts).unwrap();
    let res_custom_d =
        convert_verified(&custom_pjg, &CodecOptions::default()).expect("verified custom decompress");
    assert_eq!(res_custom_d.output, base);
}

#[test]
fn t81_and_j_hardening_regressions() {
    use packjpg::jpeg_codec::{jpg_parse_dht_counts, jpg_parse_jfif};
    use packjpg::{convert_verified, CodecOptions, ErrorTolerance};

    let strict = CodecOptions::default();
    let permissive = CodecOptions {
        error_tolerance: ErrorTolerance::Permissive,
        ..CodecOptions::default()
    };
    let dm = CodecOptions {
        discard_meta: true,
        ..CodecOptions::default()
    };

    // T81-1: valid progressive DC Al=13 -> Al=0 (DC=-1024) round-trips in strict mode; Al=14 rejected
    let mut al13 = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    al13.extend(std::iter::repeat_n(1u8, 64));
    al13.extend_from_slice(&[
        0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        // DC table 0: '0' -> sym 0, '10' -> sym 1
        0xFF, 0xC4, 0x00, 0x15, 0x00,
        1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00, 0x01,
        // AC table 0: '0' -> EOB0
        0xFF, 0xC4, 0x00, 0x14, 0x10,
        1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        // Initial DC scan: Ah=0, Al=13, val=-1 ('10' + '0' -> 0x9F)
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x0D, 0x9F,
    ]);
    for al in (0u8..13).rev() {
        let ah = al + 1;
        let bit_byte = if al >= 10 { 0xFF } else { 0x7F };
        al13.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, (ah << 4) | al]);
        if bit_byte == 0xFF {
            al13.extend_from_slice(&[0xFF, 0x00]);
        } else {
            al13.push(bit_byte);
        }
    }
    al13.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00, 0x7F, 0xFF, 0xD9]);
    let al13_res = convert_verified(&al13, &strict).expect("T81-1 Al=13 roundtrip");
    assert!(al13_res.warning.is_none());

    // T81-2: sparse {EOB0, EOB2} encoding EOB0+EOB0 passes strict; dense {EOB0, EOB1} still warns
    let make_eob_pair = |sym1: u8| {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
        v.extend(std::iter::repeat_n(8u8, 64));
        v.extend_from_slice(&[
            0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x10, 0x01, 0x01, 0x11, 0x00,
            0xFF, 0xC4, 0x00, 0x14, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x3F,
            0xFF, 0xC4, 0x00, 0x15, 0x10, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00, sym1,
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00, 0x3F,
            0xFF, 0xD9,
        ]);
        v
    };
    let sparse_ok = convert_verified(&make_eob_pair(0x20), &strict).expect("T81-2 sparse strict");
    assert!(sparse_ok.warning.is_none());
    assert!(convert(&make_eob_pair(0x10), &strict).is_err());
    let dense_warn = convert_with_details(&make_eob_pair(0x10), &permissive).unwrap();
    assert_eq!(
        dense_warn.warning.as_deref(),
        Some("reconstruction of inefficient coding not supported")
    );

    // T81-3: DQT redefined between scans preserves Q=1 for DC=500; DQT only after scan 0 fails
    let mut dqt_redef = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    dqt_redef.extend(std::iter::repeat_n(1u8, 64));
    dqt_redef.extend_from_slice(&[
        0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x09,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x7D, 0x3F,
        0xFF, 0xDB, 0x00, 0x43, 0x00,
    ]);
    dqt_redef.extend(std::iter::repeat_n(255u8, 64));
    dqt_redef.extend_from_slice(&[
        0xFF, 0xC4, 0x00, 0x14, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00, 0x7F,
        0xFF, 0xD9,
    ]);
    assert!(convert_verified(&dqt_redef, &strict).is_ok());

    let mut dqt_after = vec![
        0xFF, 0xD8,
        0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x7F,
        0xFF, 0xDB, 0x00, 0x43, 0x00,
    ];
    dqt_after.extend(std::iter::repeat_n(16u8, 64));
    dqt_after.extend_from_slice(&[
        0xFF, 0xC4, 0x00, 0x14, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00, 0x7F,
        0xFF, 0xD9,
    ]);
    assert!(convert(&dqt_after, &permissive).is_err());

    // T81-4: unused DAC marker accepted in strict mode; odd-length DAC rejected
    let mut with_dac = make_minimal_jpeg();
    with_dac.splice(2..2, [0xFF, 0xCC, 0x00, 0x04, 0x00, 0x10]);
    assert!(convert_verified(&with_dac, &strict).unwrap().warning.is_none());
    let mut bad_dac = make_minimal_jpeg();
    bad_dac.splice(2..2, [0xFF, 0xCC, 0x00, 0x03, 0x00]);
    assert!(convert(&bad_dac, &permissive).is_err());

    // T81-5: >10 blocks/MCU interleaved SOS, out-of-order SOS, and all-1s DHT rejected
    let mut bad_mcu = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    bad_mcu.extend(std::iter::repeat_n(16u8, 64));
    bad_mcu.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x10, 0x00, 0x10, 0x03,
        0x01, 0x22, 0x00, 0x02, 0x22, 0x00, 0x03, 0x22, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x00, 0x03, 0x00, 0x00, 0x3F, 0x00,
        0x00, 0x00, 0xFF, 0xD9,
    ]);
    assert!(convert(&bad_mcu, &permissive).is_err());

    let mut bad_order = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    bad_order.extend(std::iter::repeat_n(16u8, 64));
    bad_order.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x08, 0x00, 0x08, 0x03,
        0x01, 0x11, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x03, 0x00, 0x02, 0x00, 0x01, 0x00, 0x00, 0x3F, 0x00,
        0x00, 0xFF, 0xD9,
    ]);
    assert!(convert(&bad_order, &permissive).is_err());

    assert_eq!(jpg_parse_dht_counts(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), None);
    assert_eq!(jpg_parse_dht_counts(&[1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2]), None);
    assert_eq!(
        jpg_parse_dht_counts(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 255]),
        Some(256)
    );

    // J-1: forbidden 0xFF 0x00 / 0x01 / 0xFF rejected by jpg_parse_jfif and decompress (both modes)
    let base_jpg = make_minimal_jpeg();
    for m in [0x00u8, 0x01, 0xFF] {
        let mut g = packjpg::context::ImageGeometry::default();
        let mut s = packjpg::context::ScanParams::default();
        let mut w = WarningState::default();
        assert!(jpg_parse_jfif(&mut g, &mut s, None, &mut w, &[0xFF, m, 0x00, 0x02], true, StageId::UnpackPjg).is_err());
        assert!(jpg_parse_jfif(&mut g, &mut s, None, &mut w, &[0xFF, m, 0x00, 0x02], false, StageId::DecodeJpeg).is_err());

        let mut ctx = CodecContext::new(&strict);
        let mut r = ByteReader::new(&base_jpg[2..]);
        read_jpeg(&mut r, &mut ctx.bufs, &mut ctx.geom, &mut ctx.scan, &mut ctx.coeffs, &mut ctx.settings, &mut w).unwrap();
        let mut hdr = vec![0xFF, m, 0x00, 0x02];
        hdr.extend_from_slice(&ctx.bufs.hdrdata);
        ctx.bufs.hdrdata = hdr;
        check_value_range(&ctx.geom, &ctx.coeffs).unwrap();
        calc_zdst_lists(&ctx.geom, &mut ctx.coeffs);
        let mut pjg = Vec::new();
        pack_pjg(&mut ctx.bufs, &ctx.geom, &mut ctx.coeffs, &ctx.settings, &mut pjg).unwrap();
        assert!(decompress(&pjg, &strict).is_err());
        assert!(decompress(&pjg, &dm).is_err());
    }

    // J-2: LEADING_RST_SENTINEL stays scoped to its own scan in merge_jpeg
    for (s0, s1) in [
        (&[0x7Fu8][..], &[0xFFu8, 0xD0, 0x7E][..]),
        (&[0xFFu8, 0xD0, 0x7F][..], &[0xFFu8, 0xD0, 0x7E][..]),
    ] {
        let mut j2 = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
        j2.extend(std::iter::repeat_n(16u8, 64));
        j2.extend_from_slice(&[
            0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
            0xFF, 0xC4, 0x00, 0x14, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
            0xFF, 0xC4, 0x00, 0x14, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
        ]);
        j2.extend_from_slice(s0);
        j2.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x01, 0x3F, 0x00]);
        j2.extend_from_slice(s1);
        j2.extend_from_slice(&[0xFF, 0xD9]);
        let mut ctx = CodecContext::new(&permissive);
        let mut w = WarningState::default();
        let mut r = ByteReader::new(&j2[2..]);
        read_jpeg(&mut r, &mut ctx.bufs, &mut ctx.geom, &mut ctx.scan, &mut ctx.coeffs, &mut ctx.settings, &mut w).unwrap();
        let mut merged = Vec::new();
        merge_jpeg(&ctx.bufs, &mut merged).unwrap();
        assert_eq!(merged, j2);
    }

    // J-5: jpg_setup_imginfo resets ImageGeometry on reuse
    let mut hdr1 = vec![0xFF, 0xDB, 0x00, 0x43, 0x00];
    hdr1.extend(std::iter::repeat_n(16u8, 64));
    hdr1.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x22, 0x00]);
    let hdr_no_dqt = [0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00];
    let mut hdr_1x1 = vec![0xFF, 0xDB, 0x00, 0x43, 0x00];
    hdr_1x1.extend(std::iter::repeat_n(16u8, 64));
    hdr_1x1.extend_from_slice(&hdr_no_dqt);
    let mut rctx = CodecContext::new(&strict);
    let mut rw = WarningState::default();
    jpg_setup_imginfo(&hdr1, 10, 100, &mut rctx.geom, &mut rctx.scan, &mut rctx.coeffs, &mut rctx.settings, &mut rw, false, StageId::ReadJpeg).unwrap();
    assert_eq!((rctx.geom.max_h_samp, rctx.geom.max_v_samp), (2, 2));
    assert!(jpg_setup_imginfo(&hdr_no_dqt, 10, 100, &mut rctx.geom, &mut rctx.scan, &mut rctx.coeffs, &mut rctx.settings, &mut rw, false, StageId::ReadJpeg).is_err());
    jpg_setup_imginfo(&hdr_1x1, 10, 100, &mut rctx.geom, &mut rctx.scan, &mut rctx.coeffs, &mut rctx.settings, &mut rw, false, StageId::ReadJpeg).unwrap();
    assert_eq!((rctx.geom.max_h_samp, rctx.geom.max_v_samp), (1, 1));
}


