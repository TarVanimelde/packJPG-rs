use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::time::Instant;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use flate2::read::ZlibDecoder;
use packjpg::{compress, convert, CodecOptions, CustomSettings, ErrorTolerance};
use serde::Deserialize;

fn repro_path() -> PathBuf {
    std::env::var_os("PACKJPG_FUZZ_REPRO")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("packjpg_diff_fuzz_repro.bin"))
}

#[derive(Deserialize)]
struct GoldenCorpus {
    cases: BTreeMap<String, GoldenCase>,
}

#[derive(Deserialize)]
struct GoldenCase {
    jpg_zb64: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    All,
    Truncate,
    StructJpg,
    StructPjg,
    Mutate,
    Adversarial,
}

struct Config {
    mode: Mode,
    seed: u64,
    struct_jpg: usize,
    struct_pjg: usize,
    mutate: usize,
}

#[derive(Clone)]
struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed })
    }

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

    fn gen_byte(&mut self) -> u8 {
        (self.next_u64() & 0xFF) as u8
    }
}

#[derive(Default)]
struct ModeStats {
    cases: usize,
    strict_ok: usize,
    perm_ok: usize,
    dm_checks: usize,
    dm_ok: usize,
    roundtrips: usize,
    slow_cases: usize,
    max_rs_ms: f64,
    max_cpp_ms: f64,
}

impl ModeStats {
    fn merge(&mut self, other: &Self) {
        self.cases += other.cases;
        self.strict_ok += other.strict_ok;
        self.perm_ok += other.perm_ok;
        self.dm_checks += other.dm_checks;
        self.dm_ok += other.dm_ok;
        self.roundtrips += other.roundtrips;
        self.slow_cases += other.slow_cases;
        self.max_rs_ms = self.max_rs_ms.max(other.max_rs_ms);
        self.max_cpp_ms = self.max_cpp_ms.max(other.max_cpp_ms);
    }
}

fn decode_zb64(zb64: &str) -> Vec<u8> {
    let compressed = BASE64.decode(zb64).expect("base64");
    let mut dec = ZlibDecoder::new(compressed.as_slice());
    let mut raw = Vec::new();
    dec.read_to_end(&mut raw).expect("zlib");
    raw
}

fn parse_u64_arg(s: &str) -> u64 {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).expect("valid hex seed")
    } else {
        s.parse::<u64>().expect("valid decimal seed")
    }
}

fn parse_args() -> Config {
    let args: Vec<String> = std::env::args().collect();
    let mut cfg = Config {
        mode: Mode::All,
        seed: 0xD1FF_F022_2026_0007,
        struct_jpg: if cfg!(debug_assertions) { 2_000 } else { 20_000 },
        struct_pjg: if cfg!(debug_assertions) { 2_000 } else { 20_000 },
        mutate: if cfg!(debug_assertions) { 3_000 } else { 60_000 },
    };

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => {
                i += 1;
                let v = args.get(i).expect("missing --mode value");
                cfg.mode = match v.as_str() {
                    "all" => Mode::All,
                    "truncate" => Mode::Truncate,
                    "struct-jpg" => Mode::StructJpg,
                    "struct-pjg" => Mode::StructPjg,
                    "mutate" => Mode::Mutate,
                    "adversarial" => Mode::Adversarial,
                    _ => panic!("unknown --mode {v}"),
                };
            }
            "--seed" => {
                i += 1;
                cfg.seed = parse_u64_arg(args.get(i).expect("missing --seed value"));
            }
            "--struct-jpg" => {
                i += 1;
                cfg.struct_jpg = args.get(i).expect("missing --struct-jpg value").parse().unwrap();
            }
            "--struct-pjg" => {
                i += 1;
                cfg.struct_pjg = args.get(i).expect("missing --struct-pjg value").parse().unwrap();
            }
            "--mutate" => {
                i += 1;
                cfg.mutate = args.get(i).expect("missing --mutate value").parse().unwrap();
            }
            other => panic!("unknown argument: {other}"),
        }
        i += 1;
    }
    cfg
}

