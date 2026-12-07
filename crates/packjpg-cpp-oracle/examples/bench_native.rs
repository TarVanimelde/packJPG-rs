use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use packjpg::bitops::ByteReader;
use packjpg::context::CodecContext;
use packjpg::error::WarningState;
use packjpg::jpeg_codec::{decode_jpeg, merge_jpeg, read_jpeg, recode_jpeg};
use packjpg::pjg_codec::{
    adapt_icos, check_range_and_build_zdst, pack_pjg, predict_dc, unpack_pjg, unpredict_dc,
};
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

fn make_synthetic_jpeg(width_px: u16, height_px: u16) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    let push16 = |buf: &mut Vec<u8>, v: u16| {
        buf.extend_from_slice(&v.to_be_bytes());
    };
    out.extend_from_slice(&[0xFF, 0xDB]);
    push16(&mut out, 67);
    out.push(0x00);
    out.extend_from_slice(&[8u8; 64]);

    out.extend_from_slice(&[0xFF, 0xC0]);
    push16(&mut out, 11);
    out.push(8);
    push16(&mut out, height_px);
    push16(&mut out, width_px);
    out.extend_from_slice(&[1, 1, 0x11, 0]);

    for tc_th in [0x00u8, 0x10] {
        out.extend_from_slice(&[0xFF, 0xC4]);
        push16(&mut out, 20);
        out.push(tc_th);
        out.push(1);
        out.extend_from_slice(&[0u8; 15]);
        out.push(0x00);
    }

    out.extend_from_slice(&[0xFF, 0xDA]);
    push16(&mut out, 8);
    out.extend_from_slice(&[1, 1, 0x00, 0, 63, 0]);

    let blocks = usize::from(width_px).div_ceil(8) * usize::from(height_px).div_ceil(8);
    let total_bits = blocks * 2;
    let full_bytes = total_bits / 8;
    let rem_bits = total_bits % 8;
    let scan_len = full_bytes + usize::from(rem_bits > 0);
    let mut scan = vec![0u8; scan_len];
    if rem_bits > 0 {
        scan[full_bytes] = (1u8 << (8 - rem_bits)) - 1;
    }
    out.extend_from_slice(&scan);
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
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

fn time_compress_stages(jpg: &[u8], opts: &CodecOptions) -> ([f64; 5], Vec<u8>) {
    let mut reader = ByteReader::new(jpg);
    let magic = reader.read_exact_slice(2).unwrap();
    assert_eq!(magic, [0xFF, 0xD8]);
    let mut ctx = CodecContext::new(opts);
    let mut warnings = WarningState::default();

    let t0 = Instant::now();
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
    let d_read = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    decode_jpeg(
        &mut ctx.bufs,
        &mut ctx.geom,
        &mut ctx.scan,
        &mut ctx.coeffs,
        ctx.settings.err_tol,
        &mut warnings,
    )
    .unwrap();
    let d_decode = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = Instant::now();
    check_range_and_build_zdst(&ctx.geom, &mut ctx.coeffs).unwrap();
    let d_range_zdst = t2.elapsed().as_secs_f64() * 1000.0;

    let t3 = Instant::now();
    adapt_icos(&ctx.geom, &mut ctx.idct);
    predict_dc(&ctx.geom, &ctx.idct, &mut ctx.coeffs);
    let d_dc = t3.elapsed().as_secs_f64() * 1000.0;

    let mut out = Vec::new();
    let t4 = Instant::now();
    pack_pjg(
        &mut ctx.bufs,
        &ctx.geom,
        &mut ctx.coeffs,
        &ctx.settings,
        &mut out,
    )
    .unwrap();
    let d_pack = t4.elapsed().as_secs_f64() * 1000.0;

    ([d_read, d_decode, d_range_zdst, d_dc, d_pack], out)
}

