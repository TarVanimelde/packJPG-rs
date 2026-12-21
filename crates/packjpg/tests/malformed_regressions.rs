use std::io::Read;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use flate2::read::ZlibDecoder;
use packjpg::{convert, probe_format, CodecOptions, ErrorTolerance, Format};
use serde::Deserialize;

#[derive(Deserialize)]
struct GoldenSubset {
    cases: std::collections::BTreeMap<String, GoldenCase>,
}

#[derive(Deserialize)]
struct GoldenCase {
    jpg_zb64: String,
}

fn decode_case(name: &str) -> Vec<u8> {
    let corpus: GoldenSubset =
        serde_json::from_str(include_str!("fixtures/golden_corpus.json")).unwrap();
    let b64 = &corpus.cases[name].jpg_zb64;
    let compressed = BASE64.decode(b64).unwrap();
    let mut decoder = ZlibDecoder::new(compressed.as_slice());
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).unwrap();
    out
}

fn repeat(byte: u8, count: usize) -> Vec<u8> {
    vec![byte; count]
}

fn concat(parts: &[&[u8]]) -> Vec<u8> {
    let total = parts.iter().map(|p| p.len()).sum();
    let mut out = Vec::with_capacity(total);
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

#[test]
fn stage5_malformed_inputs_reject_cleanly() {
    let q64 = repeat(0x10, 64);
    let z14 = repeat(0x00, 14);
    let z15 = repeat(0x00, 15);
    let range16: Vec<u8> = (0u8..16).collect();
    let mut dqt_zero_entry = vec![0xFF, 0xDB, 0x00, 0x43, 0x00, 0x10, 0x10, 0x10, 0x10, 0x10, 0x00];
    dqt_zero_entry.extend(repeat(0x10, 58));

    let malformed: Vec<(&str, Vec<u8>)> = vec![
        ("empty.jpg", vec![]),
        ("soi_only.jpg", vec![0xFF, 0xD8]),
        (
            "trunc_app0.jpg",
            b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01".to_vec(),
        ),
        (
            "sof_qt64.jpg",
            b"\xff\xd8\xff\xc0\x00\x0b\x08\x00\x08\x00\x08\x01\x01\x11\x40\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9".to_vec(),
        ),
        (
            "sof_short.jpg",
            b"\xff\xd8\xff\xc0\x00\x05\x08\x00\x08\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9".to_vec(),
        ),
        (
            "sof_zero_dim.jpg",
            b"\xff\xd8\xff\xc0\x00\x0b\x08\x00\x00\x00\x08\x01\x01\x11\x00\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9".to_vec(),
        ),
        (
            "sof_bad_sf15.jpg",
            concat(&[
                b"\xff\xd8\xff\xdb\x00\x43\x00",
                &q64,
                b"\xff\xc0\x00\x0b\x08\x00\x08\x00\x08\x01\x01\xf1\x00\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9",
            ]),
        ),
        (
            "sof_dup_jid.jpg",
            concat(&[
                b"\xff\xd8\xff\xdb\x00\x43\x00",
                &q64,
                b"\xff\xc0\x00\x0e\x08\x00\x08\x00\x08\x02\x01\x11\x00\x01\x11\x00\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9",
            ]),
        ),
        (
            "sof_duplicate_marker.jpg",
            concat(&[
                b"\xff\xd8\xff\xdb\x00\x43\x00",
                &q64,
                b"\xff\xc0\x00\x0b\x08\x00\x08\x00\x08\x01\x01\x11\x00\xff\xc0\x00\x0b\x08\x00\x08\x00\x08\x01\x01\x11\x00\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9",
            ]),
        ),
        (
            "sof_65535_oom.jpg",
            concat(&[
                b"\xff\xd8\xff\xdb\x00\x43\x00",
                &q64,
                b"\xff\xc0\x00\x14\x08\xff\xff\xff\xff\x04\x01\x44\x00\x02\x44\x00\x03\x44\x00\x04\x44\x00\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9",
            ]),
        ),
        (
            "dht_kraft_overflow.jpg",
            concat(&[
                b"\xff\xd8\xff\xdb\x00\x43\x00",
                &q64,
                b"\xff\xc0\x00\x0b\x08\x00\x08\x00\x08\x01\x01\x11\x00\xff\xc4\x00\x23\x00\x10",
                &z15,
                &range16,
                b"\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9",
            ]),
        ),
        (
            "sos_dup_cmp.jpg",
            concat(&[
                b"\xff\xd8\xff\xdb\x00\x43\x00",
                &q64,
                b"\xff\xc0\x00\x0e\x08\x00\x08\x00\x08\x02\x01\x11\x00\x02\x11\x00\xff\xda\x00\x0a\x02\x01\x00\x01\x00\x00\x3f\x00\x00\xff\xd9",
            ]),
        ),
        (
            "dri_short.jpg",
            b"\xff\xd8\xff\xdd\x00\x03\x00\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9".to_vec(),
        ),
        (
            "dqt_short.jpg",
            concat(&[b"\xff\xd8\xff\xdb\x00\x10", &z14, b"\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9"]),
        ),
        (
            "dht_short.jpg",
            concat(&[b"\xff\xd8\xff\xc4\x00\x10", &z14, b"\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9"]),
        ),
        (
            "sos_short.jpg",
            b"\xff\xd8\xff\xc0\x00\x0b\x08\x00\x08\x00\x08\x01\x01\x11\x00\xff\xda\x00\x04\x01\x00\x00\xff\xd9".to_vec(),
        ),
        (
            "rst_in_hdr.jpg",
            b"\xff\xd8\xff\xd0\x00\x04\x00\x00\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9".to_vec(),
        ),
        (
            "dqt_zero_entry.jpg",
            concat(&[
                b"\xff\xd8",
                &dqt_zero_entry,
                b"\xff\xc0\x00\x0b\x08\x00\x08\x00\x08\x01\x01\x11\x00\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00\x00\xff\xd9",
            ]),
        ),
        ("pjg_magic_only.pjg", b"JS".to_vec()),
        ("pjg_trunc_hdr.pjg", b"JS\x00\x01\x02".to_vec()),
        ("pjg_bad_ver.pjg", b"JS\x18".to_vec()),
        ("pjg_bad_hcode.pjg", b"JS\x05".to_vec()),
        (
            "pjg_bad_custom_settings.pjg",
            b"JS\x00\xff\xff\xff\xff\x00\x00\x00\x00\x19\x00\x00\x00\x00".to_vec(),
        ),
        (
            "pjg_corrupt_ari.pjg",
            concat(&[b"JS\x19", &repeat(0xFF, 64)]),
        ),
        (
            "pjg_zero_bomb.pjg",
            concat(&[b"JS\x19", &repeat(0x00, 32)]),
        ),
        ("pjg_eof_spin.pjg", b"JS\x19\x80".to_vec()),
    ];

    let strict = CodecOptions::default();
    let permissive = CodecOptions {
        error_tolerance: ErrorTolerance::Permissive,
        ..CodecOptions::default()
    };

    for (name, payload) in &malformed {
        assert!(
            convert(payload, &strict).is_err(),
            "expected strict error for {name}"
        );
        if *name != "sof_qt64.jpg" {
            // None of these are valid even under permissive, except let's verify all strict rejects cleanly;
            // specifically verify no panics under permissive either.
            let _ = convert(payload, &permissive);
        }
    }

    // 27. Non-injective sequential AC 0x30 symbol
    let raw_440 = decode_case("ycbcr_440_16x32");
    let pos = raw_440
        .windows(4)
        .position(|w| w == b"\x12\x21\x31\x41")
        .expect("target sequence in ycbcr_440_16x32");
    let mut mut_0x30 = raw_440.clone();
    mut_0x30[pos + 2] = 0x30;
    assert!(
        convert(&mut_0x30, &strict).is_err(),
        "seq_ac_0x30 must be rejected"
    );

    // 28. Mixed padbits in gray_15x17: strict fails, permissive succeeds + warning
    let mut mixed_pad = decode_case("gray_15x17");
    let n = mixed_pad.len();
    assert_eq!(&mixed_pad[n - 2..], b"\xff\xd9");
    if mixed_pad[n - 3] == 0x00 && mixed_pad[n - 4] == 0xFF {
        mixed_pad[n - 4] ^= 0x01;
    } else {
        mixed_pad[n - 3] ^= 0x01;
    }
    assert!(
        convert(&mixed_pad, &strict).is_err(),
        "mixed padbits must fail strict"
    );
    let perm_details =
        packjpg::convert_with_details(&mixed_pad, &permissive).expect("mixed padbits allowed under permissive");
    assert!(
        perm_details.warning.is_some(),
        "mixed padbits should record a warning"
    );
    let perm_rt = convert(&perm_details.output, &permissive).expect("mixed padbits decompress");
    assert_eq!(perm_rt.len(), mixed_pad.len());
    // Decompressed canonicalized JPEG should now pass strict mode cleanly
    assert!(convert(&perm_rt, &strict).is_ok());

    // 29. Exact byte-aligned Huffman scan (padbit == -1) round-trips bit-identically
    let z12 = repeat(0x00, 12);
    let byte_aligned_jpg = concat(&[
        b"\xff\xd8",
        b"\xff\xdb\x00\x43\x00",
        &q64,
        b"\xff\xc0\x00\x0b\x08\x00\x08\x00\x08\x01\x01\x11\x00",
        b"\xff\xc4\x00\x14\x00\x00\x00\x00\x01",
        &z12,
        b"\x00",
        b"\xff\xc4\x00\x14\x10\x00\x00\x00\x01",
        &z12,
        b"\x00",
        b"\xff\xda\x00\x08\x01\x01\x00\x00\x3f\x00",
        b"\x00",
        b"\xff\xd9",
    ]);
    let aligned_pjg = convert(&byte_aligned_jpg, &strict).expect("byte-aligned compress");
    let aligned_rt = convert(&aligned_pjg, &strict).expect("byte-aligned decompress");
    assert_eq!(aligned_rt, byte_aligned_jpg);
}

#[test]
fn short_empty_unknown_and_truncated_api_inputs() {
    let strict = CodecOptions::default();
    let permissive = CodecOptions {
        error_tolerance: ErrorTolerance::Permissive,
        ..CodecOptions::default()
    };

    for bad in [
        &b""[..],
        &b"\xFF"[..],
        &b"J"[..],
        &b"NOT_JPG!"[..],
        &b"\x89PNG\r\n\x1A\n"[..],
    ] {
        assert_eq!(probe_format(bad), Format::Unknown);
        let err = convert(bad, &strict).expect_err("should reject unknown/short");
        assert_eq!(err.errorlevel(), 2);
        assert!(convert(bad, &permissive).is_err());
    }

    let trunc_sof = [0xFFu8, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08];
    assert_eq!(probe_format(&trunc_sof), Format::Jpg);
    assert!(convert(&trunc_sof, &strict).is_err());
    assert!(convert(&trunc_sof, &permissive).is_err());
}

#[test]
fn adversarial_jpeg_and_pjg_hardening() {
    let strict = CodecOptions::default();
    let permissive = CodecOptions {
        error_tolerance: ErrorTolerance::Permissive,
        ..CodecOptions::default()
    };
    let dm_strict = CodecOptions {
        discard_meta: true,
        ..CodecOptions::default()
    };

    let build_min_1cmp_jpeg = |dqt16_vals: Option<[u16; 64]>, extra_prefix: &[u8], sof_marker: u8, sos_tail: [u8; 3], dri: Option<u16>, entropy: &[u8]| -> Vec<u8> {
        let mut jpg = vec![0xFF, 0xD8];
        jpg.extend_from_slice(extra_prefix);
        if let Some(vals) = dqt16_vals {
            jpg.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x83, 0x10]);
            for v in vals {
                jpg.extend_from_slice(&v.to_be_bytes());
            }
        } else {
            jpg.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
            jpg.extend(std::iter::repeat_n(0x08u8, 64));
        }
        jpg.extend_from_slice(&[
            0xFF, sof_marker, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        ]);
        for tc_th in [0x00u8, 0x10] {
            jpg.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, tc_th, 1]);
            jpg.extend(std::iter::repeat_n(0x00u8, 15));
            jpg.push(0x00);
        }
        if let Some(interval) = dri {
            jpg.extend_from_slice(&[0xFF, 0xDD, 0x00, 0x04]);
            jpg.extend_from_slice(&interval.to_be_bytes());
        }
        jpg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00]);
        jpg.extend_from_slice(&sos_tail);
        jpg.extend_from_slice(entropy);
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        jpg
    };

    // 1. 16-bit DQT boundary values [1, 2047, 2048, 4095, 4096, 65535] valid roundtrip vs zero rejection
    let mut edge_dqt = [1u16; 64];
    edge_dqt[0] = 65535;
    edge_dqt[1] = 2047;
    edge_dqt[2] = 2048;
    edge_dqt[3] = 4095;
    edge_dqt[4] = 4096;
    edge_dqt[63] = 1;
    let valid_16bit = build_min_1cmp_jpeg(Some(edge_dqt), &[], 0xC0, [0x00, 0x3F, 0x00], None, &[0x00]);
    let pjg_16 = convert(&valid_16bit, &strict).expect("16-bit edge DQT compress");
    let rt_16 = convert(&pjg_16, &strict).expect("16-bit edge DQT decompress");
    assert_eq!(rt_16, valid_16bit);

    let mut zero_dc_16 = edge_dqt;
    zero_dc_16[0] = 0;
    let bad_zero_dc_16 = build_min_1cmp_jpeg(Some(zero_dc_16), &[], 0xC0, [0x00, 0x3F, 0x00], None, &[0x00]);
    assert!(convert(&bad_zero_dc_16, &strict).is_err());

    let mut zero_ac_16 = edge_dqt;
    zero_ac_16[37] = 0;
    let bad_zero_ac_16 = build_min_1cmp_jpeg(Some(zero_ac_16), &[], 0xC0, [0x00, 0x3F, 0x00], None, &[0x00]);
    assert!(convert(&bad_zero_ac_16, &strict).is_err());

    // 2. Invalid progressive SOS parameter matrix
    let bad_sos_params: &[[u8; 3]] = &[
        [0x05, 0x01, 0x00], // Ss > Se
        [0x00, 0x3F, 0x00], // progressive Ss==0 && Se==63
        [0x01, 0x3F, 0xE0], // Ah = 14
        [0x01, 0x3F, 0x0E], // Al = 14
        [0x01, 0x3F, 0x12], // Al > Ah (Ah=1, Al=2)
    ];
    for &tail in bad_sos_params {
        let bad_prog = build_min_1cmp_jpeg(None, &[], 0xC2, tail, None, &[0x00]);
        assert!(convert(&bad_prog, &strict).is_err(), "bad prog SOS {tail:?} must reject");
        let _ = convert(&bad_prog, &permissive);
        assert!(convert(&bad_prog, &dm_strict).is_err());
    }
    // Ns = 0 and Ns = 5
    for bad_ns in [0u8, 5u8] {
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
        j.extend(std::iter::repeat_n(0x08u8, 64));
        j.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00]);
        j.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, bad_ns, 0x01, 0x00, 0x00, 0x3F, 0x00, 0x00, 0xFF, 0xD9]);
        assert!(convert(&j, &strict).is_err());
        assert!(convert(&j, &permissive).is_err());
    }

    // 3. 0xFF fill-byte storm before markers and DRI/RST mismatch
    let fill_storm = vec![0xFFu8; 4096];
    let storm_jpg = build_min_1cmp_jpeg(None, &fill_storm, 0xC0, [0x00, 0x3F, 0x00], None, &[0x00]);
    let _ = convert(&storm_jpg, &strict);
    let _ = convert(&storm_jpg, &permissive);

    let dri_zero = build_min_1cmp_jpeg(None, &[], 0xC0, [0x00, 0x3F, 0x00], Some(0), &[0x00]);
    let _ = convert(&dri_zero, &strict);
    let _ = convert(&dri_zero, &permissive);

    let dri_wrong_rst = build_min_1cmp_jpeg(None, &[], 0xC0, [0x00, 0x3F, 0x00], Some(1), &[0x00, 0xFF, 0xD3]);
    let _ = convert(&dri_wrong_rst, &strict);
    let _ = convert(&dri_wrong_rst, &permissive);

    // 4. Stacked 0x00 custom-settings PJG headers + invalid bounds + short arithmetic runs
    let bad_custom_cases: &[&[u8]] = &[
        b"JS\x00\x0b\x00\x00\x00\x01\x01\x01\x01\x19\x00", // nois_trs[0] == 11
        b"JS\x00\x00\x00\x00\x00\x00\x01\x01\x01\x19\x00", // segm_cnt[0] == 0
        b"JS\x00\x00\x00\x00\x00\x32\x01\x01\x01\x19\x00", // segm_cnt[0] == 50
    ];
    for &c in bad_custom_cases {
        assert!(convert(c, &strict).is_err());
        assert!(convert(c, &permissive).is_err());
    }

    let mut stacked_pjg = Vec::from(&b"JS"[..]);
    for _ in 0..100 {
        stacked_pjg.extend_from_slice(&[0x00, 6, 6, 6, 6, 10, 10, 10, 10]);
    }
    stacked_pjg.extend_from_slice(&[0x19, 0x00, 0x00, 0x00]);
    assert!(convert(&stacked_pjg, &strict).is_err());
    assert!(convert(&stacked_pjg, &permissive).is_err());

    for &byte in &[0x00u8, 0xFF, 0x80, 0x55, 0xAA] {
        for len in 1..=64usize {
            let mut s = Vec::with_capacity(3 + len);
            s.extend_from_slice(b"JS\x19");
            s.extend(std::iter::repeat_n(byte, len));
            assert!(convert(&s, &strict).is_err());
            assert!(convert(&s, &permissive).is_err());
        }
    }

    // 5. Lazy bit-reservoir refill EOF parity regression (fuzz repro struct-pjg #848)
    let pjg_lazy_refill_eof: [u8; 207] = [
        0x4A, 0x53, 0x00, 0x00, 0x00, 0x00, 0x00, 0x31, 0x31, 0x31, 0x31, 0x19, 0x01, 0x8E, 0x71, 0x8B,
        0xCB, 0x8F, 0xA3, 0xC7, 0xF6, 0xFD, 0xBF, 0xA1, 0xE4, 0x93, 0x9B, 0x97, 0x84, 0x05, 0x7B, 0x01,
        0xA4, 0x87, 0x98, 0x19, 0xFD, 0xC9, 0xC2, 0x5A, 0xF3, 0x97, 0x8A, 0xE3, 0xBE, 0x56, 0xDE, 0x43,
        0x67, 0xA5, 0xEB, 0xE3, 0x9F, 0xBD, 0x47, 0x02, 0xA8, 0xCD, 0x0F, 0xC6, 0x67, 0xB6, 0xD2, 0x5F,
        0xE6, 0x84, 0x99, 0x6D, 0x67, 0x38, 0x18, 0x9B, 0x79, 0x0D, 0x20, 0x8A, 0x9B, 0x1C, 0xDB, 0x6E,
        0x25, 0x66, 0x65, 0x08, 0x63, 0x6D, 0x2A, 0xB1, 0x32, 0x34, 0x30, 0x52, 0xF3, 0x30, 0xCE, 0x34,
        0xB0, 0xE5, 0x13, 0x21, 0xB6, 0x6A, 0x6F, 0xAE, 0x27, 0xF0, 0x9C, 0x1A, 0xE9, 0xFA, 0xC9, 0x4A,
        0x34, 0x3C, 0xA3, 0xDB, 0x7B, 0x29, 0xAE, 0x8D, 0xF7, 0x07, 0xA9, 0x04, 0x1D, 0x36, 0x7F, 0x83,
        0x89, 0x66, 0x72, 0x51, 0x87, 0x0A, 0xC6, 0xD5, 0xE6, 0x7D, 0xED, 0x34, 0xC9, 0xDD, 0xD8, 0x2F,
        0x8F, 0x76, 0xB6, 0xF0, 0x79, 0x3B, 0x79, 0x05, 0xB6, 0x37, 0x7A, 0xE7, 0x0A, 0x83, 0xC1, 0x18,
        0x16, 0xDE, 0xBB, 0x52, 0x19, 0x64, 0xFD, 0x78, 0xA2, 0x48, 0xA7, 0x93, 0x04, 0x7A, 0x4D, 0xE0,
        0x82, 0x51, 0x90, 0xCD, 0x0C, 0x40, 0xDC, 0xAC, 0x40, 0xB5, 0x79, 0xD2, 0xB9, 0x86, 0x26, 0x32,
        0x3C, 0x30, 0x0A, 0xD6, 0x38, 0x11, 0xC2, 0x9A, 0xF0, 0x28, 0x3F, 0xDB, 0x01, 0x91, 0x66,
    ];
    let jpg_out = convert(&pjg_lazy_refill_eof, &strict)
        .expect("lazy-refill EOF parity reproducer must succeed");
    assert!(jpg_out.starts_with(&[0xFF, 0xD8]));
    let _ = convert(&jpg_out, &strict);
    let _ = convert(&jpg_out, &permissive);
}

