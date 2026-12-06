#!/usr/bin/env python3
"""Generate packJPG upstream benchmark.py's exact 4 representative JPEGs into target/bench_corpus."""

from __future__ import annotations

import math
from pathlib import Path
from PIL import Image

REPO_ROOT = Path(__file__).resolve().parent.parent
OUT_DIR = REPO_ROOT / "target" / "bench_corpus"


def build_synthetic_rgb(width: int, height: int) -> bytes:
    buf = bytearray(width * height * 3)
    sin_x1 = [int(60.0 * math.sin(x * 0.031)) for x in range(width)]
    cos_x2 = [int(35.0 * math.cos(x * 0.113)) for x in range(width)]
    sin_y1 = [int(60.0 * math.cos(y * 0.027)) for y in range(height)]
    sin_y2 = [int(35.0 * math.sin(y * 0.097)) for y in range(height)]

    idx = 0
    for y in range(height):
        sy1 = sin_y1[y]
        sy2 = sin_y2[y]
        band = 28 if ((y // 24) & 1) else -28
        row_seed = (y * 2654435761) & 0xFFFFFFFF
        for x in range(width):
            h = ((x * 2246822519) ^ row_seed) & 0xFFFFFFFF
            h = ((h ^ (h >> 15)) * 3266489917) & 0xFFFFFFFF
            grain = ((h >> 24) & 0x1F) - 16
            edge = band if ((x // 32) & 1) else -band

            r = 128 + sin_x1[x] + sy1 + (edge >> 1) + grain
            g = 124 + cos_x2[x] + sy2 - (edge >> 2) + (grain >> 1)
            b = 132 - (sin_x1[x] >> 1) + cos_x2[x] + sy1 // 2 - grain

            buf[idx] = 0 if r < 0 else (255 if r > 255 else r)
            buf[idx + 1] = 0 if g < 0 else (255 if g > 255 else g)
            buf[idx + 2] = 0 if b < 0 else (255 if b > 255 else b)
            idx += 3
    return bytes(buf)


def main() -> None:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    specs = [
        ("thumb_64x64_base", 64, 64, {"quality": 88, "subsampling": 2, "progressive": False, "optimize": True}),
        ("web_1024x768_base", 1024, 768, {"quality": 90, "subsampling": 2, "progressive": False, "optimize": True}),
        ("prog_1280x960_420", 1280, 960, {"quality": 90, "subsampling": 2, "progressive": True, "optimize": True}),
        ("photo_2048x1536_444", 2048, 1536, {"quality": 93, "subsampling": 0, "progressive": False, "optimize": True}),
    ]
    for name, w, h, kwargs in specs:
        out = OUT_DIR / f"{name}.jpg"
        rgb = build_synthetic_rgb(w, h)
        img = Image.frombytes("RGB", (w, h), rgb)
        img.save(out, format="JPEG", **kwargs)
        print(f"{out.name}: {out.stat().st_size} bytes")


if __name__ == "__main__":
    main()