fn time_decompress_stages(pjg: &[u8], opts: &CodecOptions) -> ([f64; 4], Vec<u8>) {
    let mut reader = ByteReader::new(pjg);
    let magic = reader.read_exact_slice(2).unwrap();
    assert_eq!(magic, *b"JS");
    let mut ctx = CodecContext::new(opts);
    let mut warnings = WarningState::default();

    let t0 = Instant::now();
    unpack_pjg(
        &mut reader,
        &mut ctx.bufs,
        &mut ctx.geom,
        &mut ctx.scan,
        &mut ctx.coeffs,
        &mut ctx.settings,
        &mut warnings,
    )
    .unwrap();
    let d_unpack = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    adapt_icos(&ctx.geom, &mut ctx.idct);
    unpredict_dc(&ctx.geom, &ctx.idct, &mut ctx.coeffs);
    let d_dc = t1.elapsed().as_secs_f64() * 1000.0;

    let t2 = Instant::now();
    recode_jpeg(
        &mut ctx.bufs,
        &mut ctx.geom,
        &mut ctx.scan,
        &ctx.coeffs,
        &mut warnings,
    )
    .unwrap();
    let d_recode = t2.elapsed().as_secs_f64() * 1000.0;

    let mut out = Vec::new();
    let t3 = Instant::now();
    merge_jpeg(&ctx.bufs, &mut out).unwrap();
    let d_merge = t3.elapsed().as_secs_f64() * 1000.0;

    ([d_unpack, d_dc, d_recode, d_merge], out)
}

fn run_stages() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let bench_dir = root.join("target/bench_corpus");
    let opts = CodecOptions::default();

    let cases: Vec<(&str, Vec<u8>, usize)> = vec![
        (
            "web_1024x768_base",
            fs::read(bench_dir.join("web_1024x768_base.jpg")).unwrap(),
            5,
        ),
        (
            "prog_1280x960_420",
            fs::read(bench_dir.join("prog_1280x960_420.jpg")).unwrap(),
            5,
        ),
        (
            "photo_2048x1536_444",
            fs::read(bench_dir.join("photo_2048x1536_444.jpg")).unwrap(),
            3,
        ),
        (
            "synthetic_4096x2560",
            make_synthetic_jpeg(4096, 2560),
            3,
        ),
    ];

    let c_names = [
        "read_jpeg",
        "decode_jpeg",
        "check_range+zdst",
        "adapt_icos+pred_dc",
        "pack_pjg",
    ];
    let d_names = [
        "unpack_pjg",
        "adapt_icos+unpred_dc",
        "recode_jpeg",
        "merge_jpeg",
    ];

    for (name, jpg, iters) in cases {
        let (_, pjg_ref) = time_compress_stages(&jpg, &opts);
        let (_, rt_ref) = time_decompress_stages(&pjg_ref, &opts);
        assert_eq!(rt_ref, jpg, "{name}: stage roundtrip mismatch");

        let mut c_samples: [Vec<f64>; 5] = std::array::from_fn(|_| Vec::with_capacity(iters));
        let mut c_totals = Vec::with_capacity(iters);
        let mut d_samples: [Vec<f64>; 4] = std::array::from_fn(|_| Vec::with_capacity(iters));
        let mut d_totals = Vec::with_capacity(iters);

        for _ in 0..iters {
            let (cs, pjg) = time_compress_stages(&jpg, &opts);
            std::hint::black_box(&pjg);
            let c_sum: f64 = cs.iter().sum();
            c_totals.push(c_sum);
            for (i, &v) in cs.iter().enumerate() {
                c_samples[i].push(v);
            }

            let (ds, rt) = time_decompress_stages(&pjg_ref, &opts);
            std::hint::black_box(&rt);
            let d_sum: f64 = ds.iter().sum();
            d_totals.push(d_sum);
            for (i, &v) in ds.iter().enumerate() {
                d_samples[i].push(v);
            }
        }

        let c_med_total = median_ms(&mut c_totals);
        let d_med_total = median_ms(&mut d_totals);
        println!("\n=== {name} ({} B -> {} B) ===", jpg.len(), pjg_ref.len());
        println!("  Compress stages (sum median {c_med_total:.2} ms):");
        for (i, stage) in c_names.iter().enumerate() {
            let m = median_ms(&mut c_samples[i]);
            let pct = (m / c_med_total) * 100.0;
            println!("    {stage:<22} {m:>8.3} ms ({pct:>5.1}%)");
        }
        println!("  Decompress stages (sum median {d_med_total:.2} ms):");
        for (i, stage) in d_names.iter().enumerate() {
            let m = median_ms(&mut d_samples[i]);
            let pct = (m / d_med_total) * 100.0;
            println!("    {stage:<22} {m:>8.3} ms ({pct:>5.1}%)");
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 4 && args[1] == "--single-rss" {
        run_single_rss(&args[2], &args[3]);
        return;
    }
    if args.len() == 2 && args[1] == "--stages" {
        run_stages();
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