#[test]
fn batch1_custom_settings_stage_id_dqt_and_reuse_hardening() {
    use packjpg::bitops::ByteReader;
    use packjpg::context::{CoeffStorage, ImageGeometry, JpegBuffers, ScanParams};
    use packjpg::error::WarningState;
    use packjpg::jpeg_codec::read_jpeg;
    use packjpg::pjg_codec::predict_dc;
    use packjpg::{compress, convert, decompress, CodecOptions, CustomSettings, ErrorTolerance, StageId};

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

    // 1. CustomSettings validation rejects all invalid active and inactive slots
    for (nois_trs, segm_cnt) in [
        ([32, 6, 6, 6], [10, 10, 10, 10]),
        ([30, 6, 6, 6], [10, 10, 10, 10]),
        ([11, 6, 6, 6], [10, 10, 10, 10]),
        ([6, 99, 6, 6], [10, 10, 10, 10]),
        ([6, 6, 6, 6], [0, 10, 10, 10]),
        ([6, 6, 6, 6], [50, 10, 10, 10]),
        ([6, 6, 6, 6], [10, 0, 10, 10]),
    ] {
        let opts = CodecOptions {
            custom_settings: Some(CustomSettings { nois_trs, segm_cnt }),
            ..CodecOptions::default()
        };
        let err = compress(&jpg, &opts).unwrap_err();
        assert_eq!(err.stage(), StageId::PackPjg);
    }

    // 2. Arithmetic failures inside unpack_pjg report StageId::UnpackPjg (not StageId::None)
    let err = decompress(b"JS\x19\x80", &CodecOptions::default()).unwrap_err();
    assert_eq!(err.stage(), StageId::UnpackPjg);

    let mut trunc_64 = Vec::from(&b"JS\x19"[..]);
    trunc_64.extend(std::iter::repeat_n(0xFFu8, 64));
    let err2 = decompress(&trunc_64, &CodecOptions::default()).unwrap_err();
    assert_eq!(err2.stage(), StageId::UnpackPjg);

    // 3. Truncated DQT ending in a lone Pq/Tq byte fails early at StageId::ReadJpeg
    let mut lone_dqt = jpg.clone();
    lone_dqt.splice(2..2, [0xFF, 0xDB, 0x00, 0x03, 0x00]);
    let err_dqt = convert(&lone_dqt, &CodecOptions::default()).unwrap_err();
    assert_eq!(err_dqt.stage(), StageId::ReadJpeg);

    let mut lone_dqt16 = jpg.clone();
    lone_dqt16.splice(2..2, [0xFF, 0xDB, 0x00, 0x03, 0x10]);
    let err_dqt16 = convert(&lone_dqt16, &CodecOptions::default()).unwrap_err();
    assert_eq!(err_dqt16.stage(), StageId::ReadJpeg);

    // 4. JpegBuffers::default() initializes padbit = -1 and read_jpeg resets stale buffers
    let mut bufs = JpegBuffers::default();
    assert_eq!(bufs.padbit, -1);
    bufs.has_rst_err = true;
    bufs.rst_err.push(7);
    bufs.rstc = 3;
    bufs.padbit = 0;

    let mut reader = ByteReader::new(&jpg);
    let mut geom = ImageGeometry::default();
    let mut scan = ScanParams::default();
    let mut coeffs = CoeffStorage::default();
    let mut settings = packjpg::context::CodecSettings::from(&CodecOptions::default());
    let mut warnings = WarningState::default();
    let _ = reader.read_exact_slice(2);
    read_jpeg(
        &mut reader,
        &mut bufs,
        &mut geom,
        &mut scan,
        &mut coeffs,
        &mut settings,
        &mut warnings,
    )
    .unwrap();
    assert!(!bufs.has_rst_err);
    assert!(bufs.rst_err.is_empty());
    assert_eq!(bufs.rstc, 0);
    assert_eq!(bufs.padbit, -1);

    // 5. predict_dc skips cleanly when bch == 0 without dividing by zero
    let mut bad_geom = ImageGeometry {
        cmpc: 1,
        ..ImageGeometry::default()
    };
    bad_geom.cmpnfo[0].bc = 4;
    bad_geom.cmpnfo[0].bch = 0;
    let idct = packjpg::context::IdctTables::default();
    predict_dc(&bad_geom, &idct, &mut coeffs);
    assert_eq!(ErrorTolerance::Strict as u8, 1);
}

