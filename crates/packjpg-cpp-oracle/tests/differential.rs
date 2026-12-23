use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use flate2::read::ZlibDecoder;
use packjpg::{compress, convert, decompress, CodecOptions, CustomSettings, ErrorTolerance};
use serde::Deserialize;

#[derive(Deserialize)]
struct GoldenCorpus {
    cases: BTreeMap<String, GoldenCase>,
}

#[derive(Deserialize)]
struct GoldenCase {
    jpg_zb64: String,
    pjg_sha256: String,
}

fn decode_zb64(zb64: &str) -> Vec<u8> {
    let compressed = BASE64.decode(zb64).expect("base64");
    let mut dec = ZlibDecoder::new(compressed.as_slice());
    let mut raw = Vec::new();
    dec.read_to_end(&mut raw).expect("zlib");
    raw
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn load_golden_jpegs(path: &Path) -> Vec<(String, Vec<u8>)> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
    let parsed: GoldenCorpus = serde_json::from_str(&text).expect("valid golden json");
    parsed
        .cases
        .into_iter()
        .map(|(name, c)| {
            let _ = &c.pjg_sha256;
            (name, decode_zb64(&c.jpg_zb64))
        })
        .collect()
}

fn load_dir_sorted(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {dir:?}: {e}"))
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_file())
        .collect();
    entries.sort();
    entries
        .into_iter()
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            let bytes = fs::read(&p).unwrap();
            (name, bytes)
        })
        .collect()
}

fn assert_diff_case(name: &str, input: &[u8], expect_valid_strict: bool) {
    let strict = CodecOptions::default();
    let permissive = CodecOptions {
        error_tolerance: ErrorTolerance::Permissive,
        ..CodecOptions::default()
    };
    let dm = CodecOptions {
        discard_meta: true,
        ..CodecOptions::default()
    };

    // 1. Strict (err_tol = 1, discard_meta = false)
    let cpp_s = packjpg_cpp_oracle::convert(input, false, 1);
    let rs_s = convert(input, &strict);
    assert_eq!(
        rs_s.is_ok(),
        cpp_s.ok,
        "{name} [strict]: ok mismatch (rs={:?}, cpp_ok={}, cpp_err={:?})",
        rs_s.as_ref().err(),
        cpp_s.ok,
        cpp_s.err_msg
    );
    if expect_valid_strict {
        assert!(cpp_s.ok, "{name}: expected valid under strict, got {}", cpp_s.err_msg);
    }

    if let Ok(rs_pjg) = rs_s {
        assert_eq!(rs_pjg, cpp_s.data, "{name} [strict]: PJG byte mismatch");

        // 4-way cross-decode when compressing JPEG -> PJG
        if input.starts_with(&[0xFF, 0xD8]) {
            let rs_from_rs = decompress(&rs_pjg, &strict).expect("rust(rust_pjg)");
            let cpp_from_rs = packjpg_cpp_oracle::convert(&rs_pjg, false, 1);
            let rs_from_cpp = decompress(&cpp_s.data, &strict).expect("rust(cpp_pjg)");
            let cpp_from_cpp = packjpg_cpp_oracle::convert(&cpp_s.data, false, 1);

            assert_eq!(rs_from_rs, input, "{name}: rust(rust_pjg) != jpg");
            assert!(
                cpp_from_rs.ok && cpp_from_rs.data == input,
                "{name}: cpp(rust_pjg) != jpg ({})",
                cpp_from_rs.err_msg
            );
            assert_eq!(rs_from_cpp, input, "{name}: rust(cpp_pjg) != jpg");
            assert!(
                cpp_from_cpp.ok && cpp_from_cpp.data == input,
                "{name}: cpp(cpp_pjg) != jpg ({})",
                cpp_from_cpp.err_msg
            );

            // Discard-meta in both directions
            let cpp_dm_c = packjpg_cpp_oracle::convert(input, true, 1);
            let rs_dm_c = compress(input, &dm);
            assert_eq!(rs_dm_c.is_ok(), cpp_dm_c.ok, "{name} [discard_meta compress]: ok mismatch");
            if let Ok(rs_dm_pjg) = rs_dm_c {
                assert_eq!(rs_dm_pjg, cpp_dm_c.data, "{name} [discard_meta compress]: byte mismatch");
            }

            let cpp_dm_d = packjpg_cpp_oracle::convert(&rs_pjg, true, 1);
            let rs_dm_d = decompress(&rs_pjg, &dm);
            assert_eq!(rs_dm_d.is_ok(), cpp_dm_d.ok, "{name} [discard_meta decompress]: ok mismatch");
            if let Ok(rs_dm_jpg) = rs_dm_d {
                assert_eq!(rs_dm_jpg, cpp_dm_d.data, "{name} [discard_meta decompress]: byte mismatch");
            }
        }
    }

    // 2. Permissive (err_tol = 2, discard_meta = false)
    let cpp_p = packjpg_cpp_oracle::convert(input, false, 2);
    let rs_p = convert(input, &permissive);
    assert_eq!(
        rs_p.is_ok(),
        cpp_p.ok,
        "{name} [permissive]: ok mismatch (rs={:?}, cpp_ok={}, cpp_err={:?})",
        rs_p.as_ref().err(),
        cpp_p.ok,
        cpp_p.err_msg
    );
    if let Ok(rs_pjg_p) = rs_p {
        assert_eq!(rs_pjg_p, cpp_p.data, "{name} [permissive]: byte mismatch");
        if input.starts_with(&[0xFF, 0xD8]) {
            let rt_cpp = packjpg_cpp_oracle::convert(&rs_pjg_p, false, 2);
            let rt_rs = decompress(&rs_pjg_p, &permissive);
            assert_eq!(rt_rs.is_ok(), rt_cpp.ok, "{name} [permissive rt]: ok mismatch");
            if let Ok(rt_rs_bytes) = rt_rs {
                assert_eq!(rt_rs_bytes, rt_cpp.data, "{name} [permissive rt]: byte mismatch");
            }
        }
    }
}

