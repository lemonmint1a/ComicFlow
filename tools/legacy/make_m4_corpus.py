"""Create the M4 visual-test corpus under %TEMP%\\opencode\\cf_m4.

The corpus is intentionally small on disk but includes tall webtoon pages,
a 60 MP strip, spread pages, and animated GIF/WebP/APNG samples.
"""

import os
import shutil

from PIL import Image, ImageDraw

BASE = os.path.join(os.environ["TEMP"], "opencode", "cf_m4")


def main() -> None:
    os.makedirs(BASE, exist_ok=True)

    web = os.path.join(BASE, "webtoon8k")
    os.makedirs(web, exist_ok=True)
    for i in range(1, 5):
        im = Image.new("RGB", (2000, 8000), (245, 245, 248))
        draw = ImageDraw.Draw(im)
        for y in range(0, 8000, 400):
            draw.rectangle(
                (80, y + 40, 1920, y + 340),
                fill=(70 + (i * 17) % 120, 120, 210),
            )
            draw.text((120, y + 70), f"8K WEBTOON {i} / {y}", fill=(255, 255, 255))
        im.save(os.path.join(web, f"{i:02d}.jpg"), quality=88)

    im = Image.new("RGB", (3000, 20000), (250, 250, 252))
    draw = ImageDraw.Draw(im)
    for y in range(0, 20000, 500):
        draw.rectangle(
            (100, y + 50, 2900, y + 420),
            fill=(40 + (y // 500 * 13) % 150, 120, 200),
        )
        draw.text((160, y + 100), f"TALL STRIP {y}", fill=(255, 255, 255))
    im.save(os.path.join(BASE, "tall_60mp.jpg"), quality=85)

    spread = os.path.join(BASE, "spread")
    os.makedirs(spread, exist_ok=True)
    for i in range(1, 7):
        im = Image.new("RGB", (1200, 1800), (25 + i * 18, 40, 70))
        draw = ImageDraw.Draw(im)
        draw.rectangle((40, 40, 1160, 1760), outline=(220, 225, 235), width=5)
        draw.text((70, 70), f"PAGE {i}", fill=(255, 220, 120))
        im.save(os.path.join(spread, f"{i:02d}.jpg"), quality=90)

    anim = os.path.join(BASE, "anim")
    os.makedirs(anim, exist_ok=True)
    for name, src in [
        (
            "d1.gif",
            os.path.join(os.environ["TEMP"], "opencode", "cf_gif_disposal", "d1.gif"),
        ),
        (
            "test_anim.webp",
            os.path.join(os.environ["TEMP"], "opencode", "cf_m3", "test_anim.webp"),
        ),
        (
            "test_anim.png",
            os.path.join(os.environ["TEMP"], "opencode", "cf_m3", "test_anim.png"),
        ),
    ]:
        if os.path.exists(src):
            shutil.copy2(src, os.path.join(anim, name))

    print(f"corpus: {BASE}")


if __name__ == "__main__":
    main()
