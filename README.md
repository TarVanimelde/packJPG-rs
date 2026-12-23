<h1 align="center">packJPG-rs</h1>

<p align="center">
  Pure-Rust port of <a href="https://github.com/TarVanimelde/packJPG"><strong>packJPG</strong></a> (<code>v2.5o</code>) — lossless JPEG recompression that shrinks standard Huffman-coded JPEGs by <strong>~14–26%</strong> into <code>.pjg</code> archives while restoring <strong>100% bit-for-bit identical</strong> <code>.jpg</code> files.
</p>

<p align="center">
  <a href="https://github.com/TarVanimelde/packJPG-rs/actions/workflows/ci.yml"><img src="https://github.com/TarVanimelde/packJPG-rs/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/TarVanimelde/packJPG-rs/releases/latest"><img src="https://img.shields.io/github/v/release/TarVanimelde/packJPG-rs" alt="Latest Release" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/github/license/TarVanimelde/packJPG-rs" alt="License" /></a>
</p>

<p align="center">
  <a href="https://tarvanimelde.github.io/packjpg-wasm-demo/">Live Browser Demo</a> ·
  <a href="https://github.com/TarVanimelde/packJPG-rs/releases/latest">Releases</a> ·
  <a href="https://github.com/TarVanimelde/packJPG">C++ Reference (v2.5o)</a> ·
  <a href="#benchmarks">Benchmarks</a>
</p>

---

## Highlights

- **Bit-identical to C++ `packJPG v2.5o`:** exact `.pjg` and reconstructed `.jpg` byte streams across baseline, extended-sequential, progressive, grayscale, YCbCr, and CMYK inputs.
- **Faster and lighter:** **1.9×–2.5× faster** than C++ `-O3` on default `x86-64` native benchmarks (**1.9×–2.6×** when both use `x86-64-v3`) with **12.3% lower peak RAM** on a 2048×1536 photo.
- **Safe & minimal:** `#![forbid(unsafe_code)]`, **zero runtime crate dependencies** in `packjpg`, and fallible `try_reserve*` allocations (`CodecError::OutOfMemory`) throughout.

## Preview

<p align="center">
  <a href="https://tarvanimelde.github.io/packjpg-wasm-demo/">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/TarVanimelde/packJPG-rs/main/docs/demo-dark.png" />
      <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/TarVanimelde/packJPG-rs/main/docs/demo-light.png" />
      <img src="https://raw.githubusercontent.com/TarVanimelde/packJPG-rs/main/docs/demo-light.png" alt="packJPG WebAssembly browser demo showing lossless JPEG compression savings and bit-exact verification" width="85%" />
    </picture>
  </a>
</p>