#[test]
fn pjg_header_prefix_and_discard_meta_validation_regressions() {
    use packjpg::bitops::ByteReader;
    use packjpg::context::{CodecContext, CodecOptions};
    use packjpg::error::WarningState;
    use packjpg::jpeg_codec::{decode_jpeg, read_jpeg};
    use packjpg::pjg_codec::{adapt_icos, check_range_and_build_zdst, pack_pjg, predict_dc};
    use packjpg::decompress;

    let mut base_jpg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    base_jpg.extend([16u8; 64]);
    base_jpg.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        0x3F, 0xFF, 0xD9,
    ]);
    let build_with_hdr = |raw_hdr: &[u8]| -> Vec<u8> {
        let mut ctx = CodecContext::new(&CodecOptions::default());
        let mut warnings = WarningState::default();
        let mut reader = ByteReader::new(&base_jpg[2..]);
        read_jpeg(
            &mut reader,
            &mut ctx.bufs,
            &mut ctx.geom,
            &mut ctx.scan,
            &mut ctx.coeffs,
            &mut ctx.settings,
            &mut warnings,
        )
        .unwrap();
        decode_jpeg(
            &mut ctx.bufs,
            &mut ctx.geom,
            &mut ctx.scan,
            &mut ctx.coeffs,
            ctx.settings.err_tol,
            &mut warnings,
        )
        .unwrap();
        check_range_and_build_zdst(&ctx.geom, &mut ctx.coeffs).unwrap();
        adapt_icos(&ctx.geom, &mut ctx.idct);
        predict_dc(&ctx.geom, &ctx.idct, &mut ctx.coeffs);
        ctx.bufs.hdrdata = raw_hdr.to_vec();
        let mut out = Vec::new();
        pack_pjg(&mut ctx.bufs, &ctx.geom, &mut ctx.coeffs, &ctx.settings, &mut out).unwrap();
        out
    };

    let strict = CodecOptions::default();
    let dm = CodecOptions {
        discard_meta: true,
        ..CodecOptions::default()
    };

    // S2: Non-0xFF segment prefix in PJG header is rejected on decompress
    // (encode directly to simulate a crafted stream bypassing pack_pjg)
    let mut bad_prefix_hdr = base_jpg[2..base_jpg.len() - 3].to_vec();
    bad_prefix_hdr[0] = 0x00;
    let mut enc = packjpg::aricoder::ArithmeticEncoder::new();
    let mut model = packjpg::aricoder::ModelS::new(257, 256, 1, 255).unwrap();
    for &b in &bad_prefix_hdr {
        model.encode(&mut enc, i32::from(b)).unwrap();
        model.shift_context(i32::from(b)).unwrap();
    }
    model.encode(&mut enc, 256).unwrap();
    let mut bad_prefix_pjg = vec![b'J', b'S', 25];
    bad_prefix_pjg.extend(enc.finalize().unwrap());
    let err = decompress(&bad_prefix_pjg, &strict).unwrap_err();
    assert_eq!(err.message(), "invalid marker prefix in header data");

    // S4: Forbidden SOF3 marker in PJG header is rejected even when discard_meta is enabled
    let mut sof3_hdr = vec![0xFF, 0xC3, 0x00, 0x02];
    sof3_hdr.extend_from_slice(&base_jpg[2..base_jpg.len() - 3]);
    let sof3_pjg = build_with_hdr(&sof3_hdr);
    assert!(decompress(&sof3_pjg, &strict).is_err());
    assert!(decompress(&sof3_pjg, &dm).is_err());
}

