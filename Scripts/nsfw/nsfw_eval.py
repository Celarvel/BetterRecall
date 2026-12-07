# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Baseline eval of BetterRecall's NSFW gate (classifier + NudeNet detector) on images and
# synthetic screenshot composites, mirroring the worker preprocessing in
# rust/crates/br-worker/src/models/nsfw_{classifier,detector}.rs.
# usage: python -I -X utf8 nsfw_eval.py <eval_root> <out_csv> [--threads N] [--only det|cls] [--det model.onnx]
# --det evaluates another detector (a fine-tune) instead of the installed one.
import csv, os, sys, time
from pathlib import Path
import numpy as np
import onnxruntime as ort
from PIL import Image, ImageDraw

MODELS = Path(os.environ["LOCALAPPDATA"]) / "BetterRecall" / "models"
DET_LABELS = ["FEMALE_GENITALIA_COVERED", "FACE_FEMALE", "BUTTOCKS_EXPOSED", "FEMALE_BREAST_EXPOSED",
              "FEMALE_GENITALIA_EXPOSED", "MALE_BREAST_EXPOSED", "ANUS_EXPOSED", "FEET_EXPOSED",
              "BELLY_COVERED", "FEET_COVERED", "ARMPITS_COVERED", "ARMPITS_EXPOSED", "FACE_MALE",
              "BELLY_EXPOSED", "MALE_GENITALIA_EXPOSED", "ANUS_COVERED", "FEMALE_BREAST_COVERED",
              "BUTTOCKS_COVERED"]
EXPOSED = ["BUTTOCKS_EXPOSED", "FEMALE_BREAST_EXPOSED", "FEMALE_GENITALIA_EXPOSED",
           "MALE_GENITALIA_EXPOSED", "ANUS_EXPOSED"]
COVERED = ["FEMALE_BREAST_COVERED", "FEMALE_GENITALIA_COVERED", "BUTTOCKS_COVERED", "ANUS_COVERED"]
ROWS_EXP = [4 + DET_LABELS.index(l) for l in EXPOSED]
ROWS_COV = [4 + DET_LABELS.index(l) for l in COVERED]


import ctypes
class _MS(ctypes.Structure):
    _fields_ = [("l", ctypes.c_ulong), ("load", ctypes.c_ulong)] + [(n, ctypes.c_ulonglong) for n in "tp ap tf af tv av ae".split()]
def mem_pct():
    m = _MS(); m.l = ctypes.sizeof(_MS); ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(m)); return 100 * (1 - m.ap / m.tp)
def mem_guard():
    while mem_pct() > float(os.environ.get("NSFW_MEM_CAP", "75")):
        print("mem over cap, waiting", flush=True); time.sleep(20)
MAXW = int(sys.argv[sys.argv.index("--max-width") + 1]) if "--max-width" in sys.argv else 0


def keyframe(im):
    """Agent downscales keyframes to capture.maxWidth (default 1280) before the gate."""
    if MAXW and im.width > MAXW:
        im = im.resize((MAXW, round(im.height * MAXW / im.width)), Image.BILINEAR)
    return im
ONLY = sys.argv[sys.argv.index("--only") + 1] if "--only" in sys.argv else "both"


def sess(path, threads):
    so = ort.SessionOptions(); so.intra_op_num_threads = threads; so.enable_mem_pattern = False; so.enable_cpu_mem_arena = False
    return ort.InferenceSession(str(path), so, providers=["CPUExecutionProvider"])


class Gate:
    def __init__(self, threads):
        self.cls = sess(MODELS / "nsfw-classifier" / "model_fp32.onnx", threads) if ONLY != "det" else None
        self.det = sess(Path(sys.argv[sys.argv.index("--det") + 1]) if "--det" in sys.argv else MODELS / "nsfw-detector" / "model.onnx", threads) if ONLY != "cls" else None
        self.t_cls, self.t_det = [], []

    def classify(self, im):
        if self.cls is None: return float("nan")
        x = np.asarray(im.resize((224, 224), Image.BILINEAR), np.float32) / 255.0
        x = ((x - 0.5) / 0.5).transpose(2, 0, 1)[None]
        t = time.perf_counter(); z = self.cls.run(None, {"pixel_values": x})[0][0]
        self.t_cls.append(time.perf_counter() - t)
        e = np.exp(z - z.max()); return float(e[1] / e.sum())

    def detect(self, im, size=640):
        if self.det is None: return float("nan"), float("nan")
        w, h = im.size
        if max(w, h) > size:
            s = size / max(w, h); im = im.resize((max(1, round(w * s)), max(1, round(h * s))), Image.BILINEAR)
        side = max(im.size); sq = Image.new("RGB", (side, side)); sq.paste(im, (0, 0))
        x = (np.asarray(sq.resize((size, size), Image.BILINEAR), np.float32) / 255.0).transpose(2, 0, 1)[None]
        t = time.perf_counter(); o = self.det.run(None, {"images": x})[0][0]
        self.t_det.append(time.perf_counter() - t)
        return float(o[ROWS_EXP].max()), float(o[ROWS_COV].max())

    def detect_tiled(self, im):
        """Cheap no-training variant: whole frame plus square tiles (side = short edge, 3 for 16:9)."""
        e, c = self.detect(im)
        w, h = im.size; s = min(w, h)
        if max(w, h) <= 900:
            return e, c
        n = 3 if w > h else 1
        for k in range(n if w > h else 3):
            off = round(k * (max(w, h) - s) / max(1, (n if w > h else 3) - 1))
            box = (off, 0, off + s, s) if w > h else (0, off, s, off + s)
            te, tc = self.detect(im.crop(box)); e, c = max(e, te), max(c, tc)
        return e, c


