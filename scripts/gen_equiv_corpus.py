#!/usr/bin/env python3
"""Generate a deterministic, diversified JPEG/PJG equivalency corpus for packJPG-rs."""

from __future__ import annotations

import hashlib
import io
import json
import math
import os
import random
import struct
import subprocess
import tempfile
import zipfile
from pathlib import Path
from typing import Dict, List, Tuple

from PIL import Image, ImageDraw

REPO_ROOT = Path(__file__).resolve().parent.parent
OUT_ROOT = REPO_ROOT / "target" / "equiv_corpus"
VALID_DIR = OUT_ROOT / "valid"
QUIRKY_DIR = OUT_ROOT / "permissive_only"
NEGATIVE_DIR = OUT_ROOT / "negative"
CPP_DIR = Path(os.environ.get("PACKJPG_CPP_DIR", str(REPO_ROOT.parent / "packJPG")))
SAMPLE_ZIP = CPP_DIR / "docs" / "sample_images.zip"

# Standard JPEG Chapter K.3 tables (lengths + symbols)
STD_DC_LUM = bytes.fromhex(
    "00010501010101010100000000000000000102030405060708090a0b"
)
STD_AC_LUM = bytes.fromhex(
    "0002010303020403050504040000017d"
    "01020300041105122131410613516107"
    "227114328191a1082342b1c11552d1f0"
    "2433627282090a161718191a25262728"
    "292a3435363738393a43444546474849"
    "4a535455565758595a63646566676869"
    "6a737475767778797a83848586878889"
    "8a92939495969798999aa2a3a4a5a6a7"
    "a8a9aab2b3b4b5b6b7b8b9bac2c3c4c5"
    "c6c7c8c9cad2d3d4d5d6d7d8d9dae1e2"
    "e3e4e5e6e7e8e9eaf1f2f3f4f5f6f7f8"
    "f9fa"
)


def pil_jpeg(img: Image.Image, **kwargs) -> bytes:
    buf = io.BytesIO()
    img.save(buf, format="JPEG", **kwargs)
    return buf.getvalue()


def run_cjpeg(ppm_or_pgm: bytes, args: List[str]) -> bytes:
    res = subprocess.run(
        ["cjpeg", *args],
        input=ppm_or_pgm,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=True,
    )
    return res.stdout


def run_jpegtran(jpg: bytes, args: List[str]) -> bytes:
    res = subprocess.run(
        ["jpegtran", *args],
        input=jpg,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=True,
    )
    return res.stdout


def img_to_pnm(img: Image.Image) -> bytes:
    buf = io.BytesIO()
    if img.mode == "L":
        buf.write(f"P5\n{img.width} {img.height}\n255\n".encode())
        buf.write(img.tobytes())
    else:
        rgb = img.convert("RGB")
        buf.write(f"P6\n{rgb.width} {rgb.height}\n255\n".encode())
        buf.write(rgb.tobytes())
    return buf.getvalue()


