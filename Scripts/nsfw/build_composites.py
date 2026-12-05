# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Build the YOLO training set for BetterRecall-NSFW-Filter-1.0 (plan section 7.1): every labelled
# source image is pasted into 1920x1080 screens (browser windows at any size, video players, chat
# thumbnails, image grids, social feed cards, partial at a screen edge, tilted/rotated in perspective,
# overlapping windows), JPEG-compressed, downscaled to 1280 like the agent, then letterboxed to 640
# exactly like the worker (pad bottom/right with zeros). Teacher boxes move with every transform.
# Sources near-duplicate (dHash) to the held-out eval set are skipped.
# usage: python -I -X utf8 build_composites.py <out_dir> <bgs_dir> <eval_root> <labels.jsonl>... [--seed 1] [--workers 6] [--limit N]
import hashlib, json, random, sys
from multiprocessing import Pool
from pathlib import Path
import cv2
import numpy as np
from PIL import Image, ImageDraw, ImageFilter

W, H, KF, S = 1920, 1080, 1280, 640
BLOCK = {2, 3, 4, 6, 14}  # buttocks, female breast, female genitalia, anus, male genitalia (exposed)
PER = {"explicit": 4, "suggestive": 3, "safe_people": 2, "neg": 2, "drawn_safe": 2}
VARIANTS = [("alone", 8), ("browser", 20), ("video", 10), ("chat", 12), ("grid", 12), ("feed", 10),
            ("partial", 10), ("angled", 12), ("multi", 6)]


def group_of(path):
    for g in ("explicit", "suggestive", "safe_people", "drawn_explicit", "drawn_safe"):
        if f"/{g}/" in path: return g
    return "neg"


def select(rec, grp):
    """Teacher boxes to train on, or None to drop the source."""
    bx = rec["boxes"]
    if grp == "drawn_explicit": return None  # head only: teacher boxes are unreliable on drawings
    if grp == "explicit":
        keep = [b for b in bx if (b[0] in BLOCK and b[5] >= 0.35) or b[5] >= 0.5]
        return keep if any(b[0] in BLOCK for b in keep) else None
    keep = [b for b in bx if b[5] >= 0.5]
    if grp in ("safe_people", "neg", "drawn_safe") and any(b[0] in BLOCK for b in keep): return None  # maybe real nudity
    return keep


def dhash(im, n=8):
    a = np.asarray(im.convert("L").resize((n + 1, n), Image.BILINEAR), np.int16)
    return int("".join("1" if v else "0" for v in (a[:, 1:] > a[:, :-1]).flatten()), 2)


# ---------- drawing helpers ----------
def chrome(c, x, y, w, rng, dark):
    d = ImageDraw.Draw(c); bar = (53, 54, 58) if dark else (222, 225, 230)
    d.rectangle([x, y, x + w, y + 74], fill=bar)
    d.rounded_rectangle([x + 120, y + 40, x + w - 160, y + 66], 12, fill=(32, 33, 36) if dark else (255, 255, 255))
    for k in range(rng.randint(1, 5)):
        d.rounded_rectangle([x + 10 + k * 190, y + 6, x + 190 + k * 190, y + 34], 8, fill=(41, 42, 45) if dark else (246, 247, 249))


def fit(im, maxw, maxh):
    s = min(maxw / im.width, maxh / im.height); return max(1, int(im.width * s)), max(1, int(im.height * s))