#[test]
fn read_jpeg_preserves_severe_rst_warning_over_rst_order_err() {
    use packjpg::bitops::ByteReader;
    use packjpg::context::{CodecContext, CodecOptions};
    use packjpg::error::WarningState;
    use packjpg::jpeg_codec::read_jpeg;

    let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    jpg.extend([16u8; 64]);
    jpg.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        // Leading RST0 triggers LEADING_RST_SENTINEL -> rst_order_err = true
        0xFF, 0xD0,
        // Scan byte prevents the leading RST0 from being stripped as trailing
        0x3F,
    ]);
    // 256 trailing RST markers (>255) trigger "Severe false use of RST markers (256)"
    for i in 0..256usize {
        jpg.push(0xFF);
        jpg.push(0xD0 + ((1 + i) % 8) as u8);
    }
    jpg.extend_from_slice(&[0xFF, 0xD9]);

    let mut ctx = CodecContext::new(&CodecOptions::default());
    let mut warnings = WarningState::default();
    let mut reader = ByteReader::new(&jpg[2..]);
    read_jpeg(
        &mut reader,
        &mut ctx.bufs,
        &mut ctx.geom,
        &mut ctx.scan,
        &mut ctx.coeffs,
        &mut ctx.settings,
        &mut warnings,
    )
    .unwrap();
    assert_eq!(
        warnings.message.as_deref(),
        Some("Severe false use of RST markers (256)")
    );
    assert_eq!(ctx.bufs.rst_err.first().copied(), Some(255));
}