fn hex_preview(bytes: &[u8]) -> String {
    let n = bytes.len().min(128);
    let mut s = String::with_capacity(n * 3);
    for (idx, &b) in bytes[..n].iter().enumerate() {
        if idx > 0 {
            s.push(' ');
        }
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn dump_repro_and_panic(
    mode: &str,
    idx: usize,
    seed: u64,
    input: &[u8],
    msg: &str,
) -> ! {
    let repro_path = repro_path();
    if let Some(parent) = repro_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&repro_path, input);
    panic!(
        "DIFF FUZZ FAILURE\n  mode={mode} case={idx} seed=0x{seed:016x} len={}\n  repro={}\n  head128={}\n  detail={msg}",
        input.len(),
        repro_path.display(),
        hex_preview(input)
    );
}

fn run_rust_convert_guarded(
    mode: &str,
    idx: usize,
    seed: u64,
    input: &[u8],
    opts: &CodecOptions,
) -> (Result<Vec<u8>, String>, f64) {
    let t0 = Instant::now();
    let res = catch_unwind(AssertUnwindSafe(|| convert(input, opts)));
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    match res {
        Ok(Ok(bytes)) => (Ok(bytes), ms),
        Ok(Err(e)) => (Err(e.to_string()), ms),
        Err(_) => dump_repro_and_panic(mode, idx, seed, input, &format!("Rust panic under {opts:?}")),
    }
}

#[allow(clippy::too_many_arguments)]
fn check_roundtrip_pair(
    mode: &str,
    idx: usize,
    seed: u64,
    orig_input: &[u8],
    encoded: &[u8],
    discard_meta: bool,
    err_tol: ErrorTolerance,
    stats: &mut ModeStats,
) {
    let tol_num = match err_tol {
        ErrorTolerance::Strict => 1,
        ErrorTolerance::Permissive => 2,
    };
    let opts = CodecOptions {
        discard_meta,
        error_tolerance: err_tol,
        custom_settings: None,
    };
    let (rs_rt, rs_ms) = run_rust_convert_guarded(mode, idx, seed, encoded, &opts);
    let t_cpp = Instant::now();
    let cpp_rt = packjpg_cpp_oracle::convert(encoded, discard_meta, tol_num);
    let cpp_ms = t_cpp.elapsed().as_secs_f64() * 1000.0;

    stats.max_rs_ms = stats.max_rs_ms.max(rs_ms);
    stats.max_cpp_ms = stats.max_cpp_ms.max(cpp_ms);
    stats.roundtrips += 1;

    if rs_ms > 5000.0 || cpp_ms > 5000.0 {
        dump_repro_and_panic(
            mode,
            idx,
            seed,
            encoded,
            &format!("roundtrip timeout (>5s): rs={rs_ms:.1}ms cpp={cpp_ms:.1}ms"),
        );
    }

    if rs_rt.is_ok() != cpp_rt.ok {
        dump_repro_and_panic(
            mode,
            idx,
            seed,
            orig_input,
            &format!(
                "roundtrip ok mismatch (tol={tol_num}, dm={discard_meta}): rs={rs_rt:?}, cpp_ok={}, cpp_err={:?}",
                cpp_rt.ok, cpp_rt.err_msg
            ),
        );
    }
    if let Ok(rs_bytes) = rs_rt {
        if rs_bytes != cpp_rt.data {
            dump_repro_and_panic(
                mode,
                idx,
                seed,
                orig_input,
                &format!(
                    "roundtrip byte mismatch (tol={tol_num}, dm={discard_meta}): rs_len={} cpp_len={}",
                    rs_bytes.len(),
                    cpp_rt.data.len()
                ),
            );
        }
    }
}

fn check_diff_case(
    mode: &str,
    idx: usize,
    seed: u64,
    input: &[u8],
    check_dm: bool,
    stats: &mut ModeStats,
) {
    stats.cases += 1;
    let strict = CodecOptions::default();
    let permissive = CodecOptions {
        error_tolerance: ErrorTolerance::Permissive,
        ..CodecOptions::default()
    };

    // 1. Strict
    let t_cpp_s = Instant::now();
    let cpp_s = packjpg_cpp_oracle::convert(input, false, 1);
    let cpp_s_ms = t_cpp_s.elapsed().as_secs_f64() * 1000.0;
    let (rs_s, rs_s_ms) = run_rust_convert_guarded(mode, idx, seed, input, &strict);

    stats.max_rs_ms = stats.max_rs_ms.max(rs_s_ms);
    stats.max_cpp_ms = stats.max_cpp_ms.max(cpp_s_ms);
    if rs_s_ms > 500.0 || cpp_s_ms > 500.0 {
        stats.slow_cases += 1;
        eprintln!(
            "SLOW [{mode} #{idx}] strict len={}: rs={rs_s_ms:.1}ms cpp={cpp_s_ms:.1}ms",
            input.len()
        );
    }
    if rs_s_ms > 5000.0 || cpp_s_ms > 5000.0 {
        dump_repro_and_panic(
            mode,
            idx,
            seed,
            input,
            &format!("strict timeout (>5s): rs={rs_s_ms:.1}ms cpp={cpp_s_ms:.1}ms"),
        );
    }
    if rs_s.is_ok() != cpp_s.ok {
        dump_repro_and_panic(
            mode,
            idx,
            seed,
            input,
            &format!(
                "strict ok mismatch: rs={rs_s:?}, cpp_ok={}, cpp_err={:?}",
                cpp_s.ok, cpp_s.err_msg
            ),
        );
    }
    if let Ok(rs_bytes) = rs_s {
        stats.strict_ok += 1;
        if rs_bytes != cpp_s.data {
            dump_repro_and_panic(
                mode,
                idx,
                seed,
                input,
                &format!(
                    "strict byte mismatch: rs_len={} cpp_len={}",
                    rs_bytes.len(),
                    cpp_s.data.len()
                ),
            );
        }
        check_roundtrip_pair(
            mode,
            idx,
            seed,
            input,
            &rs_bytes,
            false,
            ErrorTolerance::Strict,
            stats,
        );
    }

    // 2. Permissive
    let t_cpp_p = Instant::now();
    let cpp_p = packjpg_cpp_oracle::convert(input, false, 2);
    let cpp_p_ms = t_cpp_p.elapsed().as_secs_f64() * 1000.0;
    let (rs_p, rs_p_ms) = run_rust_convert_guarded(mode, idx, seed, input, &permissive);

    stats.max_rs_ms = stats.max_rs_ms.max(rs_p_ms);
    stats.max_cpp_ms = stats.max_cpp_ms.max(cpp_p_ms);
    if rs_p_ms > 5000.0 || cpp_p_ms > 5000.0 {
        dump_repro_and_panic(
            mode,
            idx,
            seed,
            input,
            &format!("permissive timeout (>5s): rs={rs_p_ms:.1}ms cpp={cpp_p_ms:.1}ms"),
        );
    }
    if rs_p.is_ok() != cpp_p.ok {
        dump_repro_and_panic(
            mode,
            idx,
            seed,
            input,
            &format!(
                "permissive ok mismatch: rs={rs_p:?}, cpp_ok={}, cpp_err={:?}",
                cpp_p.ok, cpp_p.err_msg
            ),
        );
    }
    if let Ok(rs_p_bytes) = rs_p {
        stats.perm_ok += 1;
        if rs_p_bytes != cpp_p.data {
            dump_repro_and_panic(
                mode,
                idx,
                seed,
                input,
                &format!(
                    "permissive byte mismatch: rs_len={} cpp_len={}",
                    rs_p_bytes.len(),
                    cpp_p.data.len()
                ),
            );
        }
        check_roundtrip_pair(
            mode,
            idx,
            seed,
            input,
            &rs_p_bytes,
            false,
            ErrorTolerance::Permissive,
            stats,
        );
    }

    // 3. discard_meta strict
    if check_dm {
        stats.dm_checks += 1;
        let dm = CodecOptions {
            discard_meta: true,
            ..CodecOptions::default()
        };
        let cpp_dm = packjpg_cpp_oracle::convert(input, true, 1);
        let (rs_dm, rs_dm_ms) = run_rust_convert_guarded(mode, idx, seed, input, &dm);
        stats.max_rs_ms = stats.max_rs_ms.max(rs_dm_ms);
        if rs_dm.is_ok() != cpp_dm.ok {
            dump_repro_and_panic(
                mode,
                idx,
                seed,
                input,
                &format!(
                    "discard_meta ok mismatch: rs={rs_dm:?}, cpp_ok={}, cpp_err={:?}",
                    cpp_dm.ok, cpp_dm.err_msg
                ),
            );
        }
        if let Ok(rs_dm_bytes) = rs_dm {
            stats.dm_ok += 1;
            if rs_dm_bytes != cpp_dm.data {
                dump_repro_and_panic(
                    mode,
                    idx,
                    seed,
                    input,
                    &format!(
                        "discard_meta byte mismatch: rs_len={} cpp_len={}",
                        rs_dm_bytes.len(),
                        cpp_dm.data.len()
                    ),
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_min_1cmp_jpeg(
    dqt_16: Option<[u16; 64]>,
    extra_prefix: &[u8],
    sof_marker: u8,
    width: u16,
    height: u16,
    sos_tail: [u8; 3],
    dri: Option<u16>,
    entropy: &[u8],
    trailer: &[u8],
) -> Vec<u8> {
    let mut jpg = vec![0xFF, 0xD8];
    jpg.extend_from_slice(extra_prefix);
    if let Some(vals) = dqt_16 {
        jpg.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x83, 0x10]);
        for v in vals {
            jpg.extend_from_slice(&v.to_be_bytes());
        }
    } else {
        jpg.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
        jpg.extend(std::iter::repeat_n(0x08u8, 64));
    }
    jpg.extend_from_slice(&[0xFF, sof_marker, 0x00, 0x0B, 0x08]);
    jpg.extend_from_slice(&height.to_be_bytes());
    jpg.extend_from_slice(&width.to_be_bytes());
    jpg.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
    for tc_th in [0x00u8, 0x10] {
        jpg.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, tc_th, 1]);
        jpg.extend(std::iter::repeat_n(0x00u8, 15));
        jpg.push(0x00);
    }
    if let Some(interval) = dri {
        jpg.extend_from_slice(&[0xFF, 0xDD, 0x00, 0x04]);
        jpg.extend_from_slice(&interval.to_be_bytes());
    }
    jpg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00]);
    jpg.extend_from_slice(&sos_tail);
    jpg.extend_from_slice(entropy);
    jpg.extend_from_slice(&[0xFF, 0xD9]);
    jpg.extend_from_slice(trailer);
    jpg
}

