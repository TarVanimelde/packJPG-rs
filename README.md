# packJPG-rs

Pure-Rust port of [**packJPG**](https://github.com/TarVanimelde/packJPG) (v2.5n) — lossless JPEG recompression that achieves ~15–20% smaller archives than standard Huffman-coded JPEGs while preserving 100% bit-for-bit identity on round-trip decompression.

`crates/packjpg` uses `#![forbid(unsafe_code)]`, has zero runtime crate dependencies, uses fallible `try_reserve*` memory allocations (`CodecError::OutOfMemory`) across image/bitstream buffers, and produces bit-identical `.pjg` and reconstructed `.jpg` byte streams matching C++ `packJPG` v2.5n.

---

## Workspace Layout

- `crates/packjpg` — Pure-Rust `#![forbid(unsafe_code)]`, zero-dependency core library (`compress`, `decompress`, `convert`, `convert_with_details`, `probe_format`).
- `crates/packjpg-wasm` — `wasm-bindgen` bindings (`+simd128`) exporting `version`, `probe_format`, `convert`, `compress`, and `decompress`.
- `crates/packjpg-cpp-oracle` — Opt-in C++ reference oracle crate (active only when `PACKJPG_CPP_DIR=/path/to/packJPG` is set) for differential verification, mutation fuzz smoke testing, and side-by-side native benchmarks.
- `fuzz/` — Standalone `cargo-fuzz` (`libfuzzer-sys`) targets (`roundtrip` porting all 5 upstream fuzz oracles, plus `diff_cpp` under `--features cpp-oracle`).
- `scripts/` — Corpus generation (`gen_equiv_corpus.py`) and WASM build (`build-wasm.sh`).
- `benches/` — Benchmark corpus generator (`gen_corpus.py`), WASM differential equivalency check (`verify_wasm_equiv.mjs`), and WASM size/speed/peak-memory suite (`bench_wasm.mjs`).

---

## Rust API Quickstart

```rust
use packjpg::{compress, convert, decompress, probe_format, CodecOptions, ErrorTolerance, Format};

let jpg_bytes: &[u8] = /* ... */;
assert_eq!(probe_format(jpg_bytes), Format::Jpg);

let opts = CodecOptions {
    discard_meta: false,
    error_tolerance: ErrorTolerance::Strict,
    custom_settings: None,
};

let pjg = compress(jpg_bytes, &opts)?;
let restored = decompress(&pjg, &opts)?;
assert_eq!(restored, jpg_bytes);

// Or auto-detect JPG <-> PJG from header magic:
let auto_out = convert(&pjg, &CodecOptions::default())?;
assert_eq!(auto_out, jpg_bytes);
```

---

## Testing & Verification

### Standalone Pure-Rust Suite (no C++ required)

```bash
cargo test --workspace --exclude packjpg-cpp-oracle
cargo test --workspace --exclude packjpg-cpp-oracle --release
cargo clippy --workspace --exclude packjpg-cpp-oracle --all-targets -- -D warnings
```

Includes:
- Unit suites covering `math`, `bitops`, and `aricoder` (31-bit range coder, `ModelS`, `ModelB`, implicit EOF zero-tail cap).
- `golden_corpus`: All 10 fixtures from upstream `golden_corpus.json` (exact PJG SHA-256 parity, byte-identical JPEG round-trip, `discard_meta` SHA-256 & trailing byte preservation).
- `golden_extended`: 12 additional SHA-256 parity axes generated against C++ v2.5n (CMYK 4:2:0, 2-comp asymmetric, SOF1 16-bit DQT `Pq=1`, non-interleaved SOF0, `padbit=0`, progressive `DRI` `RST0..RST7` wrap, `DRI=0` scan reset + mid-file DHT redefinition, `crst=255` trailing RSTs, `4x1` / `1x4` subsampling, odd `15x17` dims, and >64 KiB multi-chunk APP2 ICC + APP14 + Exif).
- `malformed_regressions`: All 29 Stage `[5/8]` negative/padbit regressions + empty/short/unknown inputs.
- `codec_regressions`: `test_library_api`, VGA (>4,096 blocks) + bidirectional `discard_meta`, multi-threaded concurrency, high-ratio solid 3072×3072, 320 KB trailer compression, progressive sparse/AC-refine checks, and trailing RST boundary tests.

### C++ Reference Equivalency, Diversified Corpus & Differential Fuzzing

Set `PACKJPG_CPP_DIR` to a local checkout of [`TarVanimelde/packJPG`](https://github.com/TarVanimelde/packJPG):

```bash
# 1. Generate 363-image diversified equivalency corpus (254 valid, 5 permissive-only, 104 negative)
python3 scripts/gen_equiv_corpus.py

# 2. Run C++ <-> Rust differential suite (Strict, Permissive, Discard-Meta, 4-way cross-decode, custom settings grid)
PACKJPG_CPP_DIR=/path/to/packJPG cargo test -p packjpg-cpp-oracle --release

# 3. Run deterministic differential mutation fuzz smoke (debug + release)
PACKJPG_CPP_DIR=/path/to/packJPG cargo run -p packjpg-cpp-oracle --example diff_fuzz_smoke -- 5000
PACKJPG_CPP_DIR=/path/to/packJPG cargo run -p packjpg-cpp-oracle --example diff_fuzz_smoke --release -- 5500
```

---

## WebAssembly (`wasm-bindgen`) & Browser Demo

Prerequisites: `rustup target add wasm32-unknown-unknown`, `wasm-bindgen-cli` (`0.2.130`), and optional `wasm-opt`.

```bash
bash scripts/build-wasm.sh
```

Produces `target/wasm-pkg/packjpg.js` and `target/wasm-pkg/packjpg.wasm` (`+simd128`), consumed by the standalone browser demo (`packjpg-wasm-demo`) via `packjpg-sdk.mjs`.

```bash
# Differential WASM equivalency & benchmarks (Rust wasm-bindgen vs Emscripten baseline)
python3 benches/gen_corpus.py
node benches/verify_wasm_equiv.mjs
node benches/bench_wasm.mjs
```

---

## Equivalency & Benchmarks

### Differential Verification Summary (100% Parity vs. C++ v2.5n)

- **Golden fixtures:** 10/10 upstream `golden_corpus.json` cases + `discard_meta` SHA-256 + 12/12 `golden_extended.json` axes match C++ v2.5n byte-for-byte.
- **Diversified corpus (`scripts/gen_equiv_corpus.py`):** 363/363 images (`254` valid, `5` permissive-only, `104` negative) achieve 100% accept/reject agreement, byte-identical `.pjg` output, bidirectional `discard_meta` parity, permissive (`err_tol=2`) parity, and 4-way cross-decode parity (`rust(rust_pjg) == cpp(rust_pjg) == rust(cpp_pjg) == cpp(cpp_pjg) == jpg`).
- **Custom settings grid:** 100/100 `(nois_trs, segm_cnt)` combinations across grayscale, YCbCr 4:2:0, CMYK, and progressive JPEGs match C++ v2.5n byte-for-byte.
- **Deterministic differential fuzzing (`diff_fuzz_smoke`):** 5,000 debug mutations (`overflow-checks` + `debug_assert!` enabled) and 5,500 release mutations passed with **0 mismatches** and **0 panics**.
- **WebAssembly differential parity (`verify_wasm_equiv.mjs`):** 102/102 corpus, synthetic (`4096×2560`), permissive, and negative inputs match the Emscripten C++ `.wasm` baseline byte-for-byte.

### Native Benchmarks (Rust `--release` vs. C++ `-O3` via `bench_native`)

| Case | Input (B) | PJG (B) | Rust Compress | C++ Compress | Ratio | Rust Decompress | C++ Decompress |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `thumb_64x64_base` | 1,276 | 1,096 | 1.08 ms | 1.13 ms | 0.96× | 1.06 ms | 1.05 ms |
| `web_1024x768_base` | 210,165 | 155,711 | 123.99 ms | 124.63 ms | 0.99× | 125.84 ms | 126.48 ms |
| `prog_1280x960_420` | 304,993 | 241,664 | 218.92 ms | 194.97 ms | 1.12× | 235.06 ms | 220.00 ms |
| `photo_2048x1536_444` | 2,143,101 | 1,681,269 | 1,351.65 ms | 1,267.74 ms | 1.07× | 1,388.57 ms | 1,355.89 ms |

Isolated single-case peak RSS (`--single-rss` on `photo_2048x1536_444.jpg`): **Rust 31,704 KiB (30.96 MiB)** vs. **C++ 35,120 KiB (34.30 MiB)**.

### WebAssembly Artifacts & Runtime Benchmarks (Rust `wasm-bindgen` vs. Emscripten)

| Implementation | `packjpg.wasm` (raw / gz / br) | `packjpg.js` (raw / gz / br) | Total Brotli |
| --- | --- | --- | ---: |
| Rust `wasm-bindgen` (`+simd128`) | 303,970 / 97,989 / 68,435 B | 8,017 / 2,015 / 1,800 B | 70,235 B |
| Emscripten C++ (`-O3 -flto`) | 183,442 / 56,391 / 45,059 B | 8,959 / 3,238 / 2,924 B | 47,983 B |

| Case | Rust C (ms) | Em C (ms) | Rust D (ms) | Em D (ms) | Rust Peak Heap | Em Peak Heap |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `thumb_64x64_base` | 1.82 | 1.89 | 1.53 | 1.85 | 1.19 MiB | 16.00 MiB |
| `web_1024x768_base` | 149.75 | 151.67 | 154.27 | 154.94 | 4.50 MiB | 16.00 MiB |
| `prog_1280x960_420` | 241.68 | 237.23 | 273.45 | 260.55 | 6.00 MiB | 16.00 MiB |
| `photo_2048x1536_444` | 1,561.06 | 1,554.60 | 1,609.83 | 1,620.23 | 32.44 MiB | 40.00 MiB |
| `synthetic_4096x2560` | 124.53 | 65.38 | 168.12 | 107.03 | 27.81 MiB | 27.75 MiB |

---

## License

`LGPL-3.0-or-later` — `packJPG` compression algorithm by Matthias Stirner / HTW Aalen University. See [`LICENSE`](./LICENSE) (LGPL-3.0) and [`COPYING`](./COPYING) (GPL-3.0).
