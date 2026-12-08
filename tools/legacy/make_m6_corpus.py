#!/usr/bin/env python3
"""Build the M6 RAW/HDR/EXIF corpus under %TEMP%\\opencode\\cf_m6.

The M6 checks need real camera RAW files (Nikon NEF, Kodak KDC, Canon CR2 and a
Sony A7 V ARW with only an embedded JPEG), scene-referred EXR/HDR/PFM/float TIFF
images and a JPEG whose EXIF orientation must be applied. Most of these already
exist in the M3/M5 test corpora; this script copies them into one folder and
generates the small EXIF fixtures when Pillow is available.
"""

from __future__ import annotations

import os
import shutil
import sys
from pathlib import Path

TEMP = Path(os.environ.get("TEMP", ".")) / "opencode"
ROOT = TEMP / "cf_m6"
SOURCES = [TEMP / "cf_test", TEMP / "cf_sony", TEMP / "cf_exif", TEMP / "cf_gui"]

# (source name, destination name)
COPIES = [
    ("sample.nef", "sample.nef"),
    ("sample.kdc", "sample.kdc"),
    ("sample.cr2", "sample.cr2"),
    ("test.exr", "test.exr"),
    ("test.hdr", "test.hdr"),
    ("test.pfm", "test.pfm"),
    ("test_float.tif", "test_float.tif"),
    ("photo.jpg", "exif_canon.jpg"),
]

SONY_FILES = ["sony_a7v_01.arw", "sony_a7v_02.arw", "sony_a7v_03.arw"]


def find(name: str) -> Path | None:
    for folder in SOURCES:
        candidate = folder / name
        if candidate.is_file():
            return candidate
    for folder in SOURCES:
        if folder.is_dir():
            for candidate in folder.rglob(name):
                if candidate.is_file():
                    return candidate
    return None


def copy_file(name: str, destination: str) -> bool:
    source = find(name)
    if source is None:
        return False
    target = ROOT / destination
    if not target.exists() or target.stat().st_size != source.stat().st_size:
        shutil.copy2(source, target)
    return True


def make_oriented_jpeg() -> bool:
    try:
        from PIL import Image
    except Exception:
        return False
    # 200x100 red block; orientation 6 means the viewer must show 100x200.
    image = Image.new("RGB", (200, 100), (220, 40, 40))
    for x in range(200):
        for y in range(100):
            image.putpixel((x, y), (220 - x // 2, 40 + y, 40 + x // 4))
    exif = Image.Exif()
    exif[274] = 6
    exif[271] = "ComicFlow"
    exif[272] = "Orientation Probe"
    image.save(ROOT / "oriented.jpg", exif=exif.tobytes(), quality=92)
    return True


def make_float_tiff() -> bool:
    try:
        import numpy as np
        from PIL import Image
    except Exception:
        return False
    width, height = 240, 160
    x = np.linspace(0.0, 1.0, width, dtype=np.float32)[None, :]
    y = np.linspace(0.0, 1.0, height, dtype=np.float32)[:, None]
    data = np.stack([x * 4.0, y * 4.0, (x + y) * 2.0], axis=2).astype(np.float32)
    # Pillow stores mode F as a single channel; RGB float TIFFs are written by
    # the existing M3 fixture, so only use this as a fallback grayscale sample.
    Image.fromarray(data[:, :, 0], mode="F").save(ROOT / "float_fallback.tif")
    return True


def main() -> int:
    ROOT.mkdir(parents=True, exist_ok=True)
    missing: list[str] = []
    for source, destination in COPIES:
        if not copy_file(source, destination):
            missing.append(source)
    for name in SONY_FILES:
        if not copy_file(name, name):
            missing.append(name)

    if not make_oriented_jpeg():
        print("warning: Pillow is not available; oriented.jpg was not generated")
    if not (ROOT / "test_float.tif").exists():
        make_float_tiff()

    print(f"corpus: {ROOT}")
    for path in sorted(ROOT.iterdir()):
        if path.is_file():
            print(f"  {path.name:<24} {path.stat().st_size:>10} bytes")
    if missing:
        print("warning: missing source files: " + ", ".join(missing))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