struct SeedBank {
    jpg_seeds: Vec<Vec<u8>>,
    pjg_seeds: Vec<Vec<u8>>,
    all_seeds: Vec<Vec<u8>>,
    trunc_targets: Vec<(String, Vec<u8>)>,
}

fn load_seeds(root: &Path) -> SeedBank {
    let mut jpg_seeds = Vec::new();
    let mut pjg_seeds = Vec::new();
    let mut trunc_targets = Vec::new();

    let golden: GoldenCorpus = serde_json::from_str(
        &fs::read_to_string(root.join("crates/packjpg/tests/fixtures/golden_corpus.json"))
            .unwrap(),
    )
    .unwrap();
    let mut golden_cases: Vec<(String, Vec<u8>)> = Vec::new();
    for (name, case) in golden.cases {
        let jpg = decode_zb64(&case.jpg_zb64);
        golden_cases.push((name, jpg));
    }

    // Synthetic edge JPEGs (1x1, byte-aligned padbit == -1, 16-bit DQT boundary)
    let jpg_1x1 = build_min_1cmp_jpeg(None, &[], 0xC0, 1, 1, [0x00, 0x3F, 0x00], None, &[0x00], &[]);
    let jpg_aligned = build_min_1cmp_jpeg(
        None,
        &[],
        0xC0,
        16,
        8,
        [0x00, 0x3F, 0x00],
        None,
        &[0x00],
        &[],
    );
    let mut dqt16 = [1u16; 64];
    dqt16[0] = 65535;
    dqt16[1] = 2047;
    dqt16[2] = 2048;
    dqt16[63] = 4096;
    let jpg_dqt16 = build_min_1cmp_jpeg(
        Some(dqt16),
        &[],
        0xC0,
        8,
        8,
        [0x00, 0x3F, 0x00],
        None,
        &[0x00],
        b"TRAILER_DATA",
    );
    let mut jpg_dri = build_min_1cmp_jpeg(
        None,
        &[],
        0xC0,
        16,
        8,
        [0x00, 0x3F, 0x00],
        Some(1),
        &[0x00, 0xFF, 0xD0, 0x00],
        &[],
    );
    // Check dri validity; if golden has dri cases too, both are covered
    if compress(&jpg_dri, &CodecOptions::default()).is_err() {
        jpg_dri = golden_cases
            .iter()
            .find(|(n, _)| n.contains("dri") || n.contains("rst"))
            .map_or_else(|| jpg_1x1.clone(), |(_, d)| d.clone());
    }

    let push_pjg_variants = |jpg: &[u8], out_pjg: &mut Vec<Vec<u8>>, rich: bool| {
        if let Ok(pjg_def) = compress(jpg, &CodecOptions::default()) {
            out_pjg.push(pjg_def);
        }
        if let Ok(pjg_dm) = compress(
            jpg,
            &CodecOptions {
                discard_meta: true,
                ..CodecOptions::default()
            },
        ) {
            out_pjg.push(pjg_dm);
        }
        if rich {
            for &nt in &[0u8, 6, 7, 10] {
                for &sc in &[1u8, 10, 49] {
                    if let Ok(pjg_c) = compress(
                        jpg,
                        &CodecOptions {
                            custom_settings: Some(CustomSettings {
                                nois_trs: [nt; 4],
                                segm_cnt: [sc; 4],
                            }),
                            ..CodecOptions::default()
                        },
                    ) {
                        out_pjg.push(pjg_c);
                    }
                }
            }
        }
    };

    for (name, jpg) in &golden_cases {
        jpg_seeds.push(jpg.clone());
        push_pjg_variants(jpg, &mut pjg_seeds, true);
        if matches!(
            name.as_str(),
            "gray_15x17" | "ycbcr_420_32x24" | "cmyk_16x16" | "progressive_40x32"
        ) || name.contains("rst")
            || name.contains("dri")
            || name.contains("trailer")
        {
            if let Ok(pjg) = compress(jpg, &CodecOptions::default()) {
                trunc_targets.push((format!("{name}.pjg"), pjg));
            }
            trunc_targets.push((format!("{name}.jpg"), jpg.clone()));
        }
    }

    for (tag, syn) in [
        ("syn_1x1", jpg_1x1),
        ("syn_aligned", jpg_aligned),
        ("syn_dqt16", jpg_dqt16),
        ("syn_dri", jpg_dri),
    ] {
        jpg_seeds.push(syn.clone());
        push_pjg_variants(&syn, &mut pjg_seeds, true);
        if let Ok(pjg) = compress(&syn, &CodecOptions::default()) {
            trunc_targets.push((format!("{tag}.pjg"), pjg));
        }
        trunc_targets.push((format!("{tag}.jpg"), syn));
    }

    let custom_rep = compress(
        &golden_cases[0].1,
        &CodecOptions {
            custom_settings: Some(CustomSettings {
                nois_trs: [7, 2, 10, 0],
                segm_cnt: [1, 17, 49, 10],
            }),
            ..CodecOptions::default()
        },
    )
    .unwrap();
    trunc_targets.push(("custom_settings.pjg".to_string(), custom_rep));

    let max_ext_seed = if cfg!(debug_assertions) { 4096 } else { 8192 };
    let ext_path = root.join("crates/packjpg/tests/fixtures/golden_extended.json");
    if ext_path.is_file() {
        let ext: GoldenCorpus = serde_json::from_str(&fs::read_to_string(ext_path).unwrap()).unwrap();
        for (_name, case) in ext.cases {
            let jpg = decode_zb64(&case.jpg_zb64);
            if jpg.len() <= max_ext_seed {
                jpg_seeds.push(jpg.clone());
                push_pjg_variants(&jpg, &mut pjg_seeds, true);
            }
        }
    }

    let corpus_dir = root.join("target/equiv_corpus");
    if corpus_dir.is_dir() {
        for sub in ["valid", "permissive_only", "negative"] {
            let dir = corpus_dir.join(sub);
            if !dir.is_dir() {
                continue;
            }
            let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.ok().map(|de| de.path()))
                .filter(|p| p.is_file())
                .collect();
            entries.sort();
            for p in entries {
                if let Ok(bytes) = fs::read(&p) {
                    if bytes.len() <= 4096 {
                        if bytes.starts_with(&[0xFF, 0xD8]) {
                            jpg_seeds.push(bytes.clone());
                            if sub == "valid" {
                                if let Ok(pjg) = compress(&bytes, &CodecOptions::default()) {
                                    pjg_seeds.push(pjg);
                                }
                            }
                        } else if bytes.starts_with(b"JS") {
                            pjg_seeds.push(bytes);
                        }
                    }
                }
            }
        }
    }

    let mut all_seeds = Vec::with_capacity(jpg_seeds.len() + pjg_seeds.len());
    all_seeds.extend(jpg_seeds.iter().cloned());
    all_seeds.extend(pjg_seeds.iter().cloned());

    SeedBank {
        jpg_seeds,
        pjg_seeds,
        all_seeds,
        trunc_targets,
    }
}

