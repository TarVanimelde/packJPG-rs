use std::collections::BTreeMap;
use std::io::Read;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use flate2::read::ZlibDecoder;
use packjpg::{compress, convert, decompress, probe_format, CodecOptions, Format};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
struct ExtendedCorpus {
    cases: BTreeMap<String, ExtendedCase>,
}

#[derive(Deserialize)]
struct ExtendedCase {
    axis: String,
    jpg_zb64: String,
    pjg_sha256: String,
}

fn decode_zb64(zb64: &str) -> Vec<u8> {
    let compressed = BASE64.decode(zb64).expect("valid base64");
    let mut decoder = ZlibDecoder::new(compressed.as_slice());
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw).expect("valid zlib");
    raw
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[test]
fn golden_extended_12_axes_sha256_and_roundtrip_parity() {
    let corpus: ExtendedCorpus = serde_json::from_str(include_str!("fixtures/golden_extended.json"))
        .expect("valid golden_extended.json");
    assert_eq!(corpus.cases.len(), 12, "expected all 12 extended axes");

    let opts = CodecOptions::default();

    for (name, case) in &corpus.cases {
        let jpg = decode_zb64(&case.jpg_zb64);
        assert_eq!(probe_format(&jpg), Format::Jpg, "{name} ({})", case.axis);

        let pjg = compress(&jpg, &opts)
            .unwrap_or_else(|e| panic!("{name} ({}): compress failed: {e}", case.axis));
        assert_eq!(probe_format(&pjg), Format::Pjg, "{name}: probe pjg");
        assert_eq!(
            sha256_hex(&pjg),
            case.pjg_sha256,
            "{name} ({}): PJG SHA-256 mismatch (len={})",
            case.axis,
            pjg.len()
        );

        let rt = decompress(&pjg, &opts)
            .unwrap_or_else(|e| panic!("{name} ({}): decompress failed: {e}", case.axis));
        assert_eq!(rt, jpg, "{name} ({}): round-trip JPEG mismatch", case.axis);
        assert_eq!(convert(&jpg, &opts).unwrap(), pjg);
        assert_eq!(convert(&pjg, &opts).unwrap(), jpg);
    }
}
