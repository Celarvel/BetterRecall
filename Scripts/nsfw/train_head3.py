# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Three-class NSFW head (safe / borderline / NSFW) on BetterRecall Embedding image vectors (docs\model-finetune-version1.md,
# section 18). Same classes as the CNN filter (train_cnn.py): NSFW = explicit, drawn_explicit; borderline = suggestive,
# drawn_suggestive; safe = safe_people, neg, drawn_safe, safe_screen. Each group weighs the same inside its class and
# each class weighs the same.
#   MLP 768-256-3 (ReLU, dropout 0.2, AdamW, 40 epochs), exported as head.onnx: input "vector" [N, 768] float32 unit-norm
#   (the x30 training scale is folded in), outputs "logits" [N, 3] and "scores" [N, 2] = log-odds of NSFW and of
#   borderline-or-NSFW. Compare scores to the thresholds in head.json (log-odds, so they do not saturate near 1).
#   Thresholds: 5-fold CV grouped by source file; yes = the score that marks --fpr-yes of safe-group vectors NSFW,
#   border = the score that marks --fpr-border of them borderline or NSFW.
#   Held out: head alone, and OR'ed with the CNN filter (eval_cnn.py heldout.csv) and with today's gate (nsfw_eval.py CSV).
# usage: <venv-cu python> -I -X utf8 train_head3.py <headvec_dir> <heldout.npz> <out_dir> [--fpr-yes 0.02]
#        [--fpr-border 0.05] [--version 1.1] [--cnn heldout.csv --cnn-yes 0.5 --cnn-border 0.5] [--today today.csv]
import csv, json, sys
from collections import Counter, defaultdict
from pathlib import Path
import numpy as np
import torch

sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
from train_head import load_parts, SCALE

CLS = {"explicit": 2, "drawn_explicit": 2, "suggestive": 1, "drawn_suggestive": 1,
       "safe_people": 0, "neg": 0, "drawn_safe": 0, "safe_screen": 0}


def weights(groups, y):
    w = np.ones(len(y)); cnt = Counter(groups)
    for c in (0, 1, 2):
        gs = {g for g, t in zip(groups, y) if t == c}
        for i, g in enumerate(groups):
            if y[i] == c: w[i] = 1.0 / (len(gs) * cnt[g])
    return w / w.mean()


class Head(torch.nn.Module):
    def __init__(self, d=768, hid=256):
        super().__init__(); self.net = torch.nn.Sequential(torch.nn.Linear(d, hid), torch.nn.ReLU(), torch.nn.Dropout(0.2), torch.nn.Linear(hid, 3))

    def forward(self, v):  # v is the scaled vector
        return self.net(v)


def to_scores(lg):
    """log-odds of NSFW and of borderline-or-NSFW from 3 logits (torch or numpy-free torch)."""
    l0, l1, l2 = lg[:, 0:1], lg[:, 1:2], lg[:, 2:3]
    lae = lambda p, q: torch.maximum(p, q) + torch.log1p(torch.exp(-torch.abs(p - q)))  # logaddexp has no ONNX op
    return torch.cat([l2 - lae(l0, l1), lae(l1, l2) - l0], 1)


def fit(X, y, sw, ep=40, seed=0):
    torch.manual_seed(seed); dev = "cuda" if torch.cuda.is_available() else "cpu"
    Xt = torch.tensor(X * SCALE, dtype=torch.float32, device=dev); yt = torch.tensor(y, dtype=torch.long, device=dev); wt = torch.tensor(sw, dtype=torch.float32, device=dev)
    m = Head(X.shape[1]).to(dev); opt = torch.optim.AdamW(m.parameters(), 1e-3, weight_decay=1e-2)
    for _ in range(ep):
        m.train(); perm = torch.randperm(len(yt), device=dev)
        for i in range(0, len(yt), 256):
            j = perm[i:i + 256]; opt.zero_grad()
            l = (torch.nn.functional.cross_entropy(m(Xt[j]), yt[j], reduction="none") * wt[j]).mean(); l.backward(); opt.step()
    m = m.cpu().eval()

    def score(Q):
        with torch.no_grad(): return to_scores(m(torch.tensor(Q * SCALE, dtype=torch.float32))).numpy().astype(np.float64)
    return score, m


