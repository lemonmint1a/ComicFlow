#!/usr/bin/env python3
"""Build the M8 stability corpus under %TEMP%\\opencode\\cf_m8.

Contains a 60-page folder for open/close and soak runs plus deliberately
truncated/corrupt files for graceful-failure checks.
"""

from __future__ import annotations

import os
import shutil
import sys
from pathlib import Path

TEMP = Path(os.environ.get("TEMP", ".")) / "opencode"
ROOT = TEMP / "cf_m8"
PAGES = ROOT / "pages"
CORRUPT = ROOT / "corrupt"
ASSETS = Path(__file__).resolve().parent.parent / "crates" / "comicflow-core" / "tests" / "assets"


def find_page_source() -> Path | None:
    for candidate in (TEMP / "cf_m1" / "comic", TEMP / "cf_m4" / "spread", TEMP / "cf_m6"):
        if not candidate.is_dir():
            continue
        images = sorted(
            path
            for path in candidate.iterdir()
            if path.suffix.lower() in {".jpg", ".jpeg", ".png", ".webp", ".gif"}
        )
        if len(images) >= 20:
            return candidate
    return None


def copy_pages() -> int:
    source = find_page_source()
    PAGES.mkdir(parents=True, exist_ok=True)
    existing = sorted(PAGES.glob("page*.jpg"))
    if source is not None and len(existing) < 60:
        images = sorted(
            path
            for path in source.iterdir()
            if path.suffix.lower() in {".jpg", ".jpeg", ".png", ".webp", ".gif"}
        )[:60]
        for index, image in enumerate(images, start=1):
            target = PAGES / f"page{index:03d}{image.suffix.lower()}"
            if not target.exists():
                shutil.copy2(image, target)
        return len(images)

    if len(existing) >= 60:
        return len(existing)

    try:
        from PIL import Image, ImageDraw
    except Exception:
        return 0
    for index in range(1, 61):
        image = Image.new("RGB", (720, 1080), (30 + index % 40, 40, 60))
        draw = ImageDraw.Draw(image)
        draw.rectangle([40, 40, 680, 1040], outline=(220, 220, 220), width=3)
        draw.text((80, 100), f"ComicFlow M8 page {index:02d}", fill=(240, 240, 240))
        image.save(PAGES / f"page{index:03d}.jpg", quality=88)
    return 60


def copy_codec_pages() -> int:
    """Add small valid HEIC/AVIF pages to the normal page set.

    The 4:4:4 HEIC exercises the second pure-Rust decoder and the 10-bit AVIF
    exercises the 16-bit path; both are tiny, so soak/navigation timing stays
    dominated by the JPEG pages.
    """
    PAGES.mkdir(parents=True, exist_ok=True)
    copied = 0
    for source_name, target_name in (
        ("tiny_444.heic", "page061.heic"),
        ("tiny16.avif", "page062.avif"),
    ):
        source = ASSETS / source_name
        target = PAGES / target_name
        if source.is_file():
            if not target.exists():
                shutil.copy2(source, target)
            copied += 1
    return copied


def truncate(source: Path | None, target: Path, fraction: float) -> None:
    if source is None or not source.is_file():
        target.write_bytes(b"")
        return
    data = source.read_bytes()
    target.write_bytes(data[: max(16, int(len(data) * fraction))])


def make_corrupt() -> None:
    CORRUPT.mkdir(parents=True, exist_ok=True)
    page = next(PAGES.glob("page*.jpg"), None)
    truncate(page, CORRUPT / "truncated.jpg", 0.02)
    truncate(ASSETS / "tiny_444.heic", CORRUPT / "truncated.heic", 0.05)
    truncate(ASSETS / "tiny16.avif", CORRUPT / "truncated.avif", 0.05)
    (CORRUPT / "empty.jpg").write_bytes(b"")
    (CORRUPT / "bad.png").write_bytes(b"\x89PNG\r\n\x1a\n" + b"broken" * 32)
    (CORRUPT / "bad.heic").write_bytes(b"\x00\x00\x00\x18ftypheic" + b"broken" * 32)
    (CORRUPT / "bad.avif").write_bytes(b"\x00\x00\x00\x1cftypavif" + b"broken" * 32)
    (CORRUPT / "bad.exr").write_bytes(bytes([0x76, 0x2F, 0x31, 0x01]) + b"broken" * 64)
    (CORRUPT / "bad.nef").write_bytes(b"II*\x00" + b"\x00" * 128)
    (CORRUPT / "bad.pdf").write_bytes(b"%PDF-1.7\n1 0 obj\n<< broken >>\n")
    archive = next((TEMP / "cf_m2").glob("*.cbz"), None)
    if archive is None:
        archive = next((TEMP / "cf_test").glob("*.cbz"), None)
    if archive is None:
        archive = next((TEMP / "cf_gui3").glob("*.cbz"), None)
    truncate(archive, CORRUPT / "bad.cbz", 0.45)
    (CORRUPT / "notes.txt").write_text("not an image\n", encoding="utf-8")


def make_nav_folders() -> int:
    nav = ROOT / "nav"
    nav.mkdir(parents=True, exist_ok=True)
    images = sorted(PAGES.glob("page*.jpg"))[:3]
    for index in (1, 2, 3):
        folder = nav / f"vol{index}"
        folder.mkdir(parents=True, exist_ok=True)
        for page in images:
            target = folder / page.name
            if not target.exists():
                shutil.copy2(page, target)
    return 3


def main() -> int:
    ROOT.mkdir(parents=True, exist_ok=True)
    pages = copy_pages()
    codec_pages = copy_codec_pages()
    make_corrupt()
    nav = make_nav_folders()
    print(f"corpus: {ROOT}")
    print(f"  pages: {pages}")
    print(f"  codec pages: {codec_pages} (HEIC/AVIF)")
    print(f"  nav folders: {nav} (vol1..vol3)")
    for path in sorted(CORRUPT.iterdir()):
        print(f"  corrupt/{path.name:<16} {path.stat().st_size:>8} bytes")
    if pages < 20:
        print("warning: 20페이지 이상의 원본을 찾지 못했습니다")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
