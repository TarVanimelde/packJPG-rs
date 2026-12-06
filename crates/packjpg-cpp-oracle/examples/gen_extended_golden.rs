use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Serialize)]
struct ExtendedCorpus {
    cases: BTreeMap<String, ExtendedCase>,
}

#[derive(Serialize)]
struct ExtendedCase {
    axis: String,
    jpg_zb64: String,
    pjg_sha256: String,
}

fn encode_zb64(data: &[u8]) -> String {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(data).expect("zlib compress");
    let compressed = enc.finish().expect("zlib finish");
    BASE64.encode(compressed)
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn main() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let corpus_valid = repo_root.join("target/equiv_corpus/valid");

    let specs: &[(&str, &str, &str)] = &[
        (
            "cmyk_420_grad",
            "CMYK 4-component 4:2:0 gradient",
            "cmyk_grad_q75_s2.jpg",
        ),
        (
            "two_comp_2x1",
            "2-component asymmetric (2x1, 1x1)",
            "two_comp_2x1_24x16.jpg",
        ),
        (
            "sof1_16bit_dqt",
            "SOF1 extended sequential with 16-bit DQT (Pq=1)",
            "sof1_16bit_dqt_max.jpg",
        ),
        (
            "sof0_noninterleaved",
            "Non-interleaved multi-scan SOF0",
            "sof0_noninterleaved_ycbcr.jpg",
        ),
        (
            "padbit0_seq",
            "Zero-padded (padbit=0) sequential scan",
            "padbit0_seq_24x16.jpg",
        ),
        (
            "prog_dri_wrap",
            "Progressive DRI=1 wrapping RST0..RST7",
            "prog_dri_1.jpg",
        ),
        (
            "prog_dri0_reset_redef_dht",
            "Progressive DRI=0 reset + mid-file DHT redefinition",
            "prog_dri2_reset_dri0.jpg",
        ),
        (
            "crst_255_trailing_rst",
            "Trailing surplus RST markers (crst=255)",
            "trailing_rst_crst255.jpg",
        ),
        (
            "samp_4x1_seq",
            "Extreme horizontal 4x1 subsampling",
            "cjpeg_samp_4x1_seq.jpg",
        ),
        (
            "samp_1x4_prog",
            "Extreme vertical 1x4 progressive subsampling",
            "cjpeg_samp_1x4_prog.jpg",
        ),
        (
            "odd_15x17_rgb420",
            "Odd sub-MCU 15x17 YCbCr 4:2:0",
            "dim_rgb420_15x17.jpg",
        ),
        (
            "large_app2_icc_70kb",
            "Multi-chunk >64KB APP2 ICC + Exif + Adobe APP14 + COM",
            "meta_large_icc_70kb.jpg",
        ),
    ];

    let mut cases = BTreeMap::new();
    for &(name, axis, filename) in specs {
        let path = corpus_valid.join(filename);
        let jpg = fs::read(&path).unwrap_or_else(|e| panic!("missing {path:?}: {e}"));
        let cpp_c = packjpg_cpp_oracle::convert(&jpg, false, 1);
        assert!(
            cpp_c.ok,
            "C++ strict compress failed for {name} ({filename}): {}",
            cpp_c.err_msg
        );
        let cpp_d = packjpg_cpp_oracle::convert(&cpp_c.data, false, 1);
        assert!(cpp_d.ok && cpp_d.data == jpg, "C++ round-trip failed for {name}");

        cases.insert(
            name.to_string(),
            ExtendedCase {
                axis: axis.to_string(),
                jpg_zb64: encode_zb64(&jpg),
                pjg_sha256: sha256_hex(&cpp_c.data),
            },
        );
    }

    let out_path = repo_root.join("crates/packjpg/tests/fixtures/golden_extended.json");
    let json = serde_json::to_string_pretty(&ExtendedCorpus { cases }).unwrap();
    fs::write(&out_path, format!("{json}\n")).expect("write golden_extended.json");
    println!("Wrote 12 extended golden fixtures to {}", out_path.display());
}
