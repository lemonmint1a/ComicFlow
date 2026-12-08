#!/usr/bin/env python3
"""Regenerate the white-on-transparent icon atlas used by the egui UI.

The Python build draws its line icons with QSvgRenderer. This script renders the
same SVGs into a 48px grid so the Rust UI can use one texture and tint it with
the theme colour.
"""

from __future__ import annotations

import importlib.util
import os
import sys
from pathlib import Path

ICONS = [
    "folder_open",
    "file",
    "chevron_left",
    "chevron_right",
    "prev",
    "next",
    "fit",
    "direction",
    "spread",
    "continuous",
    "hdr",
    "bookmark",
    "bookmark_filled",
    "thumbs",
    "fullscreen",
    "settings",
    "play",
    "pause",
    "page",
    "archive",
    "image",
    "raw",
    "book_open",
    "clock",
    "trash",
    "close",
    "rotate",
    "original",
    "panel_right",
    "folder",
    "sun",
    "monitor",
]
COLS = 8
CELL = 48


def load_icons_module():
    candidates = [
        Path(__file__).resolve().parents[2] / "viewer" / "comicflow" / "ui" / "icons.py",
        Path(os.path.expanduser("~")) / "Documents" / "opencode" / "viewer" / "comicflow" / "ui" / "icons.py",
    ]
    for path in candidates:
        if path.is_file():
            spec = importlib.util.spec_from_file_location("cf_icons", path)
            module = importlib.util.module_from_spec(spec)
            assert spec.loader is not None
            spec.loader.exec_module(module)
            return module
    raise SystemExit("viewer/comicflow/ui/icons.py를 찾지 못했습니다")


def main() -> int:
    from PySide6.QtCore import QByteArray, QRectF, Qt
    from PySide6.QtGui import QColor, QGuiApplication, QImage, QPainter
    from PySide6.QtSvg import QSvgRenderer

    app = QGuiApplication.instance() or QGuiApplication([])
    _ = app
    icons = load_icons_module()
    rows = (len(ICONS) + COLS - 1) // COLS
    sheet = QImage(COLS * CELL, rows * CELL, QImage.Format.Format_ARGB32_Premultiplied)
    sheet.fill(Qt.GlobalColor.transparent)

    painter = QPainter(sheet)
    painter.setRenderHint(QPainter.RenderHint.Antialiasing, True)
    for index, name in enumerate(ICONS):
        svg = icons._svg(name, "#ffffff")
        renderer = QSvgRenderer(QByteArray(svg.encode("utf-8")))
        x = (index % COLS) * CELL
        y = (index // COLS) * CELL
        renderer.render(painter, QRectF(x, y, CELL, CELL))
    painter.end()

    if not sheet.save(str(ATLAS), "PNG"):
        raise SystemExit(f"PNG 저장 실패: {ATLAS}")
    print(f"wrote {ATLAS} ({sheet.width()}x{sheet.height()}, {len(ICONS)} icons)")
    print("ICON_NAMES:")
    for index, name in enumerate(ICONS):
        print(f"  {index:>2} {name}")
    return 0


ROOT = Path(__file__).resolve().parents[1]
ATLAS = ROOT / "crates" / "comicflow-app" / "assets" / "icons.png"

if __name__ == "__main__":
    sys.exit(main())