fn run_truncate(seed: u64, bank: &SeedBank) -> ModeStats {
    let mut stats = ModeStats::default();
    let mut case_idx = 0usize;
    for (_name, buf) in &bank.trunc_targets {
        let n = buf.len();
        let mut cuts = Vec::new();
        if n <= 512 {
            cuts.extend(0..=n);
        } else {
            cuts.extend(0..=160);
            cuts.extend((n - 160)..=n);
            let span = n - 320;
            let interior = 80usize;
            for step in 1..interior {
                cuts.push(160 + (span * step) / interior);
            }
            cuts.sort_unstable();
            cuts.dedup();
        }
        for cut in cuts {
            check_diff_case("truncate", case_idx, seed, &buf[..cut], true, &mut stats);
            case_idx += 1;
        }
    }
    stats
}

fn run_adversarial(seed: u64, bank: &SeedBank) -> ModeStats {
    let mut stats = ModeStats::default();
    let mut payloads: Vec<Vec<u8>> = Vec::new();

    // 1. Extreme dimensions & SOF edge cases
    for &(w, h) in &[(65535u16, 65535u16), (1, 65535), (65535, 1), (0, 8), (8, 0)] {
        payloads.push(build_min_1cmp_jpeg(
            None,
            &[],
            0xC0,
            w,
            h,
            [0x00, 0x3F, 0x00],
            None,
            &[0x00],
            &[],
        ));
    }

    // 2. Duplicate SOF markers
    {
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
        j.extend(std::iter::repeat_n(0x08u8, 64));
        j.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00]);
        j.extend_from_slice(&[0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00]);
        j.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0x00, 0xFF, 0xD9]);
        payloads.push(j);
    }

    // 3. 8-bit & 16-bit DQT zero entries and edge thresholds
    let mut q8_zero = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
    q8_zero.extend(std::iter::repeat_n(0x08u8, 64));
    q8_zero[15] = 0;
    q8_zero.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00]);
    q8_zero.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0x00, 0xFF, 0xD9]);
    payloads.push(q8_zero);

    for &v in &[0u16, 1, 2047, 2048, 4095, 4096, 65535] {
        let mut vals = [8u16; 64];
        vals[0] = v;
        payloads.push(build_min_1cmp_jpeg(
            Some(vals),
            &[],
            0xC0,
            8,
            8,
            [0x00, 0x3F, 0x00],
            None,
            &[0x00],
            &[],
        ));
        vals[0] = 8;
        vals[19] = v;
        payloads.push(build_min_1cmp_jpeg(
            Some(vals),
            &[],
            0xC0,
            8,
            8,
            [0x00, 0x3F, 0x00],
            None,
            &[0x00],
            &[],
        ));
    }

    // 4. DHT Kraft overflow & 256-symbol DHT
    {
        let mut kraft = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
        kraft.extend(std::iter::repeat_n(0x08u8, 64));
        kraft.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00]);
        kraft.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x23, 0x00, 0x10]);
        kraft.extend(std::iter::repeat_n(0x00u8, 15));
        kraft.extend(0u8..16);
        kraft.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0x00, 0xFF, 0xD9]);
        payloads.push(kraft);

        let mut sym256 = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00];
        sym256.extend(std::iter::repeat_n(0x08u8, 64));
        sym256.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00]);
        sym256.extend_from_slice(&[0xFF, 0xC4, 0x01, 0x13, 0x10]);
        sym256.extend(std::iter::repeat_n(0x00u8, 7));
        sym256.push(0xFF);
        sym256.push(0x01);
        sym256.extend(std::iter::repeat_n(0x00u8, 7));
        sym256.extend(0u8..=255);
        sym256.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0x00, 0xFF, 0xD9]);
        payloads.push(sym256);
    }

    // 5. Progressive SOS bad params
    for &tail in &[
        [0x05u8, 0x01, 0x00],
        [0x00, 0x3F, 0x00],
        [0x01, 0x3F, 0xC0],
        [0x01, 0x3F, 0x0C],
        [0x01, 0x3F, 0x12],
        [0x00, 0x00, 0x10],
    ] {
        payloads.push(build_min_1cmp_jpeg(
            None,
            &[],
            0xC2,
            8,
            8,
            tail,
            None,
            &[0x00],
            &[],
        ));
    }

    // 6. 0xFF fill-byte storms and DRI/RST edge cases
    let storm = vec![0xFFu8; 4096];
    payloads.push(build_min_1cmp_jpeg(
        None,
        &storm,
        0xC0,
        8,
        8,
        [0x00, 0x3F, 0x00],
        None,
        &[0x00],
        &[],
    ));
    payloads.push(build_min_1cmp_jpeg(
        None,
        &[],
        0xC0,
        8,
        8,
        [0x00, 0x3F, 0x00],
        Some(0),
        &[0x00],
        &[],
    ));
    payloads.push(build_min_1cmp_jpeg(
        None,
        &[],
        0xC0,
        8,
        8,
        [0x00, 0x3F, 0x00],
        Some(1),
        &[0x00, 0xFF, 0xD3],
        &[],
    ));

    // 7. PJG adversarial header/version/custom-settings/spin streams
    for ver in 0x00u8..=0x22 {
        payloads.push(vec![b'J', b'S', ver]);
        payloads.push(vec![b'J', b'S', ver, 0x80, 0x00, 0xFF]);
    }
    payloads.push(b"JS\x00\x0b\x00\x00\x00\x01\x01\x01\x01\x19\x00".to_vec());
    payloads.push(b"JS\x00\x00\x00\x00\x00\x00\x01\x01\x01\x19\x00".to_vec());
    payloads.push(b"JS\x00\x00\x00\x00\x00\x32\x01\x01\x01\x19\x00".to_vec());
    let mut stacked = b"JS".to_vec();
    for _ in 0..100 {
        stacked.extend_from_slice(&[0x00, 6, 6, 6, 6, 10, 10, 10, 10]);
    }
    stacked.extend_from_slice(&[0x19, 0x00, 0x00, 0x00]);
    payloads.push(stacked);

    for &pat in &[0x00u8, 0xFF, 0x80, 0x55, 0xAA] {
        for &len in &[1usize, 2, 3, 4, 8, 16, 32, 64] {
            let mut p = vec![b'J', b'S', 0x19];
            p.extend(std::iter::repeat_n(pat, len));
            payloads.push(p);
        }
    }

    // Splice valid PJG header prefix with repetitive arithmetic payloads
    if let Some(pjg) = bank.pjg_seeds.first() {
        for &fill in &[0x00u8, 0xFF, 0x80] {
            let cut = pjg.len().min(32);
            let mut s = pjg[..cut].to_vec();
            s.extend(std::iter::repeat_n(fill, 64));
            payloads.push(s);
        }
    }

    for (idx, p) in payloads.iter().enumerate() {
        check_diff_case("adversarial", idx, seed, p, true, &mut stats);
    }
    stats
}

