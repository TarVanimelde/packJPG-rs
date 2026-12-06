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
