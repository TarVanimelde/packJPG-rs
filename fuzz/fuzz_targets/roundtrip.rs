#![no_main]

use libfuzzer_sys::fuzz_target;
use packjpg::{convert, probe_format, CodecOptions, CustomSettings, ErrorTolerance, Format};

fn has_clean_stripped_header(jpg: &[u8]) -> bool {
    if jpg.len() < 4 || jpg[0] != 0xFF || jpg[1] != 0xD8 {
        return false;
    }
    let mut pos = 2usize;
    while pos + 2 <= jpg.len() {
        while pos < jpg.len() && jpg[pos] == 0xFF && pos + 1 < jpg.len() && jpg[pos + 1] == 0xFF {
            pos += 1;
        }
        if pos + 2 > jpg.len() || jpg[pos] != 0xFF {
            return false;
        }
        let seg_type = jpg[pos + 1];
        if seg_type == 0xD9 {
            return true;
        }
        if (0xE0..=0xEF).contains(&seg_type) || seg_type == 0xFE {
            return false;
        }
        if seg_type == 0x01 || (0xD0..=0xD7).contains(&seg_type) || seg_type == 0xD8 {
            pos += 2;
            continue;
        }
        if pos + 4 > jpg.len() {
            return false;
        }
        let len = 2usize + usize::from(u16::from_be_bytes([jpg[pos + 2], jpg[pos + 3]]));
        if len < 4 || pos + len > jpg.len() {
            return false;
        }
        pos += len;
        if seg_type == 0xDA {
            while pos < jpg.len() {
                if jpg[pos] != 0xFF {
                    pos += 1;
                } else if pos + 1 < jpg.len() {
                    let b = jpg[pos + 1];
                    if b == 0x00 || (0xD0..=0xD7).contains(&b) {
                        pos += 2;
                    } else if b == 0xFF {
                        pos += 1;
                    } else {
                        break;
                    }
                } else {
                    return false;
                }
            }
        }
    }
    false
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 2 || data.len() > (1 << 20) {
        return;
    }

    let fmt = probe_format(data);
    let sel = data[data.len() / 2] ^ data[data.len() - 1] ^ (data.len() as u8);
    let strict = CodecOptions::default();

    // Oracle 1: Strict round-trip (compress -> decompress == original; decompress succeeds cleanly)
    if let Ok(out) = convert(data, &strict) {
        match fmt {
            Format::Jpg => {
                assert!(out.len() >= 3 && &out[..2] == b"JS");
                let rt = convert(&out, &strict).expect("strict round-trip decompress");
                assert_eq!(rt, data, "strict round-trip JPEG mismatch");

                // Oracle 2: Determinism re-compress + Oracle 3: Custom settings round-trip
                if (sel & 3) == 0 {
                    assert_eq!(convert(data, &strict).unwrap(), out);
                }
                let mut nois_trs = [0u8; 4];
                let mut segm_cnt = [1u8; 4];
                for c in 0..4 {
                    nois_trs[c] = data[(c * 7) % data.len()] % 11;
                    segm_cnt[c] = 1 + (data[(c * 13 + 1) % data.len()] % 49);
                }
                let custom_opts = CodecOptions {
                    custom_settings: Some(CustomSettings { nois_trs, segm_cnt }),
                    ..CodecOptions::default()
                };
                let c_pjg = convert(data, &custom_opts).expect("custom compress");
                let c_rt = convert(&c_pjg, &strict).expect("custom decompress");
                assert_eq!(c_rt, data, "custom round-trip JPEG mismatch");
            }
            Format::Pjg => {
                assert!(out.len() >= 4 && out[0] == 0xFF && out[1] == 0xD8);
            }
            Format::Unknown => unreachable!(),
        }

        // Oracle 4: Discard-meta clean-header + idempotence check
        if fmt == Format::Jpg {
            let dm = CodecOptions {
                discard_meta: true,
                ..CodecOptions::default()
            };
            if let Ok(pjg_d) = convert(data, &dm) {
                let jpg_stripped = convert(&pjg_d, &strict).expect("dm decompress");
                assert!(has_clean_stripped_header(&jpg_stripped));
                let pjg_re = convert(&jpg_stripped, &strict).expect("dm recompress");
                assert_eq!(pjg_re, pjg_d, "discard_meta idempotence mismatch");
            }
        }
    }

    // Oracle 5: Warning-tolerant (-p, err_tol=2) compress + decompress stress
    if (sel & 1) != 0 {
        let perm = CodecOptions {
            discard_meta: (sel & 4) != 0,
            error_tolerance: ErrorTolerance::Permissive,
            custom_settings: None,
        };
        if let Ok(tol_out) = convert(data, &perm) {
            if tol_out.starts_with(b"JS") {
                if let Ok(tol_rt) = convert(&tol_out, &perm) {
                    assert!(tol_rt.len() >= 4 && tol_rt[0] == 0xFF && tol_rt[1] == 0xD8);
                }
            }
        }
    }
});
