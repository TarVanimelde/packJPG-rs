use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use packjpg::{compress, decompress, CodecOptions};
use sha2::{Digest, Sha256};

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn read_vm_hwm_kib() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return Some(kb);
        }
    }
    None
}

fn median_ms(samples: &mut [f64]) -> f64 {
    samples.sort_by(|a, b| a.total_cmp(b));
    let mid = samples.len() / 2;
    if samples.len().is_multiple_of(2) {
        (samples[mid - 1] + samples[mid]) * 0.5
    } else {
        samples[mid]
    }
}

fn run_single_rss(engine: &str, path: &str) {
    let jpg = fs::read(path).unwrap();
    let opts = CodecOptions::default();
    match engine {
        "rust" => {
            let pjg = std::hint::black_box(compress(&jpg, &opts).unwrap());
            let rt = std::hint::black_box(decompress(&pjg, &opts).unwrap());
            assert_eq!(rt.len(), jpg.len());
        }
        "cpp" => {
            let pjg = std::hint::black_box(packjpg_cpp_oracle::convert(&jpg, false, 1));
            assert!(pjg.ok);
            let rt = std::hint::black_box(packjpg_cpp_oracle::convert(&pjg.data, false, 1));
            assert!(rt.ok && rt.data.len() == jpg.len());
        }
        other => panic!("unknown engine {other}"),
    }
    println!("VmHWM_KiB={}", read_vm_hwm_kib().unwrap_or(0));
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 4 && args[1] == "--single-rss" {
        run_single_rss(&args[2], &args[3]);
        return;
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let bench_dir = root.join("target/bench_corpus");

    let specs = [
        ("thumb_64x64_base", 60usize),
        ("web_1024x768_base", 9usize),
        ("prog_1280x960_420", 7usize),
        ("photo_2048x1536_444", 5usize),
    ];

    let opts = CodecOptions::default();
    println!(
        "{:<22} {:>10} {:>10} {:>9} {:>9} {:>9} {:>9} {:>7}",
        "case", "jpg_bytes", "pjg_bytes", "rs_c_ms", "cpp_c_ms", "rs_d_ms", "cpp_d_ms", "ratio"
    );

    for (name, iters) in specs {
        let jpg = fs::read(bench_dir.join(format!("{name}.jpg"))).unwrap();

        // SHA-256 parity check
        let rs_pjg = compress(&jpg, &opts).unwrap();
        let cpp_pjg = packjpg_cpp_oracle::convert(&jpg, false, 1);
        assert!(cpp_pjg.ok && rs_pjg == cpp_pjg.data, "{name}: compress mismatch");
        assert_eq!(sha256_hex(&rs_pjg), sha256_hex(&cpp_pjg.data));

        let rs_rt = decompress(&rs_pjg, &opts).unwrap();
        let cpp_rt = packjpg_cpp_oracle::convert(&rs_pjg, false, 1);
        assert!(cpp_rt.ok && rs_rt == jpg && cpp_rt.data == jpg, "{name}: decompress mismatch");

        // Warmup
        let _ = std::hint::black_box(compress(&jpg, &opts).unwrap());
        let _ = std::hint::black_box(packjpg_cpp_oracle::convert(&jpg, false, 1));
        let _ = std::hint::black_box(decompress(&rs_pjg, &opts).unwrap());
        let _ = std::hint::black_box(packjpg_cpp_oracle::convert(&rs_pjg, false, 1));

        let mut rs_c = Vec::with_capacity(iters);
        let mut cpp_c = Vec::with_capacity(iters);
        let mut rs_d = Vec::with_capacity(iters);
        let mut cpp_d = Vec::with_capacity(iters);

        for _ in 0..iters {
            let t0 = Instant::now();
            let out = compress(&jpg, &opts).unwrap();
            rs_c.push(t0.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(out);

            let t1 = Instant::now();
            let out_c = packjpg_cpp_oracle::convert(&jpg, false, 1);
            cpp_c.push(t1.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(out_c);

            let t2 = Instant::now();
            let out_d = decompress(&rs_pjg, &opts).unwrap();
            rs_d.push(t2.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(out_d);

            let t3 = Instant::now();
            let out_dc = packjpg_cpp_oracle::convert(&rs_pjg, false, 1);
            cpp_d.push(t3.elapsed().as_secs_f64() * 1000.0);
            std::hint::black_box(out_dc);
        }

        let med_rs_c = median_ms(&mut rs_c);
        let med_cpp_c = median_ms(&mut cpp_c);
        let med_rs_d = median_ms(&mut rs_d);
        let med_cpp_d = median_ms(&mut cpp_d);
        let c_ratio = med_rs_c / med_cpp_c;
        println!(
            "{:<22} {:>10} {:>10} {:>9.2} {:>9.2} {:>9.2} {:>9.2} {:>6.2}x",
            name,
            jpg.len(),
            rs_pjg.len(),
            med_rs_c,
            med_cpp_c,
            med_rs_d,
            med_cpp_d,
            c_ratio
        );
    }

    if let Some(hwm) = read_vm_hwm_kib() {
        println!("Combined process VmHWM: {} KiB ({:.2} MiB)", hwm, hwm as f64 / 1024.0);
    }
}
