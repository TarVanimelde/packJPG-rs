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