#[test]
fn s1_s5_r9_r10_regressions() {
    use packjpg::aricoder::{ArithmeticEncoder, FlatModelB2, ModelS};
    use packjpg::bitops::ByteReader;
    use packjpg::context::{CodecContext, CodecOptions};
    use packjpg::decompress;
    use packjpg::error::WarningState;
    use packjpg::pjg_codec::{check_range_and_build_zdst, pack_pjg, unpack_pjg};

    let strict = CodecOptions::default();

    // S5: duplicate 0x00 custom-settings prefix blocks are rejected
    let dup_custom = [
        b'J', b'S',
        0x00, 6, 6, 6, 6, 10, 10, 10, 10,
        0x00, 6, 6, 6, 6, 10, 10, 10, 10,
        25, 0x00, 0x00, 0x00,
    ];
    let err = decompress(&dup_custom, &strict).unwrap_err();
    assert_eq!(err.message(), "duplicate custom settings in header");

    // S1: crafted 700-byte PJG claiming 8192x8192 is rejected before buffer allocation
    let mut hdr = vec![0xFF, 0xDB, 0x00, 0x43, 0x00, 16];
    hdr.extend([0u8; 63]);
    hdr.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x20, 0x00, 0x20, 0x00, 0x01, 0x01, 0x11, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
    ]);
    let mut enc = ArithmeticEncoder::new();
    let mut model = ModelS::new(257, 256, 1, 255).unwrap();
    for &b in &hdr {
        model.encode(&mut enc, i32::from(b)).unwrap();
        model.shift_context(i32::from(b)).unwrap();
    }
    model.encode(&mut enc, 256).unwrap();
    let mut small_pjg = vec![b'J', b'S', 25];
    small_pjg.extend(enc.finalize().unwrap());
    small_pjg.resize(700, 0x00);

    let mut ctx = CodecContext::new(&strict);
    let mut warnings = WarningState::default();
    let mut reader = ByteReader::new(&small_pjg[2..]);
    let err = unpack_pjg(
        &mut reader,
        &mut ctx.bufs,
        &mut ctx.geom,
        &mut ctx.scan,
        &mut ctx.coeffs,
        &mut ctx.settings,
        &mut warnings,
    )
    .unwrap_err();
    assert_eq!(err.message(), "image dimensions exceed maximum supported size");
    assert!(ctx.coeffs.colldata[0].is_empty());

    // R9: FlatModelB2::new rejects dim0 > 65_536
    assert!(FlatModelB2::new(65_537, 255).is_err());

    // R10: check_range_and_build_zdst rejects unsized buffers cleanly; pack_pjg rejects bad padbit
    let mut empty_ctx = CodecContext::new(&strict);
    empty_ctx.geom.cmpc = 1;
    empty_ctx.geom.cmpnfo[0].bc = 1;
    assert!(check_range_and_build_zdst(&empty_ctx.geom, &mut empty_ctx.coeffs).is_err());

    let mut bad_pad_ctx = CodecContext::new(&strict);
    bad_pad_ctx.bufs.padbit = -2;
    let mut out = Vec::new();
    assert!(pack_pjg(
        &mut bad_pad_ctx.bufs,
        &bad_pad_ctx.geom,
        &mut bad_pad_ctx.coeffs,
        &bad_pad_ctx.settings,
        &mut out,
    )
    .is_err());
}