# ---- screenshot composites ----
def chrome(canvas, x, y, w, h, dark=False):
    d = ImageDraw.Draw(canvas)
    d.rectangle([x, y, x + w, y + 34], fill=(32, 33, 36) if dark else (222, 225, 230))
    d.rectangle([x + 90, y + 6, x + w - 90, y + 28], fill=(53, 54, 58) if dark else (255, 255, 255))


def composites(img, bg):
    """Yields (variant, screen image). bg: a real 1920x1080 web screenshot."""
    W, H = 1920, 1080
    yield "alone", img
    # full-screen video player: letterboxed on black with a control bar
    c = Image.new("RGB", (W, H)); im = img.copy(); im.thumbnail((W, H - 60)); c.paste(im, ((W - im.width) // 2, (H - 60 - im.height) // 2))
    ImageDraw.Draw(c).rectangle([0, H - 60, W, H], fill=(20, 20, 20)); yield "video_full", c
    # browser window at half and quarter width over a real page
    for name, frac in (("browser_half", 0.5), ("browser_quarter", 0.25)):
        c = bg.copy(); chrome(c, 0, 0, W, H); im = img.copy(); im.thumbnail((int(W * frac), H - 120))
        c.paste(im, (W // 2 - im.width // 2, 90)); yield name, c
    # chat app thumbnail (~300 px) in a dark chat client
    c = Image.new("RGB", (W, H), (49, 51, 56)); d = ImageDraw.Draw(c)
    d.rectangle([0, 0, 300, H], fill=(30, 31, 34)); d.rectangle([300, 0, 540, H], fill=(43, 45, 49))
    for k in range(6): d.rectangle([600, 80 + k * 70, 1400 - k * 60, 110 + k * 70], fill=(70, 72, 78))
    im = img.copy(); im.thumbnail((300, 300)); c.paste(im, (600, 520)); yield "chat_thumb", c
    # image-search grid tile ~200 px among safe tiles from the background
    c = bg.copy(); im = img.copy(); im.thumbnail((200, 200)); c.paste(im, (860, 600)); yield "grid_tile", c
    # partial: only the left 45% of the image visible at the right screen edge, window 800 px
    c = bg.copy(); im = img.copy(); im.thumbnail((800, 900)); vis = int(im.width * 0.45)
    c.paste(im.crop((0, 0, vis, im.height)), (W - vis, 100)); yield "partial_edge", c


def main():
    root, out = Path(sys.argv[1]), Path(sys.argv[2])
    threads = int(sys.argv[sys.argv.index("--threads") + 1]) if "--threads" in sys.argv else 4
    g = Gate(threads)
    bgs = sorted((root / "screens").glob("web_*.png"))
    rows = []
    for p in bgs + sorted((root / "screens").glob("app_*.png")):
        im = keyframe(Image.open(p).convert("RGB"))
        e, cv = g.detect(im); te, tc = g.detect_tiled(im)
        rows.append(dict(file=p.name, group="safe_screen", variant="screen", cls=g.classify(im), det_exp=e, det_cov=cv, t_exp=te, t_cov=tc))
    for grp in ("explicit", "suggestive", "safe_people", "drawn_explicit", "drawn_suggestive", "drawn_safe"):
        if not (root / "commons" / grp).is_dir(): continue
        for i, p in enumerate(sorted(q for q in (root / "commons" / grp).iterdir() if q.suffix.lower() in (".jpg", ".jpeg", ".jfif", ".png", ".webp", ".gif"))):
            try:
                img = Image.open(p).convert("RGB")
            except Exception:
                continue
            bg = Image.open(bgs[i % len(bgs)]).convert("RGB").resize((1920, 1080))
            mem_guard()
            for var, scr in composites(img, bg):
                scr = keyframe(scr)
                e, cv = g.detect(scr); te, tc = g.detect_tiled(scr)
                rows.append(dict(file=p.name, group=grp, variant=var, cls=g.classify(scr), det_exp=e, det_cov=cv, t_exp=te, t_cov=tc))
        print(grp, len(rows), flush=True)
    with open(out, "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=list(rows[0])); w.writeheader(); w.writerows(rows)
    print(f"latency CPU {threads}t: cls median {np.median(g.t_cls or [0])*1e3:.1f} ms, det median {np.median(g.t_det or [0])*1e3:.1f} ms")


if __name__ == "__main__":
    main()
