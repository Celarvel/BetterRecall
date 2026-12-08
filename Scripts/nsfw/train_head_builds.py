# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Per-precision NSFW heads for BetterRecall-Embedding-1.1 (docs\model-finetune-version1.md, section 18). Same MLP,
# classes and group weighting as train_head3.py, but trained on vectors from all three token budgets (70, 140, 280) of
# one Embedding build, each budget weighing the same, with thresholds and calibration per budget.
#   Build fp32 (shared by fp16): <headvec> (fp32 140) + vec11/train_fp32_70 + vec11/train_fp32_280.
#   Build int8: vec11/train_int8_{70,140,280}; --with-fp32 adds the fp32 vectors too.
#   Calibration: per budget and per output, a Platt slope a (class-balanced logistic fit on out-of-fold scores) and the
#   threshold t that marks --fpr-yes / --fpr-border of safe vectors. The worker turns a score s into
#   p = sigmoid(a * (s - t) + logit(0.8)), so p >= 0.8 (the default privacy.nsfwThreshold) is the tuned operating point
#   and moving the setting moves along the calibrated curve. head.json carries the sensitivity table (CV and held-out
#   rates at settings 0.5 to 0.95) and block_borderline (default true: block when p_border >= setting too).
#   Held out: each budget's heldout_<build>_<tokens>.npz, head alone and OR'ed with the CNN filter (--cnn CSV).
# usage: <venv-cu python> -I -X utf8 train_head_builds.py <build fp32|int8> <headvec_dir> <vec11_dir> <out_dir>
#        [--fpr-yes 0.02] [--fpr-border 0.05] [--with-fp32] [--cnn heldout.csv --cnn-yes 0.7 --cnn-border 0.8]
import csv, json, math, sys
from collections import Counter, defaultdict
from pathlib import Path
import numpy as np
import torch

sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
from train_head import load_parts
from train_head3 import CLS, Export, fit, weights

TOK = (70, 140, 280)
SETTINGS = (0.5, 0.6, 0.7, 0.8, 0.85, 0.9, 0.95)
L08 = math.log(0.8 / 0.2)


def sources(build, headvec, vec, with_fp32):
    fp32 = [(70, vec / "train_fp32_70"), (140, Path(headvec)), (280, vec / "train_fp32_280")]
    if build == "fp32": return fp32
    i8 = [(t, vec / f"train_int8_{t}") for t in TOK]
    return i8 + ([(t, d) for t, d in fp32] if with_fp32 else [])


def platt(s, pos, w):
    """slope a of sigmoid(a*s + b), class-balanced, by L-BFGS on the weighted log loss (float64, stable softplus)."""
    ww = w * np.where(pos, 0.5 / w[pos].sum(), 0.5 / w[~pos].sum())
    S, Y, Wt = (torch.tensor(v, dtype=torch.float64) for v in (s, pos.astype(float), ww))
    ab = torch.tensor([1.0, 0.0], dtype=torch.float64, requires_grad=True)
    opt = torch.optim.LBFGS([ab], lr=0.5, max_iter=200, line_search_fn="strong_wolfe")

    def loss():
        opt.zero_grad(); z = ab[0] * S + ab[1]
        l = (Wt * (torch.nn.functional.softplus(z) - Y * z)).sum(); l.backward(); return l
    opt.step(loss)
    return float(ab[0].detach())


