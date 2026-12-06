use std::collections::BTreeMap;
use std::io::Read;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use flate2::read::ZlibDecoder;
use packjpg::{
    compress, convert, convert_with_details, decompress, probe_format, CodecOptions, Format,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Deserialize)]
struct GoldenCorpus {
    cases: BTreeMap<String, GoldenCase>,
    discard_meta_pjg_sha256: String,
}

#[derive(Debug, Deserialize)]
struct GoldenCase {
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
fn golden_corpus_sha256_and_roundtrip_parity() {
    let raw_json = include_str!("fixtures/golden_corpus.json");
    let corpus: GoldenCorpus = serde_json::from_str(raw_json).expect("valid golden_corpus.json");
    assert_eq!(corpus.cases.len(), 10, "expected all 10 golden cases");

    let opts = CodecOptions::default();

    for (name, case) in &corpus.cases {
        let jpg = decode_zb64(&case.jpg_zb64);
        assert_eq!(probe_format(&jpg), Format::Jpg, "{name}: probe jpg");

        let pjg = compress(&jpg, &opts).unwrap_or_else(|e| panic!("{name}: compress failed: {e}"));
        assert_eq!(probe_format(&pjg), Format::Pjg, "{name}: probe pjg");
        assert_eq!(
            sha256_hex(&pjg),
            case.pjg_sha256,
            "{name}: PJG SHA-256 mismatch (len={})",
            pjg.len()
        );

        let rt = decompress(&pjg, &opts).unwrap_or_else(|e| panic!("{name}: decompress failed: {e}"));
        assert_eq!(rt, jpg, "{name}: round-trip JPEG mismatch");

        let conv_c = convert_with_details(&jpg, &opts).expect("convert compress details");
        assert_eq!(conv_c.format, Format::Jpg, "{name}: details format jpg");
        assert!(conv_c.warning.is_none(), "{name}: unexpected warning {:?}", conv_c.warning);
        assert_eq!(conv_c.output, pjg, "{name}: convert compress output mismatch");

        let conv_d = convert(&pjg, &opts).expect("convert decompress");
        assert_eq!(conv_d, jpg, "{name}: convert decompress mismatch");
    }

    let meta_case = corpus
        .cases
        .get("metadata_and_trailing_garbage")
        .expect("metadata_and_trailing_garbage case present");
    let meta_jpg = decode_zb64(&meta_case.jpg_zb64);
    assert!(
        meta_jpg.windows(b"Exif".len()).any(|w| w == b"Exif"),
        "expected Exif in fixture"
    );
    assert!(
        meta_jpg.windows(b"JFIF".len()).any(|w| w == b"JFIF"),
        "expected JFIF in fixture"
    );
    assert!(
        meta_jpg
            .windows(b"TRAILING_GARBAGE_BYTES_0123456789".len())
            .any(|w| w == b"TRAILING_GARBAGE_BYTES_0123456789"),
        "expected trailing marker bytes in fixture"
    );

    let dm_opts = CodecOptions {
        discard_meta: true,
        ..CodecOptions::default()
    };
    let dm_pjg = compress(&meta_jpg, &dm_opts).expect("discard_meta compress");
    assert_eq!(
        sha256_hex(&dm_pjg),
        corpus.discard_meta_pjg_sha256,
        "discard_meta PJG SHA-256 mismatch"
    );

    let dm_rt = decompress(&dm_pjg, &opts).expect("discard_meta decompress");
    assert!(
        dm_rt
            .windows(b"TRAILING_GARBAGE_BYTES_0123456789".len())
            .any(|w| w == b"TRAILING_GARBAGE_BYTES_0123456789"),
        "expected trailing bytes preserved after discard_meta"
    );
    assert!(
        !dm_rt.windows(b"Exif".len()).any(|w| w == b"Exif"),
        "Exif should be stripped under discard_meta"
    );
    assert!(
        !dm_rt.windows(b"JFIF".len()).any(|w| w == b"JFIF"),
        "JFIF should be stripped under discard_meta"
    );
}