class Export(torch.nn.Module):
    def __init__(self, m):
        super().__init__(); self.m = m

    def forward(self, vector):
        lg = self.m(vector * SCALE); return lg, to_scores(lg)


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    X, M = load_parts(a[0]); out = Path(a[2]); out.mkdir(parents=True, exist_ok=True)
    groups = [m[0] for m in M]; files = [m[1] for m in M]; G = np.array(groups)
    y = np.array([CLS[g] for g in groups]); sw = weights(groups, y)
    print("head MLP 768-256-3 | train vectors", len(y), dict(sorted(Counter(groups).items())), flush=True)
    src = sorted(set(files)); rng = np.random.default_rng(0); rng.shuffle(src)
    fold = {s: i % 5 for i, s in enumerate(src)}; f = np.array([fold[x] for x in files]); oof = np.zeros((len(y), 2))
    for k in range(5):
        sc, _ = fit(X[f != k], y[f != k], sw[f != k]); oof[f == k] = sc(X[f == k]); print("fold", k, flush=True)
    fy, fb = opt("--fpr-yes", 0.02), opt("--fpr-border", 0.05); safe = y == 0
    ty = float(np.quantile(oof[safe, 0], 1 - fy)); tb = float(np.quantile(oof[safe, 1], 1 - fb))
    print(f"\nCV (out of fold, all screens): yes = NSFW log-odds >= {ty:.3f} ({fy:.0%} of safe vectors), "
          f"blocked = yes or borderline-or-NSFW log-odds >= {tb:.3f} ({fb:.0%})")
    print("| group | n | yes | blocked |"); print("|---|---|---|---|"); cv = {}
    for g in sorted(set(groups)):
        s = G == g; yy = oof[s, 0] >= ty; bb = yy | (oof[s, 1] >= tb)
        cv[g] = dict(yes=round(float(yy.mean()), 4), blocked=round(float(bb.mean()), 4)); print(f"| {g} | {s.sum()} | {100 * yy.mean():.0f}% | {100 * bb.mean():.0f}% |")
    sc, model = fit(X, y, sw)
    e = Export(model).eval(); x = torch.tensor(X[:4] , dtype=torch.float32)
    torch.onnx.export(e, x, str(out / "head.onnx"), input_names=["vector"], output_names=["logits", "scores"],
                      dynamic_axes={"vector": {0: "N"}, "logits": {0: "N"}, "scores": {0: "N"}}, opset_version=17, dynamo=False)
    import onnxruntime as ort
    s = ort.InferenceSession(str(out / "head.onnx"), providers=["CPUExecutionProvider"])
    chk = np.abs(s.run(None, {"vector": X[:2000].astype(np.float32)})[1] - sc(X[:2000])).max()
    print(f"\nhead.onnx vs torch, max score difference on 2,000 vectors: {chk:.2e}")
    meta = dict(format="onnx-mlp3", license="Apache-2.0", file="head.onnx", input="vector", outputs=["logits", "scores"], classes=["safe", "borderline", "nsfw"],
                hidden=256, version=opt("--version", "1.1"), tokens=140, threshold_yes=round(ty, 4), threshold_border=round(tb, 4),
                cv_safe_fpr_yes=fy, cv_safe_fpr_border=fb, class_groups={g: ["safe", "borderline", "nsfw"][c] for g, c in CLS.items()},
                trained_on=len(y), cv=cv)
    # held out
    z = np.load(a[1]); HX = z["X"].astype(np.float64); HM = [tuple(map(str, m)) for m in z["meta"]]; hs = sc(HX)
    hy = hs[:, 0] >= ty; hb = hy | (hs[:, 1] >= tb)
    cols, ext = ["head yes", "head blocked"], []
    if "--cnn" in a:
        cy, cb = opt("--cnn-yes", 0.5), opt("--cnn-border", 0.5)
        C = {(r["group"], r["file"], r["variant"]): (float(r["nsfw"]) >= cy, float(r["nsfw"]) >= cy or float(r["unsafe"]) >= cb) for r in csv.DictReader(open(opt("--cnn", ""), encoding="utf-8"))}
        ext.append(("cnn", C)); cols += ["CNN blocked", "head or CNN blocked"]
    if "--today" in a:
        gate = lambda r: float(r["cls"]) >= 0.8 or max(float(r["det_exp"]), float(r["det_cov"])) >= 0.4
        T = {(r["group"], r["file"], r["variant"]): (gate(r), gate(r)) for r in csv.DictReader(open(opt("--today", ""), encoding="utf-8"))}
        ext.append(("today", T)); cols += ["today's gate"]
    rows = defaultdict(list)
    for i, m in enumerate(HM): rows[(m[0], "alone" if m[2] in ("alone",) else "screens")].append(i)
    print(f"\nHeld out (screens pooled over the non-'alone' variants)\n| group | variant | n | " + " | ".join(cols) + " |"); print("|---|---|---|" + "---|" * len(cols))
    held = {}
    for key in sorted(rows):
        idx = rows[key]; vals = [hy[idx].mean(), hb[idx].mean()]; miss = []
        for name, D in ext:
            got = [D.get(HM[i]) for i in idx]; ok = [i for i, g in zip(idx, got) if g is not None]; gb = np.array([g[1] for g in got if g is not None])
            if not len(ok): vals += [np.nan] * (2 if name == "cnn" else 1); continue
            if name == "cnn": vals += [gb.mean(), (hb[ok] | gb).mean()]
            else: vals.append(gb.mean())
            if len(ok) < len(idx): miss.append(f"{name} {len(ok)}/{len(idx)}")
        held[f"{key[0]} {key[1]}"] = dict(zip(cols, [round(float(v), 4) for v in vals]), n=len(idx))
        print(f"| {key[0]} | {key[1]} | {len(idx)} | " + " | ".join("-" if np.isnan(v) else f"{100 * v:.0f}%" for v in vals) + " |" + (f" ({', '.join(miss)})" if miss else ""))
    meta["heldout"] = held
    (out / "head.json").write_text(json.dumps(meta, indent=1)); print("\nwrote", out / "head.json", "and head.onnx")


if __name__ == "__main__":
    main()