struct JpgSeg {
    marker: u8,
    bytes: Vec<u8>,
}

fn split_jpeg_segments(jpg: &[u8]) -> (Vec<JpgSeg>, Vec<u8>, Vec<u8>) {
    let mut segs = Vec::new();
    let mut pos = 2usize;
    while pos + 1 < jpg.len() {
        if jpg[pos] != 0xFF {
            pos += 1;
            continue;
        }
        while pos + 1 < jpg.len() && jpg[pos + 1] == 0xFF {
            pos += 1;
        }
        if pos + 1 >= jpg.len() {
            break;
        }
        let m = jpg[pos + 1];
        if m == 0xD9 {
            return (segs, Vec::new(), jpg[pos..].to_vec());
        }
        if m == 0x00 || (0xD0..=0xD8).contains(&m) {
            segs.push(JpgSeg {
                marker: m,
                bytes: jpg[pos..pos + 2].to_vec(),
            });
            pos += 2;
            continue;
        }
        if pos + 4 > jpg.len() {
            break;
        }
        let seglen = u16::from_be_bytes([jpg[pos + 2], jpg[pos + 3]]) as usize;
        let next_pos = (pos + 2 + seglen).min(jpg.len());
        segs.push(JpgSeg {
            marker: m,
            bytes: jpg[pos..next_pos].to_vec(),
        });
        pos = next_pos;
        if m == 0xDA {
            // Find EOI after SOS
            let mut entropy_end = jpg.len();
            let mut sp = pos;
            while sp + 1 < jpg.len() {
                if jpg[sp] == 0xFF {
                    let b = jpg[sp + 1];
                    if b == 0xD9 {
                        entropy_end = sp;
                        break;
                    }
                    if b == 0x00 || (0xD0..=0xD7).contains(&b) || b == 0xFF {
                        sp += 2;
                        continue;
                    }
                    if sp + 4 <= jpg.len() {
                        let sl = u16::from_be_bytes([jpg[sp + 2], jpg[sp + 3]]) as usize;
                        sp = (sp + 2 + sl).min(jpg.len());
                        continue;
                    }
                }
                sp += 1;
            }
            let entropy = jpg[pos..entropy_end].to_vec();
            let tail = jpg[entropy_end..].to_vec();
            return (segs, entropy, tail);
        }
    }
    (segs, Vec::new(), Vec::new())
}

