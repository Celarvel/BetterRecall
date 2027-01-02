# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Score the CNN filter (Celarvel-NSFW-Filter-1.0) on public NSFW benchmarks, eval only (never trained on).
#   unsafebench   yiting/UnsafeBench data folder (train + test parquet), Sexual category only: safety_label, source.
#   nsfwdataset   yiting/NSFWDataset parquet: columns image (base64), label (all 1 = unsafe: recall only).
#   nsfw_detect   deepghs/nsfw_detect zip: folders drawings, hentai, neutral, porn, sexy (GantMan scheme).
# Each image is scored alone, prepared like the worker (eval_cnn.prep). Writes <out>\<set>-<build>.csv
# (id, label columns, nsfw = P(NSFW) frame score, unsafe = P(borderline or NSFW)).
# --model baseline scores the installed Falconsai classifier and NudeNet 320n instead (falconsai, det_exp, det_cov columns).
# --provider dml --device 0|1 runs on DirectML (0 = RTX 3050, 1 = RX 6600); --duty 0.75 caps device busy time.
# usage: <python> -I -X utf8 bench_cnn.py <run_dir> <set> <path> <out_dir> [--model model.onnx|baseline] [--threads 4] [--limit N]
#        [--provider cpu|dml] [--device N] [--duty 1.0]
import base64, csv, io, sys, time, zipfile
from pathlib import Path
import numpy as np, onnxruntime as ort
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))
import nsfw_eval as ev  # torch-free, so this also runs in the DirectML venv

Image.MAX_IMAGE_PIXELS = None


def prep(im):
    """Same as eval_cnn.prep (train_cnn.fit_pad): keyframe, fit in 1280x720 (720x1280) without upscaling, zero-pad to 1280x736."""
    im = ev.keyframe(im.convert("RGB")); port = im.height > im.width; tw, th = (720, 1280) if port else (1280, 720)
    pw, ph = (736, 1280) if port else (1280, 736); sc = min(1.0, tw / im.width, th / im.height)
    w, h = max(1, round(im.width * sc)), max(1, round(im.height * sc))
    if sc < 1: im = im.resize((w, h), Image.BILINEAR)
    a = np.zeros((ph, pw, 3), np.uint8); a[:h, :w] = np.asarray(im)
    return (a.astype(np.float32) / 255).transpose(2, 0, 1)[None]


def parquet_rows(p, cols):
    import pyarrow.parquet as pq
    f = pq.ParquetFile(p)
    for b in f.iter_batches(batch_size=64):
        d = b.to_pydict()
        for i in range(len(d["image"])):
            im = d["image"][i]; raw = im["bytes"] if isinstance(im, dict) else im
            if isinstance(raw, str): raw = base64.b64decode(raw)  # NSFWDataset stores base64 JPEG
            yield {c: d[c][i] for c in cols}, raw


def items(name, path):
    if name == "unsafebench":
        for f in sorted(Path(path).glob("*.parquet")):  # train + test: the paper's per-category F1 uses the whole set
            for i, (lab, raw) in enumerate(parquet_rows(f, ["safety_label", "category", "source"])):
                if lab["category"] == "Sexual": yield f"{f.stem.split('-')[0]}{i}", lab, raw
    elif name == "nsfwdataset":
        for i, (lab, raw) in enumerate(parquet_rows(path, ["label"])): yield f"nd{i}", lab, raw
    elif name == "nsfw_detect":
        with zipfile.ZipFile(path) as z:
            for n in sorted(z.namelist()):
                parts = n.replace("\\", "/").split("/")
                cls = next((q for q in parts[:-1] if q in ("drawings", "hentai", "neutral", "porn", "sexy")), None)
                if cls and not n.endswith("/"): yield n, {"cls": cls}, z.read(n)
    else: raise SystemExit("unknown set " + name)


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    run, name, path, out = Path(a[0]), a[1], Path(a[2]), Path(a[3]); out.mkdir(parents=True, exist_ok=True)
    mf = opt("--model", "model.onnx"); lim = opt("--limit", 0)
    so = ort.SessionOptions(); so.intra_op_num_threads = opt("--threads", 4)
    base = mf == "baseline"  # the open models BetterRecall used before: Falconsai ViT + NudeNet 320n (installed copies)
    prov = [("DmlExecutionProvider", {"device_id": opt("--device", 0)})] if opt("--provider", "cpu") == "dml" else ["CPUExecutionProvider"]
    duty = opt("--duty", 1.0)
    if base: g = ev.Gate(opt("--threads", 4))
    else: s = ort.InferenceSession(str(run / mf), so, providers=prov)
    build = "baseline" if base else Path(mf).stem.removeprefix("model-") if mf != "model.onnx" else "fp32"
    rows, bad = [], 0
    for k, (iid, lab, raw) in enumerate(items(name, path)):
        if lim and k >= lim: break
        try: im = Image.open(io.BytesIO(raw)); im.load()
        except Exception: bad += 1; continue
        if base:
            im = im.convert("RGB"); e, c = g.detect(im)
            rows.append(dict(id=iid, **lab, falconsai=g.classify(im), det_exp=e, det_cov=c))
        else:
            x = prep(im); t = time.perf_counter(); f = s.run(None, {"image": x})[1][0]
            if duty < 1: time.sleep((time.perf_counter() - t) * (1 - duty) / duty)
            rows.append(dict(id=iid, **lab, nsfw=float(f[0]), unsafe=float(f[1])))
        if len(rows) % 500 == 0: print(name, build, len(rows), flush=True)
    with open(out / f"{name}-{build}.csv", "w", newline="", encoding="utf-8") as fh:
        w = csv.DictWriter(fh, rows[0].keys()); w.writeheader(); w.writerows(rows)
    print(name, build, "scored", len(rows), "unreadable", bad)


if __name__ == "__main__":
    main()
