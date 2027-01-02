# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# CNN filter 1.1 data pass over the safe training sources (docs\Models\NSFW).
#   score: each safe source alone, prepared like the worker, through the 1.0 CNN, Falconsai and NudeNet 320n on one
#     DirectML device -> <out>\scores-<k>.csv (group, path, nsfw, unsafe, falconsai, det_exp). --shard k/n splits the list.
#   --nsfw: score the new 1.1 NSFW photo sources instead (nsfw_sources: explicit/suggestive under commons, openverse,
#     commons_video, museum that the 1.0 teacher labels do not list), for the label review page qa_v11.py.
#   pick:  broad and openimages_hard sources (hardoi) that Falconsai (>= 0.5) or NudeNet (exposed >= 0.4) flag move to <folder>\_flagged
#     (possible nudity: no label, not trained on); safe sources the CNN blocks (unsafe >= --hard 0.8 or nsfw >= --hard-nsfw 0.7, the 1.0 card operating point)
#     and neither open model flags go to <data>\hard.json as [group, path] for train_cnn.py --v11.
# usage: <venv-dml python> -I -X utf8 mine_hard.py score <data> <run_dir> <out> --device 0|1 [--shard 0/2] [--duty 1.0] [--nsfw]
#        <venv-dml python> -I -X utf8 mine_hard.py pick <data> <out> [--hard 0.8] [--hard-nsfw 0.7] [--dry]
import csv, json, shutil, sys, time
from pathlib import Path
import numpy as np, onnxruntime as ort
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))
import nsfw_eval as ev
from bench_cnn import prep

SAFE = {"safe_people": ["train", "commons", "openverse"], "drawn_safe": ["train", "commons", "openverse", "danbooru"]}
EXT = (".jpg", ".jpeg", ".jfif", ".png", ".webp", ".gif")


def safe_sources(data):
    out = []
    for g, bases in SAFE.items():
        for b in bases:
            d = data / b / g
            if d.is_dir(): out += [(g, p) for p in sorted(d.iterdir()) if p.suffix.lower() in EXT]
    for g, d in (("neg", data / "openimages" / "img"), ("broad", data / "openimages_broad" / "img"),
                 ("hardoi", data / "openimages_hard" / "img"), ("hardcommons", data / "hardneg_commons" / "hard")):
        if d.is_dir(): out += [(g, p) for p in sorted(d.iterdir()) if p.suffix.lower() in EXT]
    return out


def nsfw_sources(data):
    """1.1 explicit/suggestive photos not reviewed for 1.0 (absent from labels_commons/labels_openverse.jsonl)."""
    old = set()
    for f in ("labels_commons.jsonl", "labels_openverse.jsonl"):
        if (data / f).is_file(): old |= {json.loads(l)["file"].replace("\\", "/") for l in open(data / f, encoding="utf-8")}
    out = []
    for b in ("commons", "openverse", "commons_video", "museum"):
        for g in ("explicit", "suggestive"):
            d = data / b / g
            if d.is_dir(): out += [(g, p) for p in sorted(d.iterdir()) if p.suffix.lower() in EXT and str(p).replace("\\", "/") not in old]
    return out


def score(a, opt):
    data, run, out = Path(a[1]), Path(a[2]), Path(a[3]); out.mkdir(parents=True, exist_ok=True)
    k, n = map(int, opt("--shard", "0/1").split("/")); dev = opt("--device", "0"); duty = float(opt("--duty", "1.0"))
    ort.set_default_logger_severity(3); prov = [("DmlExecutionProvider", {"device_id": int(dev)})]
    cnn = ort.InferenceSession(str(run / "model.onnx"), providers=prov)
    ev.ONLY = "both"; g = ev.Gate(2)
    g.cls = ort.InferenceSession(str(ev.MODELS / "nsfw-classifier" / "model_fp32.onnx"), providers=prov)
    g.det = ort.InferenceSession(str(ev.MODELS / "nsfw-detector" / "model.onnx"), providers=prov)
    src = (nsfw_sources if "--nsfw" in a else safe_sources)(data)[k::n]; path = out / f"scores-{k}.csv"
    done = {r["path"] for r in csv.DictReader(open(path, encoding="utf-8"))} if path.exists() else set()
    f = open(path, "a", newline="", encoding="utf-8"); w = csv.DictWriter(f, ["group", "path", "nsfw", "unsafe", "falconsai", "det_exp"])
    if not done: w.writeheader()
    m = 0
    for grp, p in src:
        sp = str(p).replace("\\", "/")
        if sp in done: continue
        try: im = Image.open(p); im.load(); im = im.convert("RGB")
        except Exception: continue
        t = time.perf_counter()
        fr = cnn.run(None, {"image": prep(im)})[1][0]; e, _ = g.detect(im); fc = g.classify(im)
        if duty < 1: time.sleep((time.perf_counter() - t) * (1 - duty) / duty)
        w.writerow(dict(group=grp, path=sp, nsfw=f"{fr[0]:.4f}", unsafe=f"{fr[1]:.4f}", falconsai=f"{fc:.4f}", det_exp=f"{e:.4f}")); m += 1
        if m % 1000 == 0: f.flush(); print("scored", len(done) + m, "of", len(src), flush=True)
    f.close(); print("done", len(done) + m, "of", len(src))


def pick(a, opt):
    data, out = Path(a[1]), Path(a[2]); th, tn = float(opt("--hard", "0.8")), float(opt("--hard-nsfw", "0.7")); dry = "--dry" in a
    rows = list({r["path"]: r for p in sorted(out.glob("scores-*.csv")) for r in csv.DictReader(open(p, encoding="utf-8"))}.values())
    flag = lambda r: float(r["falconsai"]) >= 0.5 or float(r["det_exp"]) >= 0.4
    blocked = lambda r: float(r["unsafe"]) >= th or float(r["nsfw"]) >= tn
    moved = [r for r in rows if r["group"] in ("broad", "hardoi") and flag(r)]  # Commons statues are safe whatever they score
    hard = [[r["group"], r["path"]] for r in rows if blocked(r) and not flag(r) and not r["group"].startswith("hard")]
    stats = {}
    for r in rows:
        s = stats.setdefault(r["group"], [0, 0, 0]); s[0] += 1; s[1] += blocked(r); s[2] += flag(r)
    for gname, (n, b, fl) in stats.items(): print(f"{gname}: {n} scored, CNN 1.0 blocks {b} ({100 * b / n:.1f}%), open models flag {fl}")
    print("broad moved to _flagged:", len(moved), "| hard negatives:", len(hard))
    if dry: return
    for r in moved:
        p = Path(r["path"]); fd = p.parent.parent / "_flagged"; fd.mkdir(exist_ok=True)
        if p.exists(): shutil.move(str(p), str(fd / p.name))
    (data / "hard.json").write_text(json.dumps(hard))


def main():
    a = sys.argv[1:]; opt = lambda k, d: a[a.index(k) + 1] if k in a else d
    {"score": score, "pick": pick}[a[0]](a, opt)


if __name__ == "__main__":
    main()