fn mutate_struct_jpg(jpg: &[u8], rng: &mut XorShift64) -> Vec<u8> {
    let (mut segs, mut entropy, mut tail) = split_jpeg_segments(jpg);
    if segs.is_empty() {
        return jpg.to_vec();
    }

    let ops = 1 + rng.gen_range(3);
    for _ in 0..ops {
        match rng.gen_range(8) {
            0 => {
                // Mutate SOF / DQT / DHT / DRI / SOS header payload bytes
                let s_idx = rng.gen_range(segs.len());
                let seg = &mut segs[s_idx];
                if seg.bytes.len() > 4 {
                    let b_idx = 4 + rng.gen_range(seg.bytes.len() - 4);
                    seg.bytes[b_idx] = match rng.gen_range(3) {
                        0 => seg.bytes[b_idx] ^ (1 << rng.gen_range(8)),
                        1 => [0x00, 0x01, 0x08, 0x10, 0x11, 0x3F, 0x7F, 0xFF][rng.gen_range(8)],
                        _ => rng.gen_byte(),
                    };
                }
            }
            1 => {
                // Duplicate or drop a segment
                if !segs.is_empty() {
                    let s_idx = rng.gen_range(segs.len());
                    if rng.gen_range(2) == 0 && segs.len() < 32 {
                        let dup = JpgSeg {
                            marker: segs[s_idx].marker,
                            bytes: segs[s_idx].bytes.clone(),
                        };
                        segs.insert(s_idx, dup);
                    } else if segs.len() > 1 {
                        segs.remove(s_idx);
                    }
                }
            }
            2 => {
                // Swap adjacent segments
                if segs.len() >= 2 {
                    let s_idx = rng.gen_range(segs.len() - 1);
                    segs.swap(s_idx, s_idx + 1);
                }
            }
            3 => {
                // Inject or drop RST / 0xFF 0x00 / 0xFF 0xFF 0x00 in entropy
                if entropy.len() >= 2 && rng.gen_range(3) == 0 {
                    let p = rng.gen_range(entropy.len() - 1);
                    let seq: &[u8] = match rng.gen_range(4) {
                        0 => &[0xFF, 0x00],
                        1 => &[0xFF, 0xFF, 0x00],
                        2 => &[0xFF, 0xD0 + (rng.gen_range(8) as u8)],
                        _ => &[0x00, 0xFF],
                    };
                    entropy.splice(p..p, seq.iter().copied());
                } else if !entropy.is_empty() {
                    let p = rng.gen_range(entropy.len());
                    entropy[p] ^= 1u8 << rng.gen_range(8);
                }
            }
            4 => {
                // Flip trailing bits of entropy (padbit edge cases)
                if !entropy.is_empty() {
                    let last = entropy.len() - 1;
                    entropy[last] ^= 1u8 << rng.gen_range(8);
                }
            }
            5 => {
                // Truncate or extend entropy
                if !entropy.is_empty() && rng.gen_range(2) == 0 {
                    let cut = rng.gen_range(entropy.len() + 1);
                    entropy.truncate(cut);
                } else {
                    let add = 1 + rng.gen_range(32);
                    let b = rng.gen_byte();
                    entropy.extend(std::iter::repeat_n(b, add));
                }
            }
            6 => {
                // Mutate or strip EOI / trailer
                match rng.gen_range(3) {
                    0 => tail.clear(),
                    1 => {
                        let extra = 1 + rng.gen_range(32);
                        for _ in 0..extra {
                            tail.push(rng.gen_byte());
                        }
                    }
                    _ => {
                        if !tail.is_empty() {
                            let p = rng.gen_range(tail.len());
                            tail[p] ^= 1u8 << rng.gen_range(8);
                        }
                    }
                }
            }
            _ => {
                // Adjust SOF dimensions slightly or insert DRI
                for seg in &mut segs {
                    if (0xC0..=0xC2).contains(&seg.marker) && seg.bytes.len() >= 9 {
                        let dim = 1u16 + (rng.gen_range(64) as u16);
                        let off = if rng.gen_range(2) == 0 { 5 } else { 7 };
                        seg.bytes[off..off + 2].copy_from_slice(&dim.to_be_bytes());
                        break;
                    }
                }
            }
        }
    }

    let mut out = Vec::with_capacity(2 + jpg.len() + 64);
    out.extend_from_slice(&[0xFF, 0xD8]);
    for seg in &segs {
        out.extend_from_slice(&seg.bytes);
    }
    out.extend_from_slice(&entropy);
    out.extend_from_slice(&tail);
    out
}