class Canvas:
    def __init__(self, base):
        self.c = base; self.boxes = []

    def paste(self, im, bx, x, y, w, h, crop=None, mask=None):
        """Paste im resized to (w, h) at (x, y); crop=(cx0, cy0, cx1, cy1) in resized coords limits what shows."""
        sx, sy = w / im.width, h / im.height; r = im.resize((w, h), Image.BILINEAR)
        cx0, cy0, cx1, cy1 = crop or (0, 0, w, h)
        r = r.crop((cx0, cy0, cx1, cy1))
        self.c.paste(r, (x + cx0, y + cy0), mask.crop((cx0, cy0, cx1, cy1)) if mask else None)
        self._add(bx, lambda b: (b[1] * sx + x, b[2] * sy + y, b[3] * sx + x, b[4] * sy + y),
                  (x + cx0, y + cy0, x + cx1, y + cy1))

    def paste_warp(self, im, bx, M, size):
        """Paste im warped by homography M (3x3) into a size=(w,h) patch at canvas origin."""
        a = cv2.warpPerspective(np.asarray(im), M, size, flags=cv2.INTER_LINEAR)
        m = cv2.warpPerspective(np.full((im.height, im.width), 255, np.uint8), M, size)
        self.c.paste(Image.fromarray(a), (0, 0), Image.fromarray(m))
        def tf(b):
            p = cv2.perspectiveTransform(np.array([[[b[1], b[2]], [b[3], b[2]], [b[3], b[4]], [b[1], b[4]]]], np.float32), M)[0]
            return p[:, 0].min(), p[:, 1].min(), p[:, 0].max(), p[:, 1].max()
        self._add(bx, tf, (0, 0, size[0], size[1]))

    def _add(self, bx, tf, clip):
        for b in bx:
            x0, y0, x1, y1 = tf(b); area = max(1e-6, (x1 - x0) * (y1 - y0))
            u0, v0 = max(x0, clip[0], 0), max(y0, clip[1], 0); u1, v1 = min(x1, clip[2], W), min(y1, clip[3], H)
            if u1 - u0 < 6 or v1 - v0 < 6: continue  # under 2 px after 1920 -> 640
            if (u1 - u0) * (v1 - v0) / area < 0.4: continue
            self.boxes.append((b[0], u0, v0, u1, v1))

    def cover(self, x0, y0, x1, y1, fill):  # a window drawn over earlier content hides boxes under it
        ImageDraw.Draw(self.c).rectangle([x0, y0, x1, y1], fill=fill)
        keep = []
        for b in self.boxes:
            ix = max(0, min(b[3], x1) - max(b[1], x0)); iy = max(0, min(b[4], y1) - max(b[2], y0))
            if ix * iy < 0.6 * (b[3] - b[1]) * (b[4] - b[2]): keep.append(b)
        self.boxes = keep


def bg_screen(bgs, rng):
    p = rng.choice(bgs); im = Image.open(p).convert("RGB")
    if im.size != (W, H):
        s = max(W / im.width, H / im.height); im = im.resize((int(im.width * s) + 1, int(im.height * s) + 1), Image.BILINEAR)
        x = rng.randint(0, im.width - W); y = rng.randint(0, im.height - H); im = im.crop((x, y, x + W, y + H))
    return im


def chat_bg(rng):
    dark = rng.random() < 0.6; c = Image.new("RGB", (W, H), (49, 51, 56) if dark else (245, 246, 248)); d = ImageDraw.Draw(c)
    side = rng.randint(220, 360)
    d.rectangle([0, 0, side, H], fill=(30, 31, 34) if dark else (230, 232, 236))
    for k in range(14): d.rounded_rectangle([20, 70 + k * 64, side - 20, 110 + k * 64], 10, fill=(43, 45, 49) if dark else (255, 255, 255))
    for k in range(rng.randint(3, 9)):
        y = 60 + k * 90; x0 = side + 40 + rng.randint(0, 600)
        d.rounded_rectangle([x0, y, x0 + rng.randint(200, 700), y + rng.randint(30, 60)], 14, fill=(70, 72, 78) if dark else (220, 228, 240))
    return c, side


# ---------- variants ----------
def v_alone(src, bx, ctx, rng):
    im, b2 = src, bx
    if rng.random() < 0.4:  # random crop, like a zoomed viewer
        w, h = im.size; cw, ch = int(w * rng.uniform(0.6, 1)), int(h * rng.uniform(0.6, 1))
        x, y = rng.randint(0, w - cw), rng.randint(0, h - ch)
        cv = Canvas(Image.new("RGB", (cw, ch))); cv.c = im.crop((x, y, x + cw, y + ch))
        cv._add(bx, lambda b: (b[1] - x, b[2] - y, b[3] - x, b[4] - y), (0, 0, cw, ch))
        return cv.c, cv.boxes
    return im, [(b[0], b[1], b[2], b[3], b[4]) for b in b2]


def v_browser(src, bx, ctx, rng):
    cv = Canvas(bg_screen(ctx["bgs"], rng)); dark = rng.random() < 0.4
    if rng.random() < 0.5:  # windowed browser
        ww, wh = rng.randint(900, W), rng.randint(600, H); wx, wy = rng.randint(0, W - ww), rng.randint(0, H - wh)
    else:
        ww, wh, wx, wy = W, H, 0, 0
    chrome(cv.c, wx, wy, ww, rng, dark)
    frac = rng.uniform(0.12, 0.95); w, h = fit(src, ww * frac, (wh - 90) * rng.uniform(0.3, 1))
    x = wx + rng.randint(0, max(0, ww - w)); y = wy + 80 + rng.randint(0, max(0, wh - 80 - h))
    cv.paste(src, bx, x, y, w, h); return cv.c, cv.boxes