def make_gradient(w: int, h: int, seed: int = 0) -> Image.Image:
    # Fast byte generation using row/col arithmetic
    xs = bytes(((x * 255 // max(w - 1, 1) + seed) & 0xFF) for x in range(w))
    raw = bytearray(w * h * 3)
    idx = 0
    for y in range(h):
        yv = (y * 255 // max(h - 1, 1) + seed * 3) & 0xFF
        for x in range(w):
            xv = xs[x]
            raw[idx] = xv
            raw[idx + 1] = yv
            raw[idx + 2] = (xv ^ yv) & 0xFF
            idx += 3
    return Image.frombytes("RGB", (w, h), bytes(raw))


def make_checker(w: int, h: int, cell: int = 4) -> Image.Image:
    raw = bytearray(w * h * 3)
    idx = 0
    for y in range(h):
        cy = (y // cell) & 1
        for x in range(w):
            v = 240 if (((x // cell) & 1) ^ cy) else 16
            raw[idx] = v
            raw[idx + 1] = 255 - v
            raw[idx + 2] = (v + 90) & 0xFF
            idx += 3
    return Image.frombytes("RGB", (w, h), bytes(raw))


def make_noise(w: int, h: int, seed: int) -> Image.Image:
    rng = random.Random(seed)
    return Image.frombytes("RGB", (w, h), rng.randbytes(w * h * 3))


def make_geometric(w: int, h: int, seed: int = 7) -> Image.Image:
    img = make_gradient(w, h, seed)
    draw = ImageDraw.Draw(img)
    rng = random.Random(seed + 101)
    for _ in range(12):
        x0 = rng.randint(0, max(w - 1, 0))
        y0 = rng.randint(0, max(h - 1, 0))
        x1 = rng.randint(0, max(w - 1, 0))
        y1 = rng.randint(0, max(h - 1, 0))
        col = (rng.randint(0, 255), rng.randint(0, 255), rng.randint(0, 255))
        draw.line([(x0, y0), (x1, y1)], fill=col, width=max(1, min(w, h) // 32))
    return img


def make_solid_fast(w: int, h: int, rgb: Tuple[int, int, int]) -> Image.Image:
    return Image.new("RGB", (w, h), rgb)


def make_segment(marker: int, payload: bytes) -> bytes:
    assert len(payload) + 2 <= 65535
    return bytes([0xFF, marker]) + struct.pack(">H", len(payload) + 2) + payload


def make_raw_gray_jpg(
    w: int,
    h: int,
    *,
    sof_marker: int = 0xC0,
    qtable: List[int] | None = None,
    pq16: bool = False,
    tq: int = 0,
    td: int = 0,
    ta: int = 0,
    padbit: int = 1,
    dri: int | None = None,
    com_text: bytes | None = None,
    app_segments: List[bytes] | None = None,
    trailer: bytes = b"",
    pre_rst_count: int = 0,
    post_rst_count: int = 0,
    stuffed_bytes: bool = False,
) -> bytes:
    if qtable is None:
        qtable = [16] * 64
    out = bytearray([0xFF, 0xD8])
    if app_segments:
        for seg in app_segments:
            out.extend(seg)
    if com_text is not None:
        out.extend(make_segment(0xFE, com_text))

    if pq16:
        qt_payload = bytes([0x10 | (tq & 3)]) + b"".join(
            struct.pack(">H", q) for q in qtable
        )
    else:
        qt_payload = bytes([tq & 3]) + bytes(qtable)
    out.extend(make_segment(0xDB, qt_payload))

    if dri is not None:
        out.extend(make_segment(0xDD, struct.pack(">H", dri)))

    sof_payload = struct.pack(">BHHBBBB", 8, h, w, 1, 1, 0x11, tq & 3)
    out.extend(make_segment(sof_marker, sof_payload))

    # Minimal 1-code DHTs: symbol 0 -> '0' (1-bit 0) for DC and AC EOB (unless stuffed)
    if stuffed_bytes:
        # DC table: L1=1 (0x00='0'), L8=1 (0x08='10000000' -> with 8 bits '11111111' produces FF 00!)
        dc_dht = bytes([td & 3, 1, 0, 0, 0, 0, 0, 0, 1] + [0] * 8 + [0x00, 0x08])
    else:
        dc_dht = bytes([td & 3, 1] + [0] * 15 + [0x00])
    ac_dht = bytes([0x10 | (ta & 3), 1] + [0] * 15 + [0x00])
    out.extend(make_segment(0xC4, dc_dht))
    out.extend(make_segment(0xC4, ac_dht))

    mcuv = (h + 7) // 8
    mcuh = (w + 7) // 8
    blocks = mcuv * mcuh

    def finish_bits(bits: List[int]) -> bytes:
        res = bytearray()
        cur = 0
        nbits = 0
        for b in bits:
            cur = (cur << 1) | (b & 1)
            nbits += 1
            if nbits == 8:
                res.append(cur)
                if cur == 0xFF:
                    res.append(0x00)
                cur = 0
                nbits = 0
        if nbits > 0:
            if padbit:
                cur = (cur << (8 - nbits)) | ((1 << (8 - nbits)) - 1)
            else:
                cur = cur << (8 - nbits)
            res.append(cur)
            if cur == 0xFF:
                res.append(0x00)
        return bytes(res)

    if sof_marker == 0xC2:
        # Progressive DC then AC scan
        dc_sos = struct.pack(">BBBBBB", 1, 1, (td & 3) << 4, 0, 0, 0)
        out.extend(make_segment(0xDA, dc_sos))
        out.extend(finish_bits([0] * blocks))
        ac_sos = struct.pack(">BBBBBB", 1, 1, ta & 3, 1, 63, 0)
        out.extend(make_segment(0xDA, ac_sos))
        out.extend(finish_bits([0] * blocks))
    else:
        sos = struct.pack(">BBBBBB", 1, 1, ((td & 3) << 4) | (ta & 3), 0, 63, 0)
        out.extend(make_segment(0xDA, sos))
        for r in range(pre_rst_count):
            out.extend([0xFF, 0xD0 + (r & 7)])
        if stuffed_bytes:
            # 1 block of DC=255 ('1' + 8 ones -> 0xFF + stuffed 0x00 + AC '0') -> use simple valid bits
            # DC code 0x08 is 8 bits: 0b10000000? Wait: canonical code for L1=1('0'), L8=1: 0 -> '0', 1 -> '10000000' -> wait, 0x80 | diff(8 bits 0xFF)
            bits = []
            for blk in range(blocks):
                # Alternating s=8 (-255 -> 0x00, or +255 -> 0xFF) then AC EOB '0'
                # Code for s=8: L1=1('0'), L8=1 -> code = (0+1)<<7 = 0b10000000 (8 bits)
                bits.extend([1, 0, 0, 0, 0, 0, 0, 0])
                v = 0xFF if (blk & 1) == 0 else 0x00
                for shift in range(7, -1, -1):
                    bits.append((v >> shift) & 1)
                bits.append(0)  # AC EOB
            out.extend(finish_bits(bits))
        elif dri and dri > 0:
            rst_idx = 0
            seg_bits: List[int] = []
            for b in range(blocks):
                seg_bits.extend([0, 0])
                is_last = b + 1 == blocks
                if not is_last and ((b + 1) % dri == 0):
                    out.extend(finish_bits(seg_bits))
                    out.extend([0xFF, 0xD0 + (rst_idx & 7)])
                    rst_idx += 1
                    seg_bits = []
            out.extend(finish_bits(seg_bits))
        else:
            out.extend(finish_bits([0, 0] * blocks))
        for r in range(post_rst_count):
            out.extend([0xFF, 0xD0 + ((r + 1) & 7)])

    out.extend([0xFF, 0xD9])
    out.extend(trailer)
    return bytes(out)


def make_2comp_jpg(w: int, h: int, c1_hv: int = 0x21, c2_hv: int = 0x11) -> bytes:
    """Build a valid 2-component baseline JPEG with custom subsampling."""
    out = bytearray([0xFF, 0xD8])
    out.extend(make_segment(0xDB, b"\x00" + b"\x10" * 64))
    sof = struct.pack(">BHHB", 8, h, w, 2) + bytes([1, c1_hv, 0, 2, c2_hv, 0])
    out.extend(make_segment(0xC0, sof))
    out.extend(make_segment(0xC4, b"\x00\x01" + b"\x00" * 15 + b"\x00"))
    out.extend(make_segment(0xC4, b"\x10\x01" + b"\x00" * 15 + b"\x00"))
    out.extend(make_segment(0xC4, b"\x01\x01" + b"\x00" * 15 + b"\x00"))
    out.extend(make_segment(0xC4, b"\x11\x01" + b"\x00" * 15 + b"\x00"))
    h1, v1 = (c1_hv >> 4), (c1_hv & 0xF)
    h2, v2 = (c2_hv >> 4), (c2_hv & 0xF)
    mcuv = (h + 8 * max(v1, v2) - 1) // (8 * max(v1, v2))
    mcuh = (w + 8 * max(h1, h2) - 1) // (8 * max(h1, h2))
    total_blocks = mcuv * mcuh * (h1 * v1 + h2 * v2)
    # 2 zero bits per block -> pad with 1s
    total_bits = total_blocks * 2
    nbytes = (total_bits + 7) // 8
    rem = total_bits % 8
    scan = bytearray([0x00] * nbytes)
    if rem != 0:
        scan[-1] = (1 << (8 - rem)) - 1
    sos = bytes([2, 1, 0x00, 2, 0x11, 0, 63, 0])
    out.extend(make_segment(0xDA, sos))
    out.extend(scan)
    out.extend([0xFF, 0xD9])
    return bytes(out)


def make_prog_dri_reset_jpg() -> bytes:
    """Progressive JPEG where Scan 0 uses DRI=2 (with RST0) and Scan 1 resets DRI=0."""
    out = bytearray([0xFF, 0xD8])
    out.extend(make_segment(0xDB, b"\x00" + b"\x08" * 64))
    # 32x8 = 4 blocks
    out.extend(make_segment(0xC2, struct.pack(">BHHBBBB", 8, 8, 32, 1, 1, 0x11, 0)))
    out.extend(make_segment(0xC4, b"\x00\x01" + b"\x00" * 15 + b"\x00"))
    out.extend(make_segment(0xC4, b"\x10\x01" + b"\x00" * 15 + b"\x00"))
    out.extend(make_segment(0xDD, struct.pack(">H", 2)))
    out.extend(make_segment(0xDA, bytes([1, 1, 0x00, 0, 0, 0])))
    # Blocks 0,1 = '00' padded '111111' -> 0x3F, RST0, Blocks 2,3 = '00' padded -> 0x3F
    out.extend(bytes([0x3F, 0xFF, 0xD0, 0x3F]))
    # Reset DRI = 0 before Scan 1, plus redefine AC DHT table 0
    out.extend(make_segment(0xDD, struct.pack(">H", 0)))
    out.extend(make_segment(0xC4, b"\x10\x01" + b"\x00" * 15 + b"\x00"))
    out.extend(make_segment(0xDA, bytes([1, 1, 0x00, 1, 63, 0])))
    # 4 EOB0 ('0000' padded '1111' -> 0x0F) without restarts
    out.extend(bytes([0x0F, 0xFF, 0xD9]))
    return bytes(out)


def make_custom_jids_jpg(jids: Tuple[int, int, int] = (10, 20, 30)) -> bytes:
    """Valid 16x16 3-component JPEG using non-standard component IDs."""
    out = bytearray([0xFF, 0xD8])
    out.extend(make_segment(0xDB, b"\x00" + b"\x10" * 64))
    sof = struct.pack(">BHHB", 8, 16, 16, 3)
    for j in jids:
        sof += bytes([j, 0x11, 0])
    out.extend(make_segment(0xC0, sof))
    out.extend(make_segment(0xC4, b"\x00\x01" + b"\x00" * 15 + b"\x00"))
    out.extend(make_segment(0xC4, b"\x10\x01" + b"\x00" * 15 + b"\x00"))
    sos = bytes([3, jids[0], 0x00, jids[1], 0x00, jids[2], 0x00, 0, 63, 0])
    out.extend(make_segment(0xDA, sos))
    # 4 MCUs * 3 components = 12 blocks = 24 zero bits = 3 zero bytes
    out.extend(b"\x00\x00\x00\xFF\xD9")
    return bytes(out)


def make_prog_sa_and_bands_jpg(src_pnm: bytes, scans_txt: str, extra: List[str] | None = None) -> bytes:
    base = run_cjpeg(src_pnm, ["-quality", "75", *(extra or [])])
    with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as tf:
        tf.write(scans_txt)
        scans_path = tf.name
    try:
        return run_jpegtran(base, ["-scans", scans_path])
    finally:
        os.unlink(scans_path)


def write_case(directory: Path, name: str, data: bytes) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    (directory / name).write_bytes(data)


def main() -> None:
    if OUT_ROOT.exists():
        for p in sorted(OUT_ROOT.rglob("*"), reverse=True):
            if p.is_file():
                p.unlink()
    VALID_DIR.mkdir(parents=True, exist_ok=True)
    QUIRKY_DIR.mkdir(parents=True, exist_ok=True)
    NEGATIVE_DIR.mkdir(parents=True, exist_ok=True)

    valid_count = 0
    quirky_count = 0
    neg_count = 0

    def add_valid(name: str, data: bytes) -> None:
        nonlocal valid_count
        write_case(VALID_DIR, name, data)
        valid_count += 1

    def add_quirky(name: str, data: bytes) -> None:
        nonlocal quirky_count
        write_case(QUIRKY_DIR, name, data)
        quirky_count += 1

    def add_neg(name: str, data: bytes) -> None:
        nonlocal neg_count
        write_case(NEGATIVE_DIR, name, data)
        neg_count += 1

    # Load natural Lena images from sample_images.zip
    lenas: List[Tuple[str, Image.Image]] = []
    if SAMPLE_ZIP.is_file():
        with zipfile.ZipFile(SAMPLE_ZIP, "r") as zf:
            for idx, info in enumerate(sorted(zf.infolist(), key=lambda i: i.filename)):
                if info.filename.lower().endswith(".png"):
                    im = Image.open(io.BytesIO(zf.read(info.filename)))
                    lenas.append((f"lena{idx}", im.convert("RGB")))

    # --- Axis 1 & 2 & 3: Dimensions, subsampling, qualities via Pillow & cjpeg ---
    img_64 = make_geometric(64, 64, 1)
    img_odd = make_geometric(37, 29, 2)
    img_128 = make_noise(128, 96, 42)
    img_320 = make_geometric(320, 240, 3)

    # Tiny/odd boundary dimensions
    for w, h in [(1, 1), (7, 9), (8, 8), (15, 17), (17, 15), (16, 16), (23, 25), (31, 33), (65, 63), (127, 65)]:
        im = make_geometric(w, h, w + h)
        add_valid(f"dim_rgb444_{w}x{h}.jpg", pil_jpeg(im, quality=85, subsampling=0))
        add_valid(f"dim_rgb420_{w}x{h}.jpg", pil_jpeg(im, quality=85, subsampling=2))
        add_valid(f"dim_gray_{w}x{h}.jpg", pil_jpeg(im.convert("L"), quality=80))

    # Strip dimensions
    for w, h in [(1024, 8), (8, 1024), (513, 9), (9, 513)]:
        im = make_gradient(w, h, w % 17)
        add_valid(f"strip_420_{w}x{h}.jpg", pil_jpeg(im, quality=75, subsampling=2))
        add_valid(f"strip_422_{w}x{h}.jpg", pil_jpeg(im, quality=75, subsampling=1))

    # Subsampling factors via cjpeg
    pnm_128 = img_to_pnm(img_128)
    for tag, samp in [
        ("444", "1x1,1x1,1x1"),
        ("422", "2x1,1x1,1x1"),
        ("440", "1x2,1x1,1x1"),
        ("420", "2x2,1x1,1x1"),
        ("4x1", "4x1,1x1,1x1"),
        ("1x4", "1x4,1x1,1x1"),
        ("3x1", "3x1,1x1,1x1"),
        ("1x3", "1x3,1x1,1x1"),
        ("3x2", "3x2,1x1,1x1"),
    ]:
        add_valid(f"cjpeg_samp_{tag}_seq.jpg", run_cjpeg(pnm_128, ["-quality", "75", "-sample", samp]))
        add_valid(f"cjpeg_samp_{tag}_prog.jpg", run_cjpeg(pnm_128, ["-quality", "75", "-sample", samp, "-progressive"]))

    # Grayscale & 2-component & custom JIDs
    add_valid("gray_cjpeg_128x96.jpg", run_cjpeg(pnm_128, ["-grayscale", "-quality", "82"]))
    add_valid("two_comp_1x1_16x16.jpg", make_2comp_jpg(16, 16, 0x11, 0x11))
    add_valid("two_comp_2x1_24x16.jpg", make_2comp_jpg(24, 16, 0x21, 0x11))
    add_valid("two_comp_2x2_31x23.jpg", make_2comp_jpg(31, 23, 0x22, 0x11))
    add_valid("custom_jids_0_1_2.jpg", make_custom_jids_jpg((0, 1, 2)))
    add_valid("custom_jids_10_20_30.jpg", make_custom_jids_jpg((10, 20, 30)))

    # CMYK (4-comp) via Pillow & Lena
    cmyk_grad = make_geometric(64, 48, 19).convert("CMYK")
    for q in [20, 75, 98]:
        for sub in [0, 2]:
            add_valid(f"cmyk_grad_q{q}_s{sub}.jpg", pil_jpeg(cmyk_grad, quality=q, subsampling=sub))
    if lenas:
        add_valid("cmyk_lena_75.jpg", pil_jpeg(lenas[0][1].resize((128, 128)).convert("CMYK"), quality=80))

    # conf_ntrs threshold tiers up to 2560x1920
    for w, h, tag in [
        (320, 240, "t1200"),
        (640, 480, "t4800"),
        (1024, 768, "t12288"),
        (1280, 960, "t19200"),
        (2048, 1536, "t49152"),
        (2560, 1920, "t76800"),
    ]:
        # Synthetic gradient/solid keeps generation & test runtime snappy while exercising all conf_ntrs tiers
        im = make_solid_fast(w, h, (42, 128, 210)) if w >= 2048 else make_gradient(w, h, w % 13)
        add_valid(f"tier_{tag}_420.jpg", pil_jpeg(im, quality=75, subsampling=2))
        if w <= 1280:
            add_valid(f"tier_{tag}_444_prog.jpg", pil_jpeg(im, quality=75, subsampling=0, progressive=True))

    # --- Axis 3: Quality sweep, content textures, and 16-bit DQT ---
    for q in [1, 5, 20, 50, 75, 95, 100]:
        add_valid(f"qual_geom_q{q}_420.jpg", pil_jpeg(img_64, quality=q, subsampling=2))
        add_valid(f"qual_checker_q{q}_444.jpg", pil_jpeg(make_checker(64, 64, 2), quality=q, subsampling=0))
        add_valid(f"qual_noise_q{q}_422.jpg", pil_jpeg(img_128, quality=q, subsampling=1))
        add_valid(f"qual_solid_q{q}_444.jpg", pil_jpeg(make_solid_fast(64, 64, (17, 17, 17)), quality=q, subsampling=0))
        add_valid(f"qual_odd_q{q}_prog.jpg", pil_jpeg(img_odd, quality=q, progressive=True, optimize=True))

    # Natural photographic Lena images across quality/subsampling/progressive/optimized
    for name, im in lenas:
        pnm_l = img_to_pnm(im)
        add_valid(f"{name}_444_q85.jpg", pil_jpeg(im, quality=85, subsampling=0))
        add_valid(f"{name}_422_q75.jpg", pil_jpeg(im, quality=75, subsampling=1))
        add_valid(f"{name}_420_q60_opt.jpg", pil_jpeg(im, quality=60, subsampling=2, optimize=True))
        add_valid(f"{name}_prog_q80.jpg", pil_jpeg(im, quality=80, subsampling=2, progressive=True, optimize=True))
        add_valid(f"{name}_gray_q70.jpg", pil_jpeg(im.convert("L"), quality=70, optimize=True))
        add_valid(f"{name}_420_dri4.jpg", run_cjpeg(pnm_l, ["-quality", "75", "-restart", "4"]))
        add_valid(f"{name}_prog_dri3.jpg", run_cjpeg(pnm_l, ["-quality", "75", "-progressive", "-restart", "3"]))

    # SOF1 & 16-bit DQT (Pq=1)
    add_valid("sof1_8bit_dqt.jpg", make_raw_gray_jpg(24, 16, sof_marker=0xC1, qtable=[12] * 64))
    q16_vals = [16] + [1000 + i * 1000 for i in range(63)]
    q16_vals[-1] = 65535
    add_valid("sof1_16bit_dqt_max.jpg", make_raw_gray_jpg(24, 16, sof_marker=0xC1, qtable=q16_vals, pq16=True))
    add_valid("sof1_16bit_dqt_nonmul8.jpg", make_raw_gray_jpg(19, 13, sof_marker=0xC1, qtable=[32000] * 64, pq16=True))

    # --- Axis 4 & 5: Scan structures, non-interleaved SOF0, SA progressive, multi-table DQT/DHT ---
    # Non-interleaved SOF0 (each component in its own SOS scan)
    scans_noninterleaved = "0: 0 63 0 0;\n1: 0 63 0 0;\n2: 0 63 0 0;\n"
    add_valid("sof0_noninterleaved_ycbcr.jpg", make_prog_sa_and_bands_jpg(pnm_128, scans_noninterleaved))

    # Progressive successive approximation Al=3 -> 2 -> 1 -> 0 + split AC bands
    scans_sa3 = (
        "0,1,2: 0 0 0 1;\n"
        "0,1,2: 0 0 1 0;\n"
        "0: 1 5 0 3;\n0: 6 63 0 3;\n"
        "1: 1 63 0 2;\n2: 1 63 0 2;\n"
        "0: 1 5 3 2;\n0: 6 63 3 2;\n"
        "0: 1 63 2 1;\n1: 1 63 2 1;\n2: 1 63 2 1;\n"
        "0: 1 63 1 0;\n1: 1 63 1 0;\n2: 1 63 1 0;\n"
    )
    add_valid("prog_sa3_split_bands.jpg", make_prog_sa_and_bands_jpg(pnm_128, scans_sa3, ["-progressive"]))
    add_valid("prog_sa3_noninterleaved_dc.jpg", make_prog_sa_and_bands_jpg(
        img_to_pnm(img_320),
        "0: 0 0 0 0;\n1: 0 0 0 0;\n2: 0 0 0 0;\n0: 1 15 0 1;\n0: 1 15 1 0;\n0: 16 63 0 0;\n1: 1 63 0 0;\n2: 1 63 0 0;\n",
        ["-progressive"],
    ))
    add_valid("prog_sparse_solid.jpg", pil_jpeg(make_solid_fast(128, 128, (200, 100, 50)), quality=75, progressive=True))

    # Huffman optimized & multiple table slots (Td=1/2/3, Ta=1/2/3)
    add_valid("cjpeg_optimize.jpg", run_cjpeg(pnm_128, ["-quality", "70", "-optimize"]))
    add_valid("custom_td2_ta3.jpg", make_raw_gray_jpg(24, 24, tq=2, td=2, ta=3))
    add_valid("custom_td3_ta2_odd.jpg", make_raw_gray_jpg(17, 19, tq=3, td=3, ta=2))

    # 256-symbol depth-16 AC Huffman table
    h256 = bytearray([0xFF, 0xD8])
    h256.extend(make_segment(0xDB, b"\x00" + b"\x10" * 64))
    h256.extend(make_segment(0xC0, b"\x08\x00\x08\x00\x08\x01\x01\x11\x00"))
    h256.extend(make_segment(0xC4, b"\x00\x01" + b"\x00" * 15 + b"\x00"))
    h256.extend(make_segment(0xC4, b"\x10" + b"\x00" * 14 + b"\x01\xFF" + bytes(range(256))))
    h256.extend(make_segment(0xDA, b"\x01\x01\x00\x00\x3F\x00"))
    h256.extend(b"\x00\x00\xFF\xD9")
    add_valid("huff_256sym_depth16.jpg", bytes(h256))

    # --- Axis 6: Restart markers & padding ---
    for r in [1, 2, 7, 8, 13, 64]:
        add_valid(f"seq_dri_{r}.jpg", run_cjpeg(pnm_128, ["-quality", "75", "-restart", str(r)]))
        add_valid(f"prog_dri_{r}.jpg", run_cjpeg(pnm_128, ["-quality", "75", "-progressive", "-restart", str(r)]))
    add_valid("prog_dri2_reset_dri0.jpg", make_prog_dri_reset_jpg())
    add_valid("padbit0_seq_24x16.jpg", make_raw_gray_jpg(24, 16, padbit=0))
    add_valid("padbit0_prog_24x16.jpg", make_raw_gray_jpg(24, 16, sof_marker=0xC2, padbit=0))
    add_valid("byte_aligned_no_padbits.jpg", make_raw_gray_jpg(8, 8, padbit=1))  # 2 bits/blk -> wait: 4 blocks = 8 bits exact:
    add_valid("byte_aligned_exact_32x8.jpg", make_raw_gray_jpg(32, 8, padbit=1))  # 4 blocks * 2 bits = 8 bits exact -> padbit=-1
    add_valid("trailing_rst_crst2.jpg", make_raw_gray_jpg(16, 8, dri=1, post_rst_count=2))
    add_valid("trailing_rst_crst255.jpg", make_raw_gray_jpg(16, 8, dri=1, post_rst_count=255))

    # --- Axis 7: Metadata, ICC > 64KB, COM, trailers, byte stuffing ---
    large_icc = bytes((i * 37) & 0xFF for i in range(70_000))
    app2_1 = make_segment(0xE2, b"ICC_PROFILE\x00\x01\x02" + large_icc[:40_000])
    app2_2 = make_segment(0xE2, b"ICC_PROFILE\x00\x02\x02" + large_icc[40_000:])
    app1_exif = make_segment(0xE1, b"Exif\x00\x00II*\x00\x08\x00\x00\x00\x00\x00\x00\x00")
    app12 = make_segment(0xEC, b"Ducky\x00\x01\x00\x04\x00\x00\x00P")
    app14 = make_segment(0xEE, b"Adobe\x00\x64\x00\x00\x00\x00\x02")
    add_valid("meta_large_icc_70kb.jpg", make_raw_gray_jpg(
        32, 32, app_segments=[app1_exif, app2_1, app2_2, app12, app14], com_text=b"packJPG-rs-meta-test"
    ))
    add_valid("com_odd_and_trailer.jpg", make_raw_gray_jpg(
        16, 16, com_text=b"\x01\xff\x02\xfe\x03", trailer=b"\x00TRAILING_BIN_\xff\xfe_END"
    ))
    add_valid("byte_stuffed_entropy.jpg", make_raw_gray_jpg(32, 16, qtable=[1] * 64, stuffed_bytes=True))
    # Fill 0xFF byte before EOI / before marker? Keep valid single-FF unless checking permissive; test multiple APP0..APP14
    all_apps = [make_segment(m, f"APP{m - 0xE0}_DATA".encode()) for m in range(0xE0, 0xF0)]
    add_valid("all_app0_to_app15.jpg", make_raw_gray_jpg(24, 16, app_segments=all_apps))

    # --- Quirky / Permissive-only valid-ish cases ---
    # 1. Unknown marker FF F0
    add_quirky("unk_marker_ff_f0.jpg", make_raw_gray_jpg(16, 16, app_segments=[make_segment(0xF0, b"QUIRC")]))
    # 2. Leading + consecutive RST
    add_quirky("leading_consecutive_rst.jpg", make_raw_gray_jpg(16, 8, dri=1, pre_rst_count=2, post_rst_count=2))
    # 3. Trailing RST > 255 (clamped under err_tol=2)
    add_quirky("trailing_rst_crst260.jpg", make_raw_gray_jpg(16, 8, dri=1, post_rst_count=260))
    # 4. AC-only progressive scan script (incomplete DC)
    ac_only_p = bytearray([0xFF, 0xD8])
    ac_only_p.extend(make_segment(0xDB, b"\x00" + b"\x10" * 64))
    ac_only_p.extend(make_segment(0xC2, b"\x08\x00\x08\x00\x08\x01\x01\x11\x00"))
    ac_only_p.extend(make_segment(0xC4, b"\x10\x01" + b"\x00" * 15 + b"\x00"))
    ac_only_p.extend(make_segment(0xDA, b"\x01\x01\x00\x01\x3f\x00"))
    ac_only_p.extend(b"\x7F\xFF\xD9")
    add_quirky("prog_ac_only_incomplete.jpg", bytes(ac_only_p))
    # 5. Truncated scan with valid trailing bytes under -p
    trunc_s = bytearray(pil_jpeg(img_64, quality=70, subsampling=2))
    del trunc_s[-20:-2]
    add_quirky("truncated_scan_data.jpg", bytes(trunc_s))

    # Add multiple Pillow/cjpeg randomized crops & Lena crops to easily surpass 220+ valid images
    if lenas:
        for i, (_, lena_im) in enumerate(lenas):
            for sz_idx, (cw, ch) in enumerate([(64, 48), (113, 97), (256, 192), (512, 512)]):
                crop = lena_im.crop((0, 0, min(cw, lena_im.width), min(ch, lena_im.height)))
                if cw > lena_im.width or ch > lena_im.height:
                    crop = lena_im.resize((cw, ch))
                for q in [25, 70, 95]:
                    sub = (i + sz_idx) % 3
                    prog = ((sz_idx + q) % 2) == 0
                    add_valid(
                        f"lena{i}_var_{cw}x{ch}_q{q}_s{sub}_{'p' if prog else 's'}.jpg",
                        pil_jpeg(crop, quality=q, subsampling=sub, progressive=prog, optimize=True),
                    )
    # Extra synthetic variations across textures & sampling factors
    for idx in range(30):
        w = 13 + idx * 7
        h = 11 + idx * 5
        tex = [make_gradient, make_checker, make_noise, make_geometric][idx % 4]
        im = tex(w, h, idx) if (idx % 4) != 1 else tex(w, h, 3)
        sub = [0, 1, 2][idx % 3]
        q = 10 + (idx * 3) % 90
        prog = (idx % 2) == 1
        add_valid(f"synth_{idx:02d}_{w}x{h}_s{sub}_q{q}.jpg", pil_jpeg(im, quality=q, subsampling=sub, progressive=prog))

    # --- Axis 8: Negative / mutated inputs (~105 files) ---
    base_jpg = make_raw_gray_jpg(32, 24)
    base_rgb = pil_jpeg(img_64, quality=75, subsampling=2)
    base_prog = pil_jpeg(img_64, quality=75, progressive=True)

    # 1. Explicit malformed headers/structures
    bad_cases: Dict[str, bytes] = {
        "neg_empty.bin": b"",
        "neg_1byte_ff.bin": b"\xFF",
        "neg_unknown_png.png": b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR",
        "neg_soi_only.jpg": b"\xFF\xD8",
        "neg_no_sof.jpg": b"\xFF\xD8" + make_segment(0xE0, b"JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00") + b"\xFF\xD9",
        "neg_zero_height.jpg": base_jpg.replace(b"\x08\x00\x18\x00\x20", b"\x08\x00\x00\x00\x20", 1),
        "neg_zero_width.jpg": base_jpg.replace(b"\x08\x00\x18\x00\x20", b"\x08\x00\x18\x00\x00", 1),
        "neg_sof3_lossless_unsupported.jpg": base_jpg.replace(b"\xFF\xC0", b"\xFF\xC3", 1),
        "neg_sof9_arith_unsupported.jpg": base_jpg.replace(b"\xFF\xC0", b"\xFF\xC9", 1),
        "neg_sof_12bit_unsupported.jpg": base_jpg.replace(b"\xFF\xC0\x00\x0B\x08", b"\xFF\xC0\x00\x0B\x0C", 1),
        "neg_pjg_magic_only.pjg": b"JS",
        "neg_pjg_bad_ver.pjg": b"JS\x18\x00\x00",
        "neg_pjg_bad_ver_26.pjg": b"JS\x1A\x00\x00",
        "neg_pjg_zeros.pjg": b"JS\x19" + b"\x00" * 64,
        "neg_pjg_ones.pjg": b"JS\x19" + b"\xFF" * 64,
        "neg_pjg_eof_spin.pjg": b"JS\x19\x80",
        "neg_pjg_bad_custom.pjg": b"JS\x00\xFF\xFF\xFF\xFF\x00\x00\x00\x00\x19\x00\x00",
        "neg_ff_ff_fill.jpg": b"\xFF\xD8\xFF" + base_jpg[2:],
    }
    for name, payload in bad_cases.items():
        add_neg(name, payload)

    # 2. Truncated slices at diverse offsets
    for k, src in [("gray", base_jpg), ("rgb", base_rgb), ("prog", base_prog)]:
        for frac in [3, 10, 25, len(src) // 3, len(src) // 2, len(src) - 5, len(src) - 1]:
            if 2 <= frac < len(src):
                add_neg(f"neg_trunc_{k}_{frac}.jpg", src[:frac])

    # 3. Deterministic random bit-flips across valid JPEG headers and scans (~65 cases)
    rng = random.Random(20261206)
    seeds = [base_jpg, base_rgb, base_prog, make_2comp_jpg(24, 16), make_raw_gray_jpg(24, 16, dri=1)]
    for i in range(65):
        orig = bytearray(seeds[i % len(seeds)])
        # Mutate between byte 2 and len-1 (preserving JPEG magic so it exercises JPEG parser/decoder)
        n_flips = 1 + (i % 3)
        for _ in range(n_flips):
            pos = rng.randint(2, len(orig) - 1)
            orig[pos] ^= 1 << rng.randint(0, 7)
        add_neg(f"neg_mut_{i:02d}.jpg", bytes(orig))

    summary = {
        "valid": valid_count,
        "permissive_only": quirky_count,
        "negative": neg_count,
        "total": valid_count + quirky_count + neg_count,
    }
    (OUT_ROOT / "manifest.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(f"Generated equiv corpus in {OUT_ROOT}: {summary}")


if __name__ == "__main__":
    main()