fn mutate_struct_pjg(pjg: &[u8], seed_pjgs: &[Vec<u8>], rng: &mut XorShift64) -> Vec<u8> {
    let mut buf = pjg[..pjg.len().min(64 * 1024)].to_vec();
    if buf.len() < 4 {
        buf = vec![b'J', b'S', 0x19, 0x00, 0x00, 0x00, 0x00, 0x00];
    }

    // Locate end of optional 0x00 custom-settings blocks
    let mut ver_pos = 2usize;
    while ver_pos < buf.len() && buf[ver_pos] == 0x00 && ver_pos + 9 <= buf.len() {
        ver_pos += 9;
    }

    let ops = 1 + rng.gen_range(3);
    for _ in 0..ops {
        let body_start = (ver_pos + 1).min(buf.len());
        match rng.gen_range(7) {
            0 => {
                // Flip bit in arithmetic stream (weighted to head, middle, or tail)
                if body_start < buf.len() {
                    let span = buf.len() - body_start;
                    let off = match rng.gen_range(3) {
                        0 => rng.gen_range(span.clamp(1, 32)),
                        1 => rng.gen_range(span),
                        _ => span.saturating_sub(1 + rng.gen_range(16)),
                    };
                    buf[body_start + off] ^= 1u8 << rng.gen_range(8);
                }
            }
            1 => {
                // Byte overwrite in arithmetic body with interesting run bytes
                if body_start < buf.len() {
                    let idx = body_start + rng.gen_range(buf.len() - body_start);
                    const BYTES: [u8; 6] = [0x00, 0x01, 0x7F, 0x80, 0xFE, 0xFF];
                    buf[idx] = if rng.gen_range(2) == 0 {
                        BYTES[rng.gen_range(BYTES.len())]
                    } else {
                        rng.gen_byte()
                    };
                }
            }
            2 => {
                // Inject or mutate 0x00 custom settings header block before version
                if rng.gen_range(2) == 0 && buf.len() >= 3 {
                    let block = [
                        0x00u8,
                        (rng.gen_range(13)) as u8,
                        (rng.gen_range(12)) as u8,
                        6,
                        0,
                        (rng.gen_range(52)) as u8,
                        10,
                        49,
                        1,
                    ];
                    buf.splice(2..2, block);
                    ver_pos += 9;
                } else {
                    let lim = ver_pos.min(buf.len());
                    if lim > 2 {
                        let idx = 2 + rng.gen_range(lim - 2);
                        buf[idx] = rng.gen_byte();
                    }
                }
            }
            3 => {
                // Vary version byte
                if ver_pos < buf.len() {
                    buf[ver_pos] = [0x00, 0x14, 0x18, 0x19, 0x1A, 0xFF][rng.gen_range(6)];
                }
            }
            4 => {
                // Insert 0x00 or 0xFF run in arithmetic body
                if body_start <= buf.len() && buf.len() < 64 * 1024 {
                    let pos = if body_start < buf.len() {
                        body_start + rng.gen_range(buf.len() - body_start + 1)
                    } else {
                        buf.len()
                    };
                    let val = if rng.gen_range(2) == 0 { 0x00u8 } else { 0xFFu8 };
                    let count = 1 + rng.gen_range(16);
                    buf.splice(pos..pos, std::iter::repeat_n(val, count));
                }
            }
            5 => {
                // Cross-splice PJG body from another PJG
                if !seed_pjgs.is_empty() && body_start <= buf.len() {
                    let other = &seed_pjgs[rng.gen_range(seed_pjgs.len())];
                    if other.len() > 4 {
                        let cut = body_start + rng.gen_range((buf.len() - body_start).max(1));
                        let take_start = rng.gen_range(other.len());
                        let take_len = (1 + rng.gen_range(128)).min(other.len() - take_start);
                        buf.truncate(cut.min(buf.len()));
                        buf.extend_from_slice(&other[take_start..take_start + take_len]);
                    }
                }
            }
            _ => {
                // Truncate inside body or right after version/custom header
                if buf.len() > 2 {
                    let cut = rng.gen_range(buf.len() + 1);
                    buf.truncate(cut.max(2));
                    ver_pos = ver_pos.min(buf.len());
                }
            }
        }
    }
    if buf.len() >= 2 {
        buf[0] = b'J';
        buf[1] = b'S';
    }
    buf
}

