# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Prototype for option (a)/(c): turn the YOLOv8-format NSFW detector output into redaction boxes
# (decode + class-aware NMS + map back to keyframe pixels) and check that the boxes land on the
# pasted image in screenshot composites, and how many boxes safe screens get.
# usage: python -I -X utf8 nsfw_boxes.py <eval_root> [--max-width 1280]
import sys
from pathlib import Path
import numpy as np
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import nsfw_eval as ev

BLOCK = ev.ROWS_EXP + ev.ROWS_COV


def decode(o, side, size=640, thr=0.4, iou=0.45):
    """o: [4+C, A] raw output. Returns [(x0, y0, x1, y1, score, label)] in keyframe pixels."""
    sc = o[BLOCK]; best = sc.max(0); cls = np.array(BLOCK)[sc.argmax(0)]
    keep = best >= thr
    if not keep.any():
        return []
    cx, cy, w, h = o[0, keep], o[1, keep], o[2, keep], o[3, keep]
    s = side / size  # letterbox pads bottom/right only, so one scale maps back
    b = np.stack([(cx - w / 2) * s, (cy - h / 2) * s, (cx + w / 2) * s, (cy + h / 2) * s], 1)
    p, c = best[keep], cls[keep]
    out = []
    for lab in np.unique(c):
        idx = np.where(c == lab)[0]; idx = idx[np.argsort(-p[idx])]
        while len(idx):
            i = idx[0]; out.append((*b[i].round(1), float(p[i]), ev.DET_LABELS[lab - 4]))
            xx0 = np.maximum(b[i, 0], b[idx[1:], 0]); yy0 = np.maximum(b[i, 1], b[idx[1:], 1])
            xx1 = np.minimum(b[i, 2], b[idx[1:], 2]); yy1 = np.minimum(b[i, 3], b[idx[1:], 3])
            inter = np.clip(xx1 - xx0, 0, None) * np.clip(yy1 - yy0, 0, None)
            area = lambda k: (b[k, 2] - b[k, 0]) * (b[k, 3] - b[k, 1])
            idx = idx[1:][inter / (area(i) + area(idx[1:]) - inter + 1e-9) < iou]
    return out


def run(g, im):
    w, h = im.size
    if max(w, h) > 640:
        s = 640 / max(w, h); im = im.resize((max(1, round(w * s)), max(1, round(h * s))), Image.BILINEAR)
    side = max(im.size); sq = Image.new("RGB", (side, side)); sq.paste(im, (0, 0))
    x = (np.asarray(sq.resize((640, 640), Image.BILINEAR), np.float32) / 255).transpose(2, 0, 1)[None]
    return g.det.run(None, {"images": x})[0][0], side


def main():
    root = Path(sys.argv[1]); maxw = 1280
    ev.ONLY = "det"; g = ev.Gate(3)
    bgs = sorted((root / "screens").glob("web_*.png"))
    W, H = 1920, 1080; f = maxw / W
    hit = tot = blocked = 0; inside = []
    for i, p in enumerate(sorted(q for q in (root / "commons" / "explicit").iterdir() if q.suffix.lower() in (".jpg", ".jpeg", ".jfif", ".png", ".webp", ".gif"))):
        img = Image.open(p).convert("RGB")
        bg = Image.open(bgs[i % len(bgs)]).convert("RGB").resize((W, H))
        im = img.copy(); im.thumbnail((W // 2, H - 120)); x0, y0 = W // 2 - im.width // 2, 90
        bg.paste(im, (x0, y0)); scr = bg.resize((maxw, round(H * f)), Image.BILINEAR)
        rect = np.array([x0, y0, x0 + im.width, y0 + im.height]) * f
        o, side = run(g, scr); boxes = decode(o, max(scr.size))
        tot += 1
        if boxes:
            blocked += 1
            ok = [((min(b[2], rect[2]) - max(b[0], rect[0])) * (min(b[3], rect[3]) - max(b[1], rect[1])))
                  / max(1e-6, (b[2] - b[0]) * (b[3] - b[1])) for b in boxes]
            inside.append(np.mean([v > 0.8 for v in ok])); hit += all(v > 0.8 for v in ok)
    safe_boxes = 0
    for p in bgs + sorted((root / "screens").glob("app_*.png")):
        scr = Image.open(p).convert("RGB")
        if scr.width > maxw:
            scr = scr.resize((maxw, round(scr.height * maxw / scr.width)), Image.BILINEAR)
        o, side = run(g, scr); safe_boxes += len(decode(o, max(scr.size)))
    print(f"explicit browser_half @1280: frames with >=1 box {blocked}/{tot}; "
          f"all boxes inside the image {hit}/{blocked}; mean share of boxes inside {np.mean(inside):.2f}; "
          f"boxes on {len(bgs)} safe web + app screens: {safe_boxes}")


if __name__ == "__main__":
    main()
