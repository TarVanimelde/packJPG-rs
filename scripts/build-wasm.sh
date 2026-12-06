#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${REPO_ROOT}/target/wasm-pkg"
TARGET_WASM="${REPO_ROOT}/target/wasm32-unknown-unknown/wasm-release/packjpg_wasm.wasm"

cd "${REPO_ROOT}"

RUSTFLAGS="-C target-feature=+simd128" \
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

if command -v wasm-opt >/dev/null 2>&1; then
  if wasm-opt -O3 \
    --enable-reference-types \
    --enable-bulk-memory \
    --enable-sign-ext \
    --enable-nontrapping-float-to-int \
    --enable-mutable-globals \
    --enable-multivalue \
    --enable-simd \
    "${RAW_WASM}" -o "${OPT_WASM}" 2>/dev/null; then
    mv "${OPT_WASM}" "${FINAL_WASM}"
    echo "wasm-opt applied successfully: ${FINAL_WASM} ($(wc -c < "${FINAL_WASM}") bytes)"
  else
    rm -f "${OPT_WASM}"
    cp "${RAW_WASM}" "${FINAL_WASM}"
    echo "Notice: installed wasm-opt ($(wasm-opt --version 2>&1 | head -n1)) could not process all wasm-bindgen features; kept un-opted wasm (${FINAL_WASM}, $(wc -c < "${FINAL_WASM}") bytes)."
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

rm -f "${RAW_WASM}"
echo "WASM artifacts ready in ${OUT_DIR}: packjpg.js ($(wc -c < "${OUT_DIR}/packjpg.js") B), packjpg.wasm ($(wc -c < "${FINAL_WASM}") B)"
