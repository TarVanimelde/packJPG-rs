use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use flate2::read::ZlibDecoder;
use packjpg::{compress, convert, CodecOptions, ErrorTolerance};
use serde::Deserialize;

#[derive(Deserialize)]
struct GoldenCorpus {
    cases: BTreeMap<String, GoldenCase>,
}

#[derive(Deserialize)]
struct GoldenCase {
    jpg_zb64: String,
}

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next_u64() % (bound as u64)) as usize
        }
    }
}

fn decode_zb64(zb64: &str) -> Vec<u8> {
    let compressed = BASE64.decode(zb64).expect("base64");
    let mut dec = ZlibDecoder::new(compressed.as_slice());
    let mut raw = Vec::new();
    dec.read_to_end(&mut raw).expect("zlib");
    raw
}

fn mutate(seed_a: &[u8], seed_b: &[u8], rng: &mut XorShift64) -> Vec<u8> {
    const MAX_CAP: usize = 256 * 1024;
    let mut buf = seed_a[..seed_a.len().min(MAX_CAP)].to_vec();
    let ops = 1 + rng.gen_range(4);

    for _ in 0..ops {
        if buf.is_empty() {
            let n = 1 + rng.gen_range(64.min(seed_b.len()).max(1));
            buf.extend_from_slice(&seed_b[..n.min(seed_b.len())]);
            continue;
        }
        match rng.gen_range(7) {
            0 => {
                // Bit flip
                let idx = rng.gen_range(buf.len());
                buf[idx] ^= 1u8 << rng.gen_range(8);
            }
            1 => {
                // Byte overwrite (random or interesting value)
                let idx = rng.gen_range(buf.len());
                const INTERESTING: [u8; 10] = [0x00, 0x01, 0x7F, 0x80, 0xC0, 0xC2, 0xDA, 0xDD, 0xFE, 0xFF];
                buf[idx] = if rng.gen_range(2) == 0 {
                    INTERESTING[rng.gen_range(INTERESTING.len())]
                } else {
                    (rng.next_u64() & 0xFF) as u8
                };
            }
            2 => {
                // Truncate
                let cut = rng.gen_range(buf.len() + 1);
                buf.truncate(cut);
            }
            3 => {
                // Insert / duplicate slice
                if buf.len() < MAX_CAP {
                    let pos = rng.gen_range(buf.len() + 1);
                    let chunk_len = (1 + rng.gen_range(32)).min(MAX_CAP - buf.len());
                    let val = (rng.next_u64() & 0xFF) as u8;
                    buf.splice(pos..pos, std::iter::repeat_n(val, chunk_len));
                }
            }
            4 => {
                // Delete slice
                if buf.len() > 2 {
                    let a = rng.gen_range(buf.len());
                    let del = 1 + rng.gen_range((buf.len() - a).min(64));
                    buf.drain(a..a + del);
                }
            }
            5 => {
                // Cross-splice from seed_b
                if !seed_b.is_empty() {
                    let split_a = rng.gen_range(buf.len() + 1);
                    let start_b = rng.gen_range(seed_b.len());
                    let take_b = 1 + rng.gen_range((seed_b.len() - start_b).min(256));
                    let mut next = Vec::with_capacity((split_a + take_b).min(MAX_CAP));
                    next.extend_from_slice(&buf[..split_a]);
                    let rem = MAX_CAP.saturating_sub(next.len());
                    next.extend_from_slice(&seed_b[start_b..start_b + take_b.min(rem)]);
                    buf = next;
                }
            }
            _ => {
                // Marker / magic rewrite
                if buf.len() >= 4 {
                    match rng.gen_range(4) {
                        0 => {
                            buf[0] = 0xFF;
                            buf[1] = 0xD8;
                        }
                        1 => {
                            buf[0] = b'J';
                            buf[1] = b'S';
                            buf[2] = [0x00, 0x18, 0x19, 0x1A, 0xFF][rng.gen_range(5)];
                        }
                        2 => {
                            let pos = rng.gen_range(buf.len() - 1);
                            buf[pos] = 0xFF;
                            buf[pos + 1] = [0x00, 0xC0, 0xC1, 0xC2, 0xC4, 0xD0, 0xD9, 0xDA, 0xDB, 0xDD, 0xFE][rng.gen_range(11)];
                        }
                        _ => {
                            let pos = rng.gen_range(buf.len() - 1);
                            buf[pos] = 0xFF;
                            buf[pos + 1] = 0xFF;
                        }
                    }
                }
            }
        }
    }
    buf
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let count: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(5_500);

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let mut seeds: Vec<Vec<u8>> = Vec::new();
    let golden: GoldenCorpus = serde_json::from_str(
        &std::fs::read_to_string(root.join("crates/packjpg/tests/fixtures/golden_corpus.json"))
            .unwrap(),
    )
    .unwrap();
    for (_name, case) in golden.cases {
        let jpg = decode_zb64(&case.jpg_zb64);
        let pjg = compress(&jpg, &CodecOptions::default()).unwrap();
        seeds.push(jpg);
        seeds.push(pjg);
    }

    let max_ext_seed = if cfg!(debug_assertions) { 2048 } else { 8192 };
    let ext_path = root.join("crates/packjpg/tests/fixtures/golden_extended.json");
    if ext_path.is_file() {
        let ext: GoldenCorpus =
            serde_json::from_str(&std::fs::read_to_string(ext_path).unwrap()).unwrap();
        for (_name, case) in ext.cases {
            let jpg = decode_zb64(&case.jpg_zb64);
            if jpg.len() <= max_ext_seed {
                let pjg = compress(&jpg, &CodecOptions::default()).unwrap();
                seeds.push(jpg);
                seeds.push(pjg);
            }
        }
    }

    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);
    let mut accepted_strict = 0usize;
    let mut accepted_perm = 0usize;

    for i in 0..count {
        let sa = &seeds[rng.gen_range(seeds.len())];
        let sb = &seeds[rng.gen_range(seeds.len())];
        let mutated = mutate(sa, sb, &mut rng);

        if i % 500 == 0 {
            eprintln!("[fuzz {i}/{count}] len={}", mutated.len());
        }

        // Strict differential
        let t_cpp_s = std::time::Instant::now();
        let cpp_s = packjpg_cpp_oracle::convert(&mutated, false, 1);
        let dt_cpp_s = t_cpp_s.elapsed();
        if dt_cpp_s.as_millis() > 500 {
            eprintln!("SLOW cpp strict mut #{i} len={}: {:?}", mutated.len(), dt_cpp_s);
        }

        let t_rs_s = std::time::Instant::now();
        let rs_s = convert(&mutated, &CodecOptions::default());
        let dt_rs_s = t_rs_s.elapsed();
        if dt_rs_s.as_millis() > 500 {
            eprintln!("SLOW rs strict mut #{i} len={}: {:?}", mutated.len(), dt_rs_s);
        }

        assert_eq!(
            rs_s.is_ok(),
            cpp_s.ok,
            "mutation #{i} strict ok mismatch (len={}): rs={:?}, cpp={:?}",
            mutated.len(),
            rs_s.as_ref().err(),
            cpp_s.err_msg
        );
        if let Ok(rs_bytes) = rs_s {
            accepted_strict += 1;
            assert_eq!(rs_bytes, cpp_s.data, "mutation #{i} strict byte mismatch");
        }

        // Permissive differential
        let t_cpp_p = std::time::Instant::now();
        let cpp_p = packjpg_cpp_oracle::convert(&mutated, false, 2);
        let dt_cpp_p = t_cpp_p.elapsed();
        if dt_cpp_p.as_millis() > 500 {
            eprintln!("SLOW cpp perm mut #{i} len={}: {:?}", mutated.len(), dt_cpp_p);
        }

        let t_rs_p = std::time::Instant::now();
        let rs_p = convert(
            &mutated,
            &CodecOptions {
                error_tolerance: ErrorTolerance::Permissive,
                ..CodecOptions::default()
            },
        );
        let dt_rs_p = t_rs_p.elapsed();
        if dt_rs_p.as_millis() > 500 {
            eprintln!("SLOW rs perm mut #{i} len={}: {:?}", mutated.len(), dt_rs_p);
        }

        assert_eq!(
            rs_p.is_ok(),
            cpp_p.ok,
            "mutation #{i} permissive ok mismatch (len={}): rs={:?}, cpp={:?}",
            mutated.len(),
            rs_p.as_ref().err(),
            cpp_p.err_msg
        );
        if let Ok(rs_bytes) = rs_p {
            accepted_perm += 1;
            assert_eq!(rs_bytes, cpp_p.data, "mutation #{i} permissive byte mismatch");
        }
    }

    println!(
        "diff_fuzz_smoke PASSED: {count} mutations, strict_accepted={accepted_strict}, permissive_accepted={accepted_perm}, 0 mismatches, 0 panics"
    );
}