> [!TIP]
> Try the [**live browser demo**](https://tarvanimelde.github.io/packjpg-wasm-demo/) — everything runs locally in a Web Worker using `packjpg.wasm` (`+simd128`), and no images are ever uploaded.

---

# Installation & Quick Start

## Prebuilt Downloads

Grab the latest release archives ([checksums](https://github.com/TarVanimelde/packJPG-rs/releases/latest/download/SHA256SUMS.txt)):

| Target | Download | Contents |
| --- | --- | --- |
| Linux (`x86_64`) | [`packjpg-linux-x86_64.tar.gz`](https://github.com/TarVanimelde/packJPG-rs/releases/latest/download/packjpg-linux-x86_64.tar.gz) | `packjpg` CLI binary |
| macOS (`arm64`) | [`packjpg-macos-arm64.tar.gz`](https://github.com/TarVanimelde/packJPG-rs/releases/latest/download/packjpg-macos-arm64.tar.gz) | `packjpg` CLI binary |
| Windows (`x86_64`) | [`packjpg-windows-x86_64.zip`](https://github.com/TarVanimelde/packJPG-rs/releases/latest/download/packjpg-windows-x86_64.zip) | `packjpg.exe` CLI binary |
| WebAssembly (Browser / Node ≥ 18) | [`packjpg-wasm.tar.gz`](https://github.com/TarVanimelde/packJPG-rs/releases/latest/download/packjpg-wasm.tar.gz) | `packjpg.wasm`, `packjpg.js`, `packjpg-sdk.mjs` & types |

## CLI (`packjpg`)

Install with Cargo from git, or build from a local checkout:

```bash
cargo install --git https://github.com/TarVanimelde/packJPG-rs packjpg-cli
# or: cargo build --release -p packjpg-cli  (binary at target/release/packjpg)
```

Common commands:

```bash
packjpg photo.jpg                      # compresses photo.jpg -> photo.pjg
packjpg photo.pjg                      # restores bit-identical photo.jpg
packjpg -ver -o photo.jpg              # verify round-trip before overwriting
packjpg -d -out archive -r -j photos/  # recursive parallel batch, stripping metadata
```

> [!TIP]
> Pass `-ver` (`--verify`) when archiving important photos — it decodes the generated `.pjg` and verifies byte-for-byte identity against the input before atomically committing the output file.

<details>
<summary>All CLI flags</summary>

| Flag | Purpose |
| --- | --- |
| `-h`, `--help` | Show help message |
| `-V`, `--version` | Print version information |
| `-d`, `--discard-meta` | Strip non-essential JPEG metadata (extra savings; image scan stays lossless) |
| `-p`, `--permissive` | Proceed on warnings (`err_tol = 2`) |
| `-ver`, `--verify` | Verify round-trip bit-exactness before committing output |
| `-o`, `--overwrite` | Overwrite existing files (preserves POSIX mode bits; replaces symlinks) |
| `-out`, `--out <dir>` | Write outputs into `<dir>` (also `-out=<dir>`, `--out=<dir>`) |
| `-r`, `--recursive` | Recursively process directories (`.jpg`, `.jpeg`, `.pjg`) |
| `-j`, `-j<N>`, `--jobs <N>` | Parallel worker threads (`0` or bare `-j` = auto, max `64`, default: `1`) |
| `-v0`, `-v1`, `-v2` | Verbosity level (default: `1`) |
| `-q`, `--quiet` | Suppress progress output (same as `-v0`) |
| `-np` | Compatibility no-op |
| `--` | Treat remaining arguments as paths |

</details>

## Rust Library (`packjpg`)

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

// Auto-detect JPG <-> PJG from the 2-byte header magic:
let auto_out = convert(&pjg, &CodecOptions::default())?;
assert_eq!(auto_out, jpg_bytes);
```

Also exported: `convert_verified`, `convert_with_details` (`ConvertDetails`), `CustomSettings`, `CodecError`, `StageId`, and `VERSION`. Low-level codec modules (`aricoder`, `bitops`, `context`, `jpeg_codec`, `pjg_codec`, `tables`) are gated behind the opt-in `internal` Cargo feature.

## WebAssembly (Browser & Node.js ≥ 18)

Extract [`packjpg-wasm.tar.gz`](https://github.com/TarVanimelde/packJPG-rs/releases/latest/download/packjpg-wasm.tar.gz) (or build `target/wasm-pkg/` via `scripts/build-wasm.sh`):

```js
import initPackJPG from './packjpg-sdk.mjs';

const pjg = await initPackJPG();
const packed = pjg.compress(jpegUint8Array, { discardMeta: false, errTol: 1 });
const restored = pjg.decompress(packed); // byte-for-byte identical to jpegUint8Array
```

> [!NOTE]
> **Behavior & Limits**
> - **Strict by default:** warnings (e.g., non-1 padbits) fail unless `-p` / `ErrorTolerance::Permissive` (`errTol: 2`) is set.
> - **`-d` / `discard_meta`:** strips non-essential metadata (EXIF/XMP/ICC/comments) for smaller archives; the compressed image scan stays lossless, though restored bytes won't match the original file's metadata.
> - **CLI safety defaults:** unlike C++ `packJPG`, `packjpg-cli` refuses to overwrite existing files without `-o`/`--overwrite`, skips stdin/stdout streaming, uses atomic sibling temp-file renames, and enforces a `640 MiB` input cap.
> - **Format scope (`v2.5o`):** 8-bit Huffman JPEGs (baseline, extended-sequential, progressive). 12-bit, arithmetic-coded (`SOF9–15`), and `0xFF` header fill-byte JPEGs are rejected, matching C++ `packJPG v2.5o`.

---

# Benchmarks

## Native: Rust `--release` vs. C++ `-O3` (`bench_native`)

Measured on the 4-image corpus generated by `benches/gen_corpus.py` (`packJPG-rs` `7709fec`, `lto = "fat"`, `rustc 1.100.0` vs. C++ `packJPG` `v2.5o` / `cccf1a4`, same Intel Xeon host and process, SHA-256 parity asserted on every case):

**Default `x86-64` vs. C++ `-O3`:**

| Case | Size (JPG → PJG) | Savings | Rust C | C++ C | Compress Speedup | Rust D | C++ D | Decompress Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `thumb_64x64_base` | 1.25 → 1.07 KiB | **−14.1%** | 0.60 ms | 1.22 ms | **2.0×** | 0.59 ms | 1.14 ms | **1.9×** |
| `web_1024x768_base` | 205.2 → 152.1 KiB | **−25.9%** | 50.79 ms | 122.37 ms | **2.4×** | 51.09 ms | 127.23 ms | **2.5×** |
| `prog_1280x960_420` | 297.8 → 236.0 KiB | **−20.8%** | 88.42 ms | 204.37 ms | **2.3×** | 102.01 ms | 234.70 ms | **2.3×** |
| `photo_2048x1536_444` | 2.04 → 1.60 MiB | **−21.5%** | 560.95 ms | 1,336.98 ms | **2.4×** | 559.77 ms | 1,391.27 ms | **2.5×** |

**`x86-64-v3` (both Rust `RUSTFLAGS="-C target-cpu=x86-64-v3"` and C++ `CXXFLAGS="-O3 -march=x86-64-v3"`):**

| Case | Rust C | C++ C | Compress Speedup | Rust D | C++ D | Decompress Speedup |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `thumb_64x64_base` | 0.57 ms | 1.17 ms | **2.1×** | 0.57 ms | 1.07 ms | **1.9×** |
| `web_1024x768_base` | 46.88 ms | 118.46 ms | **2.5×** | 47.29 ms | 123.46 ms | **2.6×** |
| `prog_1280x960_420` | 84.49 ms | 198.58 ms | **2.4×** | 90.35 ms | 226.65 ms | **2.5×** |
| `photo_2048x1536_444` | 514.44 ms | 1,269.73 ms | **2.5×** | 524.81 ms | 1,329.64 ms | **2.5×** |

**Separate-process peak RSS (`--single-rss`, `VmHWM`):**

| Case | Default `x86-64` (Rust vs. C++) | Diff | `x86-64-v3` (Rust vs. C++) | Diff |
| --- | ---: | ---: | ---: | ---: |
| `web_1024x768_base.jpg` | 5.45 MiB (`5,584 KiB`) vs. 5.97 MiB (`6,116 KiB`) | **−8.7%** | 5.57 MiB (`5,704 KiB`) vs. 5.83 MiB (`5,972 KiB`) | **−4.5%** |
| `prog_1280x960_420.jpg` | 7.13 MiB (`7,304 KiB`) vs. 7.91 MiB (`8,100 KiB`) | **−9.8%** | 7.14 MiB (`7,316 KiB`) vs. 7.98 MiB (`8,176 KiB`) | **−10.5%** |
| `photo_2048x1536_444.jpg` | 30.22 MiB (`30,944 KiB`) vs. 34.45 MiB (`35,272 KiB`) | **−12.3%** | 30.41 MiB (`31,136 KiB`) vs. 34.33 MiB (`35,152 KiB`) | **−11.4%** |

- *Note on methodology:* `Speedup = C++ time / Rust time` (higher is better). Against default C++ `-O3`, Rust `x86-64-v3` measured **2.0×–2.6×** compress (`web` 45.95 ms, `prog` 82.44 ms, `photo` 515.67 ms) and **1.9×–2.7×** decompress (`web` 47.91 ms, `prog` 92.49 ms, `photo` 520.45 ms). Pass `RUSTFLAGS="-C target-cpu=x86-64-v3"` when building locally for modern x86-64 CPUs.

## WebAssembly Artifacts & Runtime

`packjpg.wasm` sizes are freshly measured on `7709fec` (`rustc 1.100.0`, `wasm-bindgen 0.2.130`, `wasm-opt version 134 -Os`, `-inline-threshold=75 -unroll-threshold=40`); Emscripten figures below are kept from the earlier `v2.5n` baseline snapshot (Emscripten is not installed in CI):

| Implementation | `packjpg.wasm` (raw / gz / br) | `packjpg.js` (raw / gz / br) | Total Brotli |
| --- | --- | --- | ---: |
| Rust `wasm-bindgen` (`+simd128`, `wasm-opt -Os`, `7709fec`) | 195,318 / 82,736 / 68,059 B | 8,017 / 2,015 / 1,800 B | **69,859 B** |
| Emscripten C++ (`-O3 -flto`, `v2.5n` baseline) | 183,442 / 56,391 / 45,059 B | 8,959 / 3,238 / 2,924 B | 47,983 B |

| Case *(`v2.5n` Emscripten snapshot)* | Rust C | Em C | Compress Speedup | Rust D | Em D | Decompress Speedup | Rust Peak Heap | Em Peak Heap |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `thumb_64x64_base` | 1.00 ms | 2.26 ms | **2.3×** | 1.01 ms | 2.19 ms | **2.2×** | 1.19 MiB | 16.00 MiB |
| `web_1024x768_base` | 63.41 ms | 139.57 ms | **2.2×** | 66.62 ms | 145.37 ms | **2.2×** | 4.50 MiB | 16.00 MiB |
| `prog_1280x960_420` | 125.38 ms | 231.58 ms | **1.8×** | 130.78 ms | 256.13 ms | **2.0×** | 6.13 MiB | 16.00 MiB |
| `photo_2048x1536_444` | 684.65 ms | 1,553.63 ms | **2.3×** | 725.06 ms | 1,603.23 ms | **2.2×** | 32.31 MiB | 40.00 MiB |
| `synthetic_4096x2560` | 41.29 ms | 65.19 ms | **1.6×** | 52.68 ms | 104.73 ms | **2.0×** | 27.25 MiB | 27.75 MiB |

## Parity & Verification

Verified against C++ `packJPG v2.5o` with **0 mismatches** and **0 panics**:

- **Golden fixtures:** `10/10` upstream `golden_corpus.json` cases (including `discard_meta` SHA-256) + `12/12` `golden_extended.json` axes match byte-for-byte.
- **Diversified corpus (`scripts/gen_equiv_corpus.py`):** `363/363` images (`254` valid, `5` permissive-only, `104` negative) match on accept/reject, `.pjg` bytes, bidirectional `discard_meta`, permissive (`err_tol=2`), and 4-way cross-decode (`rust(rust_pjg) == cpp(rust_pjg) == rust(cpp_pjg) == cpp(cpp_pjg) == jpg`).
- **Custom settings grid:** `100/100` `(nois_trs, segm_cnt)` combinations across grayscale, YCbCr 4:2:0, CMYK, and progressive JPEGs match byte-for-byte.
- **Differential fuzzing (`diff_fuzz_smoke` & `diff_fuzz_deep`):** CI-scale suite (`2,000` release / `1,000` debug `diff_fuzz_smoke`, plus `13,447` release and `749` debug `diff_fuzz_deep` cases) passed with **0 mismatches and 0 panics** (with the earlier `v0.1.0` run also passing `115,447` release cases), and the `truncate case=981` EOF edge case is locked down by regression tests.
- **WASM parity:** `packjpg-wasm-demo` `test.mjs` (`6/6`) and Node.js SDK smoke round-trip pass on the `195,318` B bundle (earlier `v0.1.0` `197,550` B bundle also passed `equiv_corpus` `363/363` and `102/102` vs. the `v2.5n` Emscripten baseline via `verify_wasm_equiv.mjs`).

---

# Development

## Workspace Layout

- `crates/packjpg` — zero-dependency `#![forbid(unsafe_code)]` core library.
- `crates/packjpg-cli` — `#![forbid(unsafe_code)]` CLI binary (depends only on `packjpg`).
- `crates/packjpg-wasm` — `wasm-bindgen` bindings (`+simd128`) and npm template (`npm/`).
- `crates/packjpg-cpp-oracle` — opt-in C++ reference oracle (`PACKJPG_CPP_DIR=/path/to/packJPG`) for differential tests, fuzzers, and `bench_native`.
- `fuzz/` — `cargo-fuzz` targets (`roundtrip`, plus `diff_cpp` under `--features cpp-oracle`).
- `scripts/` — `gen_equiv_corpus.py` and `build-wasm.sh`.
- `benches/` — `gen_corpus.py`, `verify_wasm_equiv.mjs`, and `bench_wasm.mjs`.

## Running Tests & Benchmarks

Pure-Rust suite (no C++ checkout required):

```bash
cargo test --workspace --exclude packjpg-cpp-oracle
cargo test -p packjpg --features internal --tests --release   # includes codec_regressions & malformed_regressions
cargo clippy --workspace --exclude packjpg-cpp-oracle --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace --exclude packjpg-cpp-oracle
```

C++ differential parity, deep fuzzing, and native benchmarks (requires a local checkout of [`TarVanimelde/packJPG`](https://github.com/TarVanimelde/packJPG)):

```bash
python3 scripts/gen_equiv_corpus.py
PACKJPG_CPP_DIR=/path/to/packJPG cargo test -p packjpg-cpp-oracle --release
PACKJPG_CPP_DIR=/path/to/packJPG cargo run -p packjpg-cpp-oracle --release --example diff_fuzz_deep -- --mode all

python3 benches/gen_corpus.py
PACKJPG_CPP_DIR=/path/to/packJPG cargo run -p packjpg-cpp-oracle --release --example bench_native
```

## Rebuilding the WebAssembly Package

Prerequisites: `rustup target add wasm32-unknown-unknown`, `wasm-bindgen-cli` (`0.2.130`), and Binaryen `wasm-opt` (`version_134.a`).

```bash
bash scripts/build-wasm.sh
npm pack ./target/wasm-pkg --dry-run
```

Outputs `target/wasm-pkg/` (`packjpg.js`, `packjpg.d.ts`, `packjpg.wasm`, `packjpg-sdk.mjs`, `packjpg-sdk.d.ts`, `package.json`, `README.md`, `LICENSE`, `COPYING`), consumed by [tarvanimelde.github.io/packjpg-wasm-demo](https://tarvanimelde.github.io/packjpg-wasm-demo/). Pushing a `v*` tag triggers [`.github/workflows/release.yml`](./.github/workflows/release.yml) to build and publish all CLI archives, `packjpg-wasm.tar.gz`, and `SHA256SUMS.txt`.

## Contributing

Bug reports and pull requests are welcome on [GitHub Issues](https://github.com/TarVanimelde/packJPG-rs/issues). Changes affecting codec behavior must preserve byte-identical parity with C++ `packJPG v2.5o`, keep `#![forbid(unsafe_code)]` with zero runtime dependencies in `packjpg`, and keep `packjpg.wasm <= 200,000` bytes.

## License

`LGPL-3.0-or-later` — `packJPG` compression algorithm by Matthias Stirner / HTW Aalen University. See [`LICENSE`](./LICENSE) (LGPL-3.0) and [`COPYING`](./COPYING) (GPL-3.0).