#[test]
fn differential_golden_corpus_and_extended() {
    let root = repo_root();
    let fixtures = root.join("crates/packjpg/tests/fixtures");

    let golden = load_golden_jpegs(&fixtures.join("golden_corpus.json"));
    assert_eq!(golden.len(), 10);
    for (name, jpg) in &golden {
        assert_diff_case(&format!("golden::{name}"), jpg, true);
    }

    let ext_path = fixtures.join("golden_extended.json");
    if ext_path.is_file() {
        let ext = load_golden_jpegs(&ext_path);
        assert_eq!(ext.len(), 12);
        for (name, jpg) in &ext {
            assert_diff_case(&format!("golden_ext::{name}"), jpg, true);
        }
    }
}

#[test]
fn differential_diversified_corpus_valid_quirky_and_negative() {
    let corpus_dir = repo_root().join("target/equiv_corpus");
    if !corpus_dir.is_dir() {
        eprintln!(
            "Skipping target/equiv_corpus check because {} does not exist",
            corpus_dir.display()
        );
        return;
    }

    let valid = load_dir_sorted(&corpus_dir.join("valid"));
    assert!(valid.len() >= 220, "expected >=220 valid corpus files, got {}", valid.len());
    for (name, bytes) in &valid {
        assert_diff_case(&format!("valid::{name}"), bytes, true);
    }

    let quirky = load_dir_sorted(&corpus_dir.join("permissive_only"));
    for (name, bytes) in &quirky {
        assert_diff_case(&format!("permissive::{name}"), bytes, false);
    }

    let negative = load_dir_sorted(&corpus_dir.join("negative"));
    assert!(
        negative.len() >= 100,
        "expected >=100 negative corpus files, got {}",
        negative.len()
    );
    for (name, bytes) in &negative {
        assert_diff_case(&format!("negative::{name}"), bytes, false);
    }
}

#[test]
fn differential_custom_settings_grid() {
    let fixtures = repo_root().join("crates/packjpg/tests/fixtures");
    let golden: BTreeMap<String, Vec<u8>> = load_golden_jpegs(&fixtures.join("golden_corpus.json"))
        .into_iter()
        .collect();

    let reps = [
        ("gray_15x17", &golden["gray_15x17"]),
        ("ycbcr_420_32x24", &golden["ycbcr_420_32x24"]),
        ("cmyk_16x16", &golden["cmyk_16x16"]),
        ("progressive_40x32", &golden["progressive_40x32"]),
    ];

    for (name, jpg) in reps {
        for nt in [0u8, 1, 2, 6, 10] {
            for sc in [1u8, 5, 10, 25, 49] {
                let nois_trs = [nt, (nt + 1).min(10), (nt + 2).min(10), nt];
                let segm_cnt = [sc, (sc + 3).min(49), (sc + 7).min(49), sc];
                let cpp = packjpg_cpp_oracle::compress_custom(jpg, nois_trs, segm_cnt, false, 1);
                let opts = CodecOptions {
                    custom_settings: Some(CustomSettings { nois_trs, segm_cnt }),
                    ..CodecOptions::default()
                };
                let rs = compress(jpg, &opts);
                assert_eq!(rs.is_ok(), cpp.ok, "{name} nt={nt} sc={sc}: ok mismatch");
                let rs_pjg = rs.expect("custom compress ok");
                assert_eq!(rs_pjg, cpp.data, "{name} nt={nt} sc={sc}: PJG byte mismatch");
                assert_eq!(
                    decompress(&rs_pjg, &CodecOptions::default()).unwrap(),
                    *jpg,
                    "{name} nt={nt} sc={sc}: roundtrip mismatch"
                );
            }
        }
    }
}

#[test]
fn differential_fuzz_repro_lazy_refill_eof() {
    let repro: [u8; 207] = [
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
    assert_diff_case("fuzz_repro::struct_pjg_848", &repro, true);
}

#[test]
fn differential_fuzz_repro_trunc981_eof() {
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
    assert_diff_case("fuzz_repro::truncate_981", &repro, false);
}
