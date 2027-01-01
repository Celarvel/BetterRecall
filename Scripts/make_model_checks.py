# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Draws the built-in test pages of the AI models and records what each installed model answers on the processor.

Usage: python -X utf8 Scripts/make_model_checks.py pages
       python -X utf8 Scripts/make_model_checks.py results --worker <br-worker.exe> --home <empty folder> [--models <folder>]
           [--only ocr|embedder|nsfw|ner]
"""

import argparse
import json
import subprocess
from pathlib import Path

OUT = Path(__file__).resolve().parent.parent / "rust" / "crates" / "br-worker" / "src" / "checks"
FONTS = Path("C:/Windows/Fonts")
SIZE = (1280, 720)

MIXED = [
    ("segoeui.ttf", 30, "Quarterly figures for the northern stores"),
    ("segoeui.ttf", 18, "The storage room opens at 8:30. Please bring the grey boxes to shelf 14."),
    ("segoeui.ttf", 18, "Bảng doanh thu tháng mười hai: cửa hàng số 7 tăng 12,5 % so với năm trước."),
    ("segoeui.ttf", 18, "Größere Bestellungen über 2.400 € müssen vorher geprüft werden."),
    ("msyh.ttc", 20, "会议改到星期四上午十点，请带上第三季度的报告。"),
    ("YuGothM.ttc", 20, "倉庫の在庫は金曜日までに確認してください。"),
    ("consola.ttf", 17, "let total = rows.iter().map(|r| r.price * 1.19).sum();"),
    ("segoeui.ttf", 13, "Order 48-2207-B was packed on 14 March and left the building at 16:42 with two other parcels."),
]
DARK = [
    "The build finished after 214 seconds. Three warnings remain in the module for the calendar, none of them new since Monday.",
    "If the lamp above the door blinks twice, the outer gate is still open; close it before the inner gate is unlocked again.",
    "error[E0308]: mismatched types: expected `Option<u32>`, found `u32` in src/shelf.rs, line 88, column 17 to column 29",
    "Nếu cửa kho vẫn mở sau 22 giờ, hãy gọi cho phòng bảo vệ và ghi lại thời gian vào sổ trực ở quầy số 3.",
    "The red train leaves platform 9 at 07:15 and arrives at 11:48; the blue one needs 35 minutes longer but costs less.",
    "Water the ferns every second day, the cactus once a month, and never place the orchid next to the open window in winter.",
    "Ship 1200 screws M4 x 16, 800 washers and 25 metres of cable to hall C, then send the empty pallets back by Friday.",
    "2027-02-11 09:31:07 INFO  indexer: 5120 items checked, 37 changed, 0 failed, next run in 900 s, free space 48.2 GB",
]
CITIES = ["Oslo", "Lyon", "Porto", "Graz", "Turin", "Ghent", "Malmö", "Bergen", "Cork", "Brno", "Pilsen", "Tartu", "Vigo",
          "Lucca", "Namur", "Huế", "Kyoto"]


def font(name, size):
    from PIL import ImageFont

    return ImageFont.truetype(str(FONTS / name), size)


def save(image, name, **how):
    path = OUT / f"{name}.webp"
    image.save(path, "WEBP", method=6, **how)
    print(f"{path.name}: {path.stat().st_size} bytes")


def mixed():
    from PIL import Image, ImageDraw

    im = Image.new("RGB", SIZE, (250, 250, 248))
    d = ImageDraw.Draw(im)
    d.rectangle((0, 0, SIZE[0], 40), fill=(38, 70, 110))
    d.text((24, 8), "Stock list - page 3 of 12", font=font("segoeui.ttf", 18), fill=(255, 255, 255))
    y = 70
    for name, size, text in MIXED:
        d.text((60, y), text, font=font(name, size), fill=(25, 25, 30))
        y += size + 34
    d.rectangle((60, 590, 620, 690), fill=(30, 32, 36))
    d.text((80, 604), "Dark box: 3 of 5 lamps are on", font=font("segoeui.ttf", 18), fill=(220, 224, 230))
    d.text((80, 644), "Next check at 17:05", font=font("segoeui.ttf", 18), fill=(140, 200, 150))
    save(im, "mixed", lossless=True)


def table():
    from PIL import Image, ImageDraw

    im = Image.new("RGB", SIZE, (255, 255, 255))
    d = ImageDraw.Draw(im)
    f = font("segoeui.ttf", 14)
    heads = ["No.", "City", "Code", "Boxes", "Weight kg", "Price", "Share", "Date"]
    xs = [30, 110, 290, 430, 560, 720, 900, 1050]
    for row in range(18):
        y = 24 + row * 37
        if row == 0:
            d.rectangle((20, y - 6, 1250, y + 26), fill=(225, 232, 240))
            cells = heads
        else:
            n = row * 7919 % 1000
            cells = [str(1000 + row), CITIES[row - 1], f"K{n:03d}-{row * 13 % 97:02d}", str(n * 3 % 412), f"{n * 1.37:.1f}",
                     f"{n * 4.19:,.2f} €", f"{n % 100}.{row % 10} %", f"{row % 28 + 1:02d}.{row % 12 + 1:02d}.2027"]
        for x, text in zip(xs, cells):
            d.text((x, y), text, font=f, fill=(20, 20, 20))
        d.line((20, y + 29, 1250, y + 29), fill=(205, 205, 205))
    save(im, "table", lossless=True)


def dark():
    from PIL import Image, ImageDraw

    im = Image.new("RGB", SIZE, (24, 25, 28))
    d = ImageDraw.Draw(im)
    for i, text in enumerate(DARK):
        size = 15 if i % 2 else 17
        d.text((36, 40 + i * 82), text, font=font("consola.ttf" if text[:1].isdigit() else "segoeui.ttf", size),
               fill=(205, 208, 214) if i % 3 else (130, 190, 235))
    save(im, "dark", lossless=True)


def shapes():
    import numpy as np
    from PIL import Image, ImageDraw, ImageFilter

    r = np.random.default_rng(4)
    im = Image.new("RGB", SIZE, (120, 90, 80))
    d = ImageDraw.Draw(im)
    for _ in range(30):
        x, y, w, h = r.integers(0, 1280), r.integers(0, 720), r.integers(100, 500), r.integers(80, 300)
        k = r.uniform(0.7, 1.1)
        fill = tuple(int(min(255, v * k)) for v in (224, 172, 140))
        d.ellipse((int(x - w // 2), int(y - h // 2), int(x + w // 2), int(y + h // 2)), fill=fill)
    save(im.filter(ImageFilter.GaussianBlur(12)), "shapes", quality=70)


def picture():
    from PIL import Image, ImageDraw, ImageFilter

    im = Image.new("RGB", SIZE, (150, 195, 235))
    d = ImageDraw.Draw(im)
    for y in range(420):
        d.line((0, y, 1280, y), fill=(110 + y // 6, 165 + y // 7, 225 + y // 30))
    d.ellipse((960, 60, 1080, 180), fill=(255, 225, 120))
    d.polygon([(0, 420), (260, 180), (520, 420)], fill=(110, 120, 135))
    d.polygon([(330, 420), (640, 130), (980, 420)], fill=(90, 100, 118))
    d.rectangle((0, 420, 1280, 720), fill=(96, 150, 84))
    d.rectangle((720, 380, 980, 580), fill=(190, 90, 70))
    d.polygon([(700, 380), (850, 270), (1000, 380)], fill=(95, 60, 50))
    d.rectangle((820, 470, 880, 580), fill=(70, 45, 35))
    for x in (745, 905):
        d.rectangle((x, 420, x + 50, 465), fill=(235, 235, 190))
    for x in range(80, 640, 110):
        d.rectangle((x + 18, 520, x + 32, 600), fill=(90, 65, 45))
        d.ellipse((x - 20, 440, x + 70, 540), fill=(50, 110, 60))
    d.text((60, 640), "A red house, six trees and two mountains", font=font("segoeui.ttf", 26), fill=(255, 255, 255))
    save(im.filter(ImageFilter.GaussianBlur(0.6)), "picture", quality=75)


def results(args):
    home = Path(args.home)
    home.mkdir(parents=True, exist_ok=True)
    settings = {"inference": {"modelDir": args.models}} if args.models else {}
    done = subprocess.run([args.worker, "--prepare-models", "--home", str(home), "--make-check-results"] + ([args.only] if args.only else []),
                          input=json.dumps(settings).encode(), stdout=subprocess.PIPE, creationflags=0x08000000, check=True)
    rows = json.loads(done.stdout)
    if args.only:
        kept = json.loads((OUT / "results.json").read_text(encoding="utf-8"))
        at = next((i for i, r in enumerate(kept) if r["model"] == args.only), len(kept))
        others = [r for r in kept if r["model"] != args.only]
        rows = others[:at] + rows + others[at:]
    text = "[\n" + ",\n".join(json.dumps(r, ensure_ascii=False, separators=(",", ":")) for r in rows) + "\n]\n"
    (OUT / "results.json").write_text(text, encoding="utf-8", newline="\n")
    for r in rows:
        print(r["model"], r.get("variant", "-"), r["modelHash"], r.get("precision", "-"))


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="what", required=True)
    sub.add_parser("pages")
    r = sub.add_parser("results")
    r.add_argument("--worker", required=True)
    r.add_argument("--home", required=True)
    r.add_argument("--models")
    r.add_argument("--only", choices=["ocr", "embedder", "nsfw", "ner"])
    args = p.parse_args()
    if args.what == "pages":
        OUT.mkdir(exist_ok=True)
        for draw in (mixed, table, dark, picture, shapes):
            draw()
    else:
        results(args)


if __name__ == "__main__":
    main()
