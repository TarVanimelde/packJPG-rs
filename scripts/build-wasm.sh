#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${REPO_ROOT}/target/wasm-pkg"
TARGET_WASM="${REPO_ROOT}/target/wasm32-unknown-unknown/wasm-release/packjpg_wasm.wasm"

cd "${REPO_ROOT}"

# Tune LLVM inline/unroll thresholds so wasm32 keeps opt-level=3 hot-loop speed while staying under 200 KB.
RUSTFLAGS="-C target-feature=+simd128 -C llvm-args=-inline-threshold=75 -C llvm-args=-unroll-threshold=40" \
  cargo build -p packjpg-wasm --target wasm32-unknown-unknown --profile wasm-release

rm -rf "${OUT_DIR}"
mkdir -p "${OUT_DIR}"

wasm-bindgen \
  --target web \
  --out-name packjpg \
  --out-dir "${OUT_DIR}" \
  "${TARGET_WASM}"

RAW_WASM="${OUT_DIR}/packjpg_bg.wasm"
FINAL_WASM="${OUT_DIR}/packjpg.wasm"
OPT_WASM="${OUT_DIR}/packjpg.opt.wasm"

WASM_OPT_BIN="${WASM_OPT:-}"
if [[ -z "${WASM_OPT_BIN}" ]]; then
  if [[ -x "${HOME}/.local/bin/wasm-opt" ]]; then
    WASM_OPT_BIN="${HOME}/.local/bin/wasm-opt"
  else
    WASM_OPT_BIN="$(command -v wasm-opt || true)"
  fi
fi
WASM_OPT_FLAGS="${WASM_OPT_FLAGS:--Os}"

if [[ -n "${WASM_OPT_BIN}" ]]; then
  WASM_OPT_VER_RAW="$("${WASM_OPT_BIN}" --version 2>&1 | head -n1 || true)"
  WASM_OPT_VER_NUM="$(printf '%s' "${WASM_OPT_VER_RAW}" | sed -n 's/.*version \([0-9][0-9]*\).*/\1/p')"
  if "${WASM_OPT_BIN}" ${WASM_OPT_FLAGS} \
    --strip-debug \
    --strip-producers \
    --enable-reference-types \
    --enable-bulk-memory \
    --enable-bulk-memory-opt \
    --enable-sign-ext \
    --enable-nontrapping-float-to-int \
    --enable-mutable-globals \
    --enable-multivalue \
    --enable-simd \
    --enable-call-indirect-overlong \
    "${RAW_WASM}" -o "${OPT_WASM}"; then
    mv "${OPT_WASM}" "${FINAL_WASM}"
    echo "wasm-opt (${WASM_OPT_VER_RAW}, ${WASM_OPT_FLAGS}) applied successfully: ${FINAL_WASM} ($(wc -c < "${FINAL_WASM}") bytes)"
  elif [[ -n "${WASM_OPT_VER_NUM}" && "${WASM_OPT_VER_NUM}" -ge 120 ]]; then
    rm -f "${OPT_WASM}"
    echo "Error: ${WASM_OPT_BIN} (${WASM_OPT_VER_RAW}) failed to optimize ${RAW_WASM}" >&2
    exit 1
  else
    rm -f "${OPT_WASM}"
    cp "${RAW_WASM}" "${FINAL_WASM}"
    echo "Notice: installed wasm-opt (${WASM_OPT_VER_RAW}) could not process all wasm-bindgen features; kept un-opted wasm (${FINAL_WASM}, $(wc -c < "${FINAL_WASM}") bytes)."
  fi
else
  cp "${RAW_WASM}" "${FINAL_WASM}"
  echo "Notice: wasm-opt not found; kept un-opted wasm (${FINAL_WASM}, $(wc -c < "${FINAL_WASM}") bytes)."
fi

python3 - "${OUT_DIR}/packjpg.js" <<'PY'
import sys
from pathlib import Path

js_path = Path(sys.argv[1])
text = js_path.read_text(encoding="utf-8")
updated = text.replace("packjpg_bg.wasm", "packjpg.wasm")
js_path.write_text(updated, encoding="utf-8")
PY

cp \
  "${REPO_ROOT}/crates/packjpg-wasm/npm/package.json" \
  "${REPO_ROOT}/crates/packjpg-wasm/npm/packjpg-sdk.mjs" \
  "${REPO_ROOT}/crates/packjpg-wasm/npm/packjpg-sdk.d.ts" \
  "${REPO_ROOT}/crates/packjpg-wasm/npm/README.md" \
  "${REPO_ROOT}/LICENSE" \
  "${REPO_ROOT}/COPYING" \
  "${OUT_DIR}/"

rm -f "${RAW_WASM}" "${OUT_DIR}/packjpg_bg.wasm.d.ts"
echo "WASM artifacts ready in ${OUT_DIR}: packjpg.js ($(wc -c < "${OUT_DIR}/packjpg.js") B), packjpg.wasm ($(wc -c < "${FINAL_WASM}") B)"