#[test]
fn fuzz_repro_trunc981_rejects_at_512_eof_zero_bytes() {
    let repro: [u8; 284] = [
        0x4A, 0x53, 0x19, 0x01, 0x8E, 0x71, 0x8B, 0xCB, 0x8F, 0xA3, 0xC7, 0xF6, 0xFD, 0xBF, 0xA1, 0xE4,
        0x92, 0xF8, 0xF4, 0xC4, 0x1B, 0x2A, 0xEF, 0x46, 0x5C, 0x36, 0x23, 0x69, 0x08, 0xFD, 0x71, 0xAB,
        0x6D, 0x57, 0xDA, 0x8E, 0x2A, 0x2E, 0xC0, 0x5E, 0xEA, 0x3F, 0x14, 0x99, 0x93, 0xC2, 0x0A, 0x15,
        0xDD, 0x90, 0x02, 0x5D, 0xD4, 0x9B, 0x8F, 0x37, 0xA3, 0x9B, 0xA4, 0xEA, 0x49, 0xE7, 0x2B, 0x3D,
        0xFE, 0x30, 0x34, 0xC0, 0xFF, 0x4D, 0x35, 0xCA, 0xE7, 0x6A, 0xE7, 0xCD, 0xAF, 0x8A, 0x18, 0x57,
        0x40, 0x69, 0x26, 0x9A, 0x31, 0xBE, 0x01, 0x2F, 0x78, 0xEA, 0xAF, 0x11, 0x7C, 0xA3, 0xF8, 0x90,
        0x4D, 0xFE, 0x25, 0x3C, 0xF3, 0xCD, 0xB9, 0xC7, 0x23, 0xA7, 0xF3, 0x17, 0xA8, 0xB2, 0xBE, 0xDE,
        0x20, 0x36, 0x46, 0x19, 0x2B, 0x1D, 0xAC, 0xB9, 0x4E, 0x2B, 0xBE, 0x53, 0x7E, 0xE4, 0x87, 0x76,
        0xA6, 0x54, 0x57, 0xA4, 0x13, 0x17, 0x0A, 0xB7, 0xC7, 0x3F, 0x08, 0x80, 0x54, 0xA5, 0x21, 0x2A,
        0x9F, 0x26, 0xAE, 0x86, 0xE9, 0x6C, 0xB8, 0x7E, 0xE6, 0x60, 0x43, 0x7D, 0x32, 0x9E, 0xA0, 0x47,
        0x32, 0x3D, 0xD7, 0x50, 0x16, 0xFF, 0xD9, 0x34, 0x81, 0x39, 0x1B, 0xCE, 0xBE, 0x49, 0x6B, 0x92,
        0x8C, 0xDF, 0x3F, 0xD5, 0xE2, 0x7E, 0x44, 0x10, 0x5F, 0xEA, 0x5C, 0x3E, 0xDA, 0x95, 0xCF, 0x6A,
        0xAA, 0xDD, 0xC1, 0xAA, 0x54, 0xBE, 0xEC, 0x7E, 0x8C, 0x1C, 0xBF, 0x26, 0x77, 0x58, 0xBB, 0x88,
        0xFB, 0x24, 0x32, 0x8B, 0x30, 0xDC, 0xB2, 0x0E, 0x32, 0xBE, 0x88, 0xD1, 0x24, 0x76, 0xE9, 0x4E,
        0xCB, 0xD4, 0xDA, 0x77, 0x3D, 0xB0, 0x16, 0x7F, 0x27, 0x78, 0xD5, 0xEB, 0x56, 0xF5, 0xC9, 0x42,
        0x91, 0x4C, 0xF3, 0xC7, 0xFA, 0x80, 0xA1, 0x5B, 0xF3, 0x11, 0x91, 0x5C, 0xEB, 0x6B, 0xF7, 0xA3,
        0xA7, 0x33, 0x14, 0xAA, 0x0F, 0xE1, 0xED, 0x8C, 0xF7, 0x4E, 0x03, 0xDE, 0xBC, 0x8A, 0x8E, 0x94,
        0xD0, 0x61, 0xF8, 0xB2, 0xE1, 0xC9, 0x5D, 0xE8, 0xDA, 0xFB, 0x8A, 0x5E,
    ];
    for error_tolerance in [ErrorTolerance::Strict, ErrorTolerance::Permissive] {
        let opts = CodecOptions {
            discard_meta: false,
            error_tolerance,
            custom_settings: None,
        };
        let err = convert(&repro, &opts).unwrap_err();
        assert_eq!(err.message(), "unexpected end of arithmetic stream");
    }
}