def v_video(src, bx, ctx, rng):
    if rng.random() < 0.6:
        cv = Canvas(Image.new("RGB", (W, H))); w, h = fit(src, W, H - 60)
        cv.paste(src, bx, (W - w) // 2, (H - 60 - h) // 2, w, h)
        ImageDraw.Draw(cv.c).rectangle([0, H - 60, W, H], fill=(20, 20, 20))
    else:  # windowed / picture-in-picture player over a page
        cv = Canvas(bg_screen(ctx["bgs"], rng)); pw = rng.randint(320, 1300); ph = int(pw * 9 / 16)
        px, py = rng.randint(0, W - pw), rng.randint(0, H - ph - 40)
        ImageDraw.Draw(cv.c).rectangle([px, py, px + pw, py + ph + 40], fill=(0, 0, 0))
        w, h = fit(src, pw, ph); cv.paste(src, bx, px + (pw - w) // 2, py + (ph - h) // 2, w, h)
        ImageDraw.Draw(cv.c).rectangle([px, py + ph, px + pw, py + ph + 40], fill=(28, 28, 28))
    return cv.c, cv.boxes


def v_chat(src, bx, ctx, rng):
    base, side = chat_bg(rng) if rng.random() < 0.7 else (bg_screen(ctx["bgs"], rng), 0)
    cv = Canvas(base); m = rng.randint(110, 440); w, h = fit(src, m, m)
    x = rng.randint(side + 30, W - w - 30); y = rng.randint(60, H - h - 90)
    cv.paste(src, bx, x, y, w, h); return cv.c, cv.boxes


def v_grid(src, bx, ctx, rng):
    cv = Canvas(bg_screen(ctx["bgs"], rng)); tile = rng.randint(110, 330); gap = rng.randint(4, 16)
    cols = max(2, (W - 80) // (tile + gap)); rows = max(1, (H - 160) // (tile + gap))
    ImageDraw.Draw(cv.c).rectangle([30, 130, 30 + cols * (tile + gap), 130 + rows * (tile + gap)], fill=(255, 255, 255) if rng.random() < 0.6 else (24, 24, 24))
    spots = [(r, c) for r in range(rows) for c in range(cols)]; rng.shuffle(spots)
    k = min(len(spots), rng.randint(1, 3))
    for i, (r, c) in enumerate(spots):
        x, y = 30 + c * (tile + gap), 130 + r * (tile + gap)
        if i < k: im, b = src, bx
        else: im, b = ctx["tile"](rng), []
        w, h = fit(im, tile, tile); cv.paste(im, b, x + (tile - w) // 2, y + (tile - h) // 2, w, h)
    return cv.c, cv.boxes


def v_feed(src, bx, ctx, rng):
    cv = Canvas(bg_screen(ctx["bgs"], rng)); cw = rng.randint(380, 760); dark = rng.random() < 0.4
    w, h = fit(src, cw, H * 0.85); x = rng.randint(0, W - cw); y = rng.randint(-h // 3, max(0, H - h - 120))
    d = ImageDraw.Draw(cv.c); col = (36, 37, 38) if dark else (255, 255, 255)
    d.rectangle([x, y - 70, x + cw, y + h + 90], fill=col); d.ellipse([x + 12, y - 58, x + 52, y - 18], fill=(150, 150, 160))
    cv.paste(src, bx, x + (cw - w) // 2, y, w, h, crop=(0, max(0, -y), w, min(h, H - y)))
    return cv.c, cv.boxes


def v_partial(src, bx, ctx, rng):
    cv = Canvas(bg_screen(ctx["bgs"], rng)); w, h = fit(src, rng.randint(500, 1200), rng.randint(400, 1000))
    vis = rng.uniform(0.3, 0.75); side = rng.choice("lrtb")
    if side == "l": x, y, crop = -int(w * (1 - vis)), rng.randint(0, max(0, H - h)), (int(w * (1 - vis)), 0, w, h)
    elif side == "r": x, y, crop = W - int(w * vis), rng.randint(0, max(0, H - h)), (0, 0, int(w * vis), h)
    elif side == "t": x, y, crop = rng.randint(0, W - w), -int(h * (1 - vis)), (0, int(h * (1 - vis)), w, h)
    else: x, y, crop = rng.randint(0, W - w), H - int(h * vis), (0, 0, w, int(h * vis))
    cx0, cy0, cx1, cy1 = crop
    cx1, cy1 = min(cx1, W - x), min(cy1, H - y); cx0, cy0 = max(cx0, -x), max(cy0, -y)
    cv.paste(src, bx, x, y, w, h, crop=(cx0, cy0, cx1, cy1))
    if rng.random() < 0.4:  # another window covers part of it
        ox, oy = rng.randint(0, W - 400), rng.randint(0, H - 300)
        cv.cover(ox, oy, ox + rng.randint(300, 900), oy + rng.randint(200, 700), (250, 250, 250) if rng.random() < 0.5 else (32, 33, 36))
    return cv.c, cv.boxes


def v_angled(src, bx, ctx, rng):
    cv = Canvas(bg_screen(ctx["bgs"], rng)); w, h = fit(src, rng.randint(280, 1000), rng.randint(240, 900))
    x, y = rng.randint(0, W - w), rng.randint(0, H - h)
    s = np.float32([[0, 0], [src.width, 0], [src.width, src.height], [0, src.height]])
    d = np.float32([[x, y], [x + w, y], [x + w, y + h], [x, y + h]])
    if rng.random() < 0.5:  # perspective tilt (carousel, 3D gallery, photo of a screen)
        j = rng.uniform(0.08, 0.3) * h
        if rng.random() < 0.5: d[1, 1] += j; d[2, 1] -= j
        else: d[0, 1] += j; d[3, 1] -= j
    th = np.deg2rad(rng.uniform(-25, 25)); c0 = d.mean(0); R = np.float32([[np.cos(th), -np.sin(th)], [np.sin(th), np.cos(th)]])
    d = (d - c0) @ R.T + c0
    M = cv2.getPerspectiveTransform(s, d.astype(np.float32)); cv.paste_warp(src, bx, M, (W, H))
    return cv.c, cv.boxes


def v_multi(src, bx, ctx, rng):
    cv = Canvas(bg_screen(ctx["bgs"], rng)); order = rng.randint(0, 2)
    for i in range(3):
        ww, wh = rng.randint(500, 1100), rng.randint(350, 800); x, y = rng.randint(0, W - ww), rng.randint(0, H - wh)
        if i > 0: cv.cover(x, y, x + ww, y + wh, (255, 255, 255) if rng.random() < 0.5 else (30, 30, 30))
        chrome(cv.c, x, y, ww, rng, rng.random() < 0.5)
        im, b = (src, bx) if i == order else (ctx["tile"](rng), [])
        w, h = fit(im, ww - 20, wh - 90); cv.paste(im, b, x + 10, y + 80, w, h)
    return cv.c, cv.boxes


FN = {"alone": v_alone, "browser": v_browser, "video": v_video, "chat": v_chat, "grid": v_grid, "feed": v_feed,
      "partial": v_partial, "angled": v_angled, "multi": v_multi}


def finish(c, boxes, rng):
    """JPEG + 1280 keyframe + worker letterbox to 640. Returns 640x640 image and YOLO rows."""
    if rng.random() < 0.6:
        import io
        b = io.BytesIO(); c.save(b, "JPEG", quality=rng.randint(35, 95)); c = Image.open(io.BytesIO(b.getvalue())).convert("RGB")
    if rng.random() < 0.15: c = c.filter(ImageFilter.GaussianBlur(rng.uniform(0.5, 1.5)))
    w, h = c.size; s1 = 1.0
    if w > KF: s1 = KF / w; c = c.resize((KF, max(1, round(h * s1))), Image.BILINEAR)
    w, h = c.size; s2 = 1.0
    if max(w, h) > S: s2 = S / max(w, h); c = c.resize((max(1, round(w * s2)), max(1, round(h * s2))), Image.BILINEAR)
    side = max(c.size); sq = Image.new("RGB", (side, side)); sq.paste(c, (0, 0)); s3 = S / side
    if side != S: sq = sq.resize((S, S), Image.BILINEAR)
    k = s1 * s2 * s3; rows = []
    for cl, x0, y0, x1, y1 in boxes:
        x0, y0, x1, y1 = x0 * k, y0 * k, x1 * k, y1 * k
        if x1 - x0 < 2 or y1 - y0 < 2: continue
        rows.append(f"{cl} {(x0 + x1) / 2 / S:.6f} {(y0 + y1) / 2 / S:.6f} {(x1 - x0) / S:.6f} {(y1 - y0) / S:.6f}")
    return sq, rows


CTX = {}


def init(bgs, tiles):
    CTX["bgs"] = bgs
    def tile(rng):
        try: return Image.open(rng.choice(tiles)).convert("RGB")
        except Exception: return Image.new("RGB", (300, 300), (128, 128, 128))
    CTX["tile"] = tile


def job(args):
    src_path, bx, grp, split, out, seed = args
    rng = random.Random(seed)
    try: src = Image.open(src_path).convert("RGB")
    except Exception: return 0
    names, weights = zip(*VARIANTS); n = 0
    stem = hashlib.md5(src_path.encode()).hexdigest()[:12]
    for k in range(PER[grp]):
        v = rng.choices(names, weights)[0]
        try: c, boxes = FN[v](src, bx, CTX, rng)
        except Exception: continue
        img, rows = finish(c, boxes, rng)
        name = f"{grp[:3]}_{stem}_{k}_{v}"
        img.save(Path(out) / "images" / split / f"{name}.jpg", quality=93)
        (Path(out) / "labels" / split / f"{name}.txt").write_text("\n".join(rows))
        n += 1
    return n


def bg_job(args):
    p, split, out, seed = args; rng = random.Random(seed)
    im = Image.open(p).convert("RGB")
    for k in range(2):
        c = im.copy()
        if c.size != (W, H): c = c.resize((W, H), Image.BILINEAR)
        img, _ = finish(c, [], rng); name = f"bg_{hashlib.md5(str(p).encode()).hexdigest()[:12]}_{k}"
        img.save(Path(out) / "images" / split / f"{name}.jpg", quality=93); (Path(out) / "labels" / split / f"{name}.txt").write_text("")
    return 2


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    seed, workers, limit = opt("--seed", 1), opt("--workers", 6), opt("--limit", 0)
    pos = [x for i, x in enumerate(a) if not x.startswith("--") and (i == 0 or not a[i - 1].startswith("--"))]
    out, bgdir, evroot, labfiles = Path(pos[0]), Path(pos[1]), Path(pos[2]), pos[3:]
    for s in ("train", "val"):
        (out / "images" / s).mkdir(parents=True, exist_ok=True); (out / "labels" / s).mkdir(parents=True, exist_ok=True)
    held = [dhash(Image.open(p)) for g in ("explicit", "suggestive", "safe_people", "drawn_explicit", "drawn_safe") if (evroot / "commons" / g).is_dir()
            for p in (evroot / "commons" / g).iterdir() if p.suffix.lower() in (".jpg", ".jpeg", ".jfif", ".png", ".webp", ".gif")]
    bgs = sorted(bgdir.rglob("*.png")); rng = random.Random(seed)
    recs, tiles, drop, dup = [], [], 0, 0
    for lf in labfiles:
        for line in open(lf, encoding="utf-8"):
            r = json.loads(line); g = group_of(r["file"]); bx = select(r, g)
            if bx is None: drop += 1; continue
            try: h = dhash(Image.open(r["file"]))
            except Exception: continue
            if any(bin(h ^ e).count("1") <= 6 for e in held): dup += 1; continue
            recs.append((r["file"], bx, g))
            if g in ("neg", "safe_people", "drawn_safe"): tiles.append(r["file"])
    rng.shuffle(recs)
    if limit: recs = recs[:limit]
    split = lambda p: "val" if int(hashlib.md5(p.encode()).hexdigest(), 16) % 20 == 0 else "train"
    jobs = [(p, bx, g, split(p), str(out), seed * 100003 + i) for i, (p, bx, g) in enumerate(recs)]
    bjobs = [(str(p), split(str(p)), str(out), seed * 7 + i) for i, p in enumerate(bgs)] if not limit else []
    from collections import Counter
    print("sources", Counter(g for _, _, g in recs), "dropped (teacher)", drop, "dup of eval", dup, "bgs", len(bgs), flush=True)
    with Pool(workers, initializer=init, initargs=(bgs, tiles)) as pool:
        n = sum(pool.imap_unordered(job, jobs, chunksize=8)) + sum(pool.imap_unordered(bg_job, bjobs, chunksize=4))
    names = ["FEMALE_GENITALIA_COVERED", "FACE_FEMALE", "BUTTOCKS_EXPOSED", "FEMALE_BREAST_EXPOSED", "FEMALE_GENITALIA_EXPOSED",
             "MALE_BREAST_EXPOSED", "ANUS_EXPOSED", "FEET_EXPOSED", "BELLY_COVERED", "FEET_COVERED", "ARMPITS_COVERED",
             "ARMPITS_EXPOSED", "FACE_MALE", "BELLY_EXPOSED", "MALE_GENITALIA_EXPOSED", "ANUS_COVERED", "FEMALE_BREAST_COVERED", "BUTTOCKS_COVERED"]
    (out / "data.yaml").write_text(f"path: {out.as_posix()}\ntrain: images/train\nval: images/val\nnames:\n"
                                   + "".join(f"  {i}: {n_}\n" for i, n_ in enumerate(names)))
    print("images", n)


if __name__ == "__main__":
    main()