def prob(s, a, t): return 1 / (1 + np.exp(-(a * (s - t) + L08)))


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    build, headvec, vec, out = a[0], a[1], Path(a[2]), Path(a[3]); out.mkdir(parents=True, exist_ok=True)
    Xs, G, F, T, W, PR, counts = [], [], [], [], [], [], {}
    srcs = sources(build, headvec, vec, "--with-fp32" in a)
    for tok, d in srcs:
        X, M = load_parts(d); g = [m[0] for m in M]; y = np.array([CLS[x] for x in g])
        Xs.append(X); G += g; F += [m[1] for m in M]; T += [tok] * len(g); PR += ["int8" if "int8" in d.name else "fp32"] * len(g); W.append(weights(g, y) / len(g)); counts[f"{tok}:{d.name}"] = len(g)
    X = np.concatenate(Xs); G = np.array(G); T = np.array(T); PR = np.array(PR); y = np.array([CLS[g] for g in G])
    sw = np.concatenate(W); sw = sw / sw.mean()  # each source set (budget, precision) weighs the same
    print(f"build {build} | train vectors {len(y)} |", counts, flush=True)
    src = sorted(set(F)); rng = np.random.default_rng(0); rng.shuffle(src)
    fold = {s: i % 5 for i, s in enumerate(src)}; f = np.array([fold[x] for x in F]); oof = np.zeros((len(y), 2))
    for k in range(5):
        sc, _ = fit(X[f != k], y[f != k], sw[f != k]); oof[f == k] = sc(X[f == k]); print("fold", k, flush=True)
    np.savez(out / "oof.npz", oof=oof, y=y, T=T, PR=PR, G=G, sw=sw)  # recalibrate without retraining
    fy, fb = opt("--fpr-yes", 0.02), opt("--fpr-border", 0.05); cal, cv = {}, {}
    for tok in TOK:
        s = (T == tok) & (PR == build); safe = s & (y == 0)  # calibrate on this build's own vectors
        ty = float(np.quantile(oof[safe, 0], 1 - fy)); tb = float(np.quantile(oof[safe, 1], 1 - fb))
        ay = platt(oof[s, 0], y[s] == 2, sw[s]); ab = platt(oof[s, 1], y[s] >= 1, sw[s])
        cal[str(tok)] = dict(yes=dict(t=round(ty, 4), a=round(ay, 4)), border=dict(t=round(tb, 4), a=round(ab, 4)))
        py, pb = prob(oof[:, 0], ay, ty), prob(oof[:, 1], ab, tb); cv[str(tok)] = {}
        for st in SETTINGS:
            yy = py >= st; bb = yy | (pb >= st)
            cv[str(tok)][str(st)] = {g: dict(yes=round(float(yy[s & (G == g)].mean()), 4), blocked=round(float(bb[s & (G == g)].mean()), 4)) for g in sorted(set(G[s]))}
        print(f"\nCV {tok} tokens: t_yes {ty:.3f} a {ay:.3f}, t_border {tb:.3f} a {ab:.3f}\n| group | n | yes | blocked |\n|---|---|---|---|")
        for g, r in cv[str(tok)]["0.8"].items(): print(f"| {g} | {(s & (G == g)).sum()} | {100 * r['yes']:.0f}% | {100 * r['blocked']:.0f}% |")
    sc, model = fit(X, y, sw)
    torch.onnx.export(Export(model).eval(), torch.tensor(X[:4], dtype=torch.float32), str(out / "head.onnx"), input_names=["vector"],
                      output_names=["logits", "scores"], dynamic_axes={"vector": {0: "N"}, "logits": {0: "N"}, "scores": {0: "N"}}, opset_version=17, dynamo=False)
    import onnxruntime as ort
    sess = ort.InferenceSession(str(out / "head.onnx"), providers=["CPUExecutionProvider"])
    chk = np.abs(sess.run(None, {"vector": X[:2000].astype(np.float32)})[1] - sc(X[:2000])).max(); print(f"\nhead.onnx vs torch, max score difference: {chk:.2e}")
    C = None
    if "--cnn" in a:
        cy, cb = opt("--cnn-yes", 0.7), opt("--cnn-border", 0.8)
        C = {(r["group"], r["file"], r["variant"]): float(r["nsfw"]) >= cy or float(r["unsafe"]) >= cb for r in csv.DictReader(open(opt("--cnn", ""), encoding="utf-8"))}
    held = {}
    for tok in TOK:
        hp = vec / f"heldout_{build}_{tok}.npz"
        z = np.load(hp); HX = z["X"].astype(np.float64); HM = [tuple(map(str, m)) for m in z["meta"]]; hs = sc(HX); c = cal[str(tok)]
        py, pb = prob(hs[:, 0], c["yes"]["a"], c["yes"]["t"]), prob(hs[:, 1], c["border"]["a"], c["border"]["t"])
        rows = defaultdict(list)
        for i, m in enumerate(HM): rows[(m[0], "alone" if m[2] == "alone" else "screens")].append(i)
        held[str(tok)] = {}
        for st in SETTINGS:
            yy = py >= st; bb = yy | (pb >= st); held[str(tok)][str(st)] = {}
            for key in sorted(rows):
                idx = rows[key]; r = dict(n=len(idx), yes=round(float(yy[idx].mean()), 4), blocked=round(float(bb[idx].mean()), 4))
                if C is not None:
                    got = [(i, C.get(HM[i])) for i in idx]; got = [(i, v) for i, v in got if v is not None]
                    if got: r["with_cnn"] = round(float(np.mean([bb[i] or v for i, v in got])), 4); r["cnn"] = round(float(np.mean([v for _, v in got])), 4)
                held[str(tok)][str(st)][f"{key[0]} {key[1]}"] = r
        print(f"\nHeld out {tok} tokens at setting 0.8\n| group | variant | n | yes | blocked | CNN | head or CNN |\n|---|---|---|---|---|---|---|")
        for k, r in held[str(tok)]["0.8"].items():
            g, v = k.split(" "); fmt = lambda x: "-" if x is None else f"{100 * x:.0f}%"
            print(f"| {g} | {v} | {r['n']} | {fmt(r['yes'])} | {fmt(r['blocked'])} | {fmt(r.get('cnn'))} | {fmt(r.get('with_cnn'))} |")
    meta = dict(format="onnx-mlp3", license="Apache-2.0", file="head.onnx", input="vector", outputs=["logits", "scores"],
                classes=["safe", "borderline", "nsfw"], hidden=256, version="1.1", build=build,
                builds=["fp32", "fp16"] if build == "fp32" else ["int8"],
                scores="log-odds of NSFW and of borderline-or-NSFW",
                probability="p = sigmoid(a * (score - t) + logit(0.8)), per token budget and output; block when p_yes >= privacy.nsfwThreshold, or when block_borderline and p_border >= privacy.nsfwThreshold",
                default_setting=0.8, block_borderline=True, calibration=cal,
                cv_safe_fpr_yes=fy, cv_safe_fpr_border=fb, class_groups={g: ["safe", "borderline", "nsfw"][c] for g, c in CLS.items()},
                trained_on=counts, sensitivity_cv=cv, sensitivity_heldout=held)
    (out / "head.json").write_text(json.dumps(meta, indent=1)); print("\nwrote", out / "head.json", "and head.onnx")


if __name__ == "__main__":
    main()