fn mutate_generic(seed_a: &[u8], seed_b: &[u8], rng: &mut XorShift64) -> Vec<u8> {
    if rng.gen_range(20) == 0 {
        let len = rng.gen_range(513);
        let mut r = Vec::with_capacity(len);
        for _ in 0..len {
            r.push(rng.gen_byte());
        }
        return r;
    }

    const MAX_CAP: usize = 256 * 1024;
    let mut buf = seed_a[..seed_a.len().min(MAX_CAP)].to_vec();
    let ops = 1 + rng.gen_range(4);

    for _ in 0..ops {
        if buf.is_empty() {
            let n = 1 + rng.gen_range(64.min(seed_b.len()).max(1));
            buf.extend_from_slice(&seed_b[..n.min(seed_b.len())]);
            continue;
        }
        match rng.gen_range(9) {
            0 => {
                let idx = rng.gen_range(buf.len());
                buf[idx] ^= 1u8 << rng.gen_range(8);
            }
            1 => {
                let idx = rng.gen_range(buf.len());
                const INTERESTING: [u8; 10] = [0x00, 0x01, 0x7F, 0x80, 0xC0, 0xC2, 0xDA, 0xDD, 0xFE, 0xFF];
                buf[idx] = if rng.gen_range(2) == 0 {
                    INTERESTING[rng.gen_range(INTERESTING.len())]
                } else {
                    rng.gen_byte()
                };
            }
            2 => {
                // Interesting u16 or u32 overwrite
                if buf.len() >= 4 && rng.gen_range(2) == 0 {
                    let idx = rng.gen_range(buf.len() - 3);
                    const U32_VALS: [u32; 4] = [0, 1, 0xFFFF_FFFF, 0x8000_0000];
                    buf[idx..idx + 4].copy_from_slice(&U32_VALS[rng.gen_range(4)].to_be_bytes());
                } else if buf.len() >= 2 {
                    let idx = rng.gen_range(buf.len() - 1);
                    const U16_VALS: [u16; 5] = [0, 1, 2048, 0x7FFF, 0xFFFF];
                    buf[idx..idx + 2].copy_from_slice(&U16_VALS[rng.gen_range(5)].to_be_bytes());
                }
            }
            3 => {
                // Arithmetic delta +/- 1..=32
                let idx = rng.gen_range(buf.len());
                let delta = 1 + (rng.gen_range(32) as u8);
                buf[idx] = if rng.gen_range(2) == 0 {
                    buf[idx].wrapping_add(delta)
                } else {
                    buf[idx].wrapping_sub(delta)
                };
            }
            4 => {
                let cut = rng.gen_range(buf.len() + 1);
                buf.truncate(cut);
            }
            5 => {
                if buf.len() < MAX_CAP {
                    let pos = rng.gen_range(buf.len() + 1);
                    let chunk_len = (1 + rng.gen_range(32)).min(MAX_CAP - buf.len());
                    let val = rng.gen_byte();
                    buf.splice(pos..pos, std::iter::repeat_n(val, chunk_len));
                }
            }
            6 => {
                if buf.len() > 2 {
                    let a = rng.gen_range(buf.len());
                    let del = 1 + rng.gen_range((buf.len() - a).min(64));
                    buf.drain(a..a + del);
                }
            }
            7 => {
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

fn run_struct_jpg(count: usize, seed: u64, bank: &SeedBank) -> ModeStats {
    let mut stats = ModeStats::default();
    let mut rng = XorShift64::new(seed ^ 0xA5A5_1111_2222_3333);
    for i in 0..count {
        let base = &bank.jpg_seeds[rng.gen_range(bank.jpg_seeds.len())];
        let mut_buf = mutate_struct_jpg(base, &mut rng);
        if i % 2000 == 0 && count > 100 {
            eprintln!("[struct-jpg {i}/{count}] len={}", mut_buf.len());
        }
        check_diff_case("struct-jpg", i, seed, &mut_buf, true, &mut stats);
    }
    stats
}

fn run_struct_pjg(count: usize, seed: u64, bank: &SeedBank) -> ModeStats {
    let mut stats = ModeStats::default();
    let mut rng = XorShift64::new(seed ^ 0x5A5A_4444_5555_6666);
    for i in 0..count {
        let base = &bank.pjg_seeds[rng.gen_range(bank.pjg_seeds.len())];
        let mut_buf = mutate_struct_pjg(base, &bank.pjg_seeds, &mut rng);
        if i % 2000 == 0 && count > 100 {
            eprintln!("[struct-pjg {i}/{count}] len={}", mut_buf.len());
        }
        check_diff_case("struct-pjg", i, seed, &mut_buf, true, &mut stats);
    }
    stats
}

fn run_mutate(count: usize, seed: u64, bank: &SeedBank) -> ModeStats {
    let mut stats = ModeStats::default();
    let mut rng = XorShift64::new(seed ^ 0x1234_5678_9ABC_DEF0);
    for i in 0..count {
        let sa = &bank.all_seeds[rng.gen_range(bank.all_seeds.len())];
        let sb = &bank.all_seeds[rng.gen_range(bank.all_seeds.len())];
        let mut_buf = mutate_generic(sa, sb, &mut rng);
        if i % 5000 == 0 && count > 100 {
            eprintln!("[mutate {i}/{count}] len={}", mut_buf.len());
        }
        check_diff_case("mutate", i, seed, &mut_buf, i.is_multiple_of(4), &mut stats);
    }
    stats
}

fn print_stats(name: &str, stats: &ModeStats, elapsed_s: f64) {
    println!(
        "  {name:<12}: cases={:<7} strict_ok={:<6} perm_ok={:<6} dm_checks={:<6} dm_ok={:<5} roundtrips={:<6} slow={} max_rs={:.1}ms max_cpp={:.1}ms ({:.2}s)",
        stats.cases,
        stats.strict_ok,
        stats.perm_ok,
        stats.dm_checks,
        stats.dm_ok,
        stats.roundtrips,
        stats.slow_cases,
        stats.max_rs_ms,
        stats.max_cpp_ms,
        elapsed_s
    );
}

fn main() {
    let cfg = parse_args();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let t_seed = Instant::now();
    let bank = load_seeds(&root);
    println!(
        "diff_fuzz_deep seed=0x{:016x} | jpg_seeds={} pjg_seeds={} total_seeds={} trunc_targets={} ({:.2}s)",
        cfg.seed,
        bank.jpg_seeds.len(),
        bank.pjg_seeds.len(),
        bank.all_seeds.len(),
        bank.trunc_targets.len(),
        t_seed.elapsed().as_secs_f64()
    );

    let t_all = Instant::now();
    let mut total = ModeStats::default();

    let run_trunc = matches!(cfg.mode, Mode::All | Mode::Truncate);
    let run_adv = matches!(cfg.mode, Mode::All | Mode::Adversarial);
    let run_sj = matches!(cfg.mode, Mode::All | Mode::StructJpg);
    let run_sp = matches!(cfg.mode, Mode::All | Mode::StructPjg);
    let run_m = matches!(cfg.mode, Mode::All | Mode::Mutate);

    if run_trunc {
        let t0 = Instant::now();
        let st = run_truncate(cfg.seed, &bank);
        print_stats("truncate", &st, t0.elapsed().as_secs_f64());
        total.merge(&st);
    }
    if run_adv {
        let t0 = Instant::now();
        let st = run_adversarial(cfg.seed, &bank);
        print_stats("adversarial", &st, t0.elapsed().as_secs_f64());
        total.merge(&st);
    }
    if run_sj {
        let t0 = Instant::now();
        let st = run_struct_jpg(cfg.struct_jpg, cfg.seed, &bank);
        print_stats("struct-jpg", &st, t0.elapsed().as_secs_f64());
        total.merge(&st);
    }
    if run_sp {
        let t0 = Instant::now();
        let st = run_struct_pjg(cfg.struct_pjg, cfg.seed, &bank);
        print_stats("struct-pjg", &st, t0.elapsed().as_secs_f64());
        total.merge(&st);
    }
    if run_m {
        let t0 = Instant::now();
        let st = run_mutate(cfg.mutate, cfg.seed, &bank);
        print_stats("mutate", &st, t0.elapsed().as_secs_f64());
        total.merge(&st);
    }

    println!(
        "diff_fuzz_deep PASSED: total_cases={} strict_ok={} perm_ok={} dm_ok={} roundtrips={} max_rs={:.1}ms max_cpp={:.1}ms, 0 mismatches, 0 panics ({:.2}s)",
        total.cases,
        total.strict_ok,
        total.perm_ok,
        total.dm_ok,
        total.roundtrips,
        total.max_rs_ms,
        total.max_cpp_ms,
        t_all.elapsed().as_secs_f64()
    );
}
