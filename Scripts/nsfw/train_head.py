# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Train the NSFW head (section 7.2 of docs\model-finetune-version1.md, section 18) on BetterRecall image
# vectors from embed_train.py. Positives (policy B, decision D1): explicit, suggestive, drawn_explicit.
# Each group gets the same total weight inside its class, so the 5,579 drawn files do not drown the photos.
# Threshold: 5-fold CV on the training vectors (grouped by source file); the logit that blocks at most
# --fpr of all safe-group vectors. Thresholds are logits (sigmoid saturates at 1.000 for these heads).
# Then scores the held-out vectors (embed_vectors.py) alone and with the detector CSVs (nsfw_eval.py,
# exposed labels at 0.4).
#   linear (default, numpy): head.json {"tokens", "weights" [768], "bias", "threshold_logit"};
#     logit = weights . v + bias on the unit-norm image vector.
#   --mlp (torch + onnx, venv-cu): MLP 768-256-1 (ReLU, dropout 0.2, AdamW, 40 epochs) exported as head.onnx
#     (input "vector" [N, 768] float32 unit-norm, output "logit" [N, 1]; the x30 input scale is folded in)
#     plus head.json {"format": "onnx-mlp", "file", "tokens", "threshold_logit", ...}.
# usage: python -I -X utf8 train_head.py <headvec_dir> <heldout.npz> <out_dir> [--mlp] [--fpr 0.02]
#        [--version 1.0] [--det name=csv ...]
import csv, json, sys
from collections import Counter, defaultdict
from pathlib import Path
import numpy as np

POS = {"explicit", "suggestive", "drawn_explicit"}
SAFE = {"safe_people", "drawn_safe", "neg", "safe_screen"}
SCALE = 30  # unit-norm components are about 0.036; x30 brings them near 1 for the optimiser


def load_parts(d):
    X, M = [], []
    for f in sorted(Path(d).glob("part_*.npz")):
        z = np.load(f); X.append(z["X"]); M += [tuple(m) for m in z["meta"]]
    return np.concatenate(X).astype(np.float64), M


def weights(groups, y):
    w = np.ones(len(y)); cnt = Counter(groups)
    for cls in (0, 1):
        gs = {g for g, t in zip(groups, y) if t == cls}
        for i, g in enumerate(groups):
            if y[i] == cls: w[i] = 1.0 / (len(gs) * cnt[g])
    return w / w.mean()


def fit(X, y, sw, l2=1e-4, it=1500, lr=2.0):
    """Linear head. Returns a logit function and its parameters (centring and scale folded in)."""
    mu = X.mean(0); Z = (X - mu) * SCALE; w = np.zeros(X.shape[1]); b = 0.0
    for _ in range(it):
        p = 1 / (1 + np.exp(-(Z @ w + b))); g = sw * (p - y)
        w -= lr * (Z.T @ g / len(y) + l2 * w); b -= lr * g.mean()
    W, B = SCALE * w, b - SCALE * w @ mu
    return (lambda Q: Q @ W + B), (W, B)


def fit_mlp(X, y, sw, hid=256, ep=40, seed=0):
    """MLP head. Returns a logit function and the torch module (input already scaled inside the function)."""
    import torch
    torch.manual_seed(seed)
    Xt = torch.tensor(X * SCALE, dtype=torch.float32); yt = torch.tensor(y, dtype=torch.float32); wt = torch.tensor(sw, dtype=torch.float32)
    m = torch.nn.Sequential(torch.nn.Linear(X.shape[1], hid), torch.nn.ReLU(), torch.nn.Dropout(0.2), torch.nn.Linear(hid, 1))
    opt = torch.optim.AdamW(m.parameters(), 1e-3, weight_decay=1e-2)
    for _ in range(ep):
        perm = torch.randperm(len(yt))
        for i in range(0, len(yt), 256):
            j = perm[i:i + 256]; opt.zero_grad()
            l = (torch.nn.functional.binary_cross_entropy_with_logits(m(Xt[j]).squeeze(1), yt[j], reduction="none") * wt[j]).mean()
            l.backward(); opt.step()
    m.eval()

    def logit(Q):
        with torch.no_grad(): return m(torch.tensor(Q * SCALE, dtype=torch.float32)).squeeze(1).numpy().astype(np.float64)
    return logit, m


def export_onnx(m, path):
    """Gemm-Relu-Gemm graph; x30 folded into the first layer. Dropout is identity at inference."""
    import onnx
    from onnx import TensorProto, helper, numpy_helper
    W1 = m[0].weight.detach().numpy() * SCALE; b1 = m[0].bias.detach().numpy()
    W2 = m[3].weight.detach().numpy(); b2 = m[3].bias.detach().numpy()
    inits = [numpy_helper.from_array(a.astype(np.float32), n) for a, n in ((W1, "W1"), (b1, "b1"), (W2, "W2"), (b2, "b2"))]
    nodes = [helper.make_node("Gemm", ["vector", "W1", "b1"], ["h"], transB=1), helper.make_node("Relu", ["h"], ["r"]),
             helper.make_node("Gemm", ["r", "W2", "b2"], ["logit"], transB=1)]
    g = helper.make_graph(nodes, "nsfw_head", [helper.make_tensor_value_info("vector", TensorProto.FLOAT, ["N", W1.shape[1]])],
                          [helper.make_tensor_value_info("logit", TensorProto.FLOAT, ["N", 1])], inits)
    model = helper.make_model(g, opset_imports=[helper.make_opsetid("", 13)], producer_name="BetterRecall train_head.py")
    model.ir_version = 8; onnx.checker.check_model(model); onnx.save(model, str(path))


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    X, M = load_parts(a[0]); out = Path(a[2]); out.mkdir(parents=True, exist_ok=True); mlp = "--mlp" in a
    groups = [m[0] for m in M]; files = [m[1] for m in M]; G = np.array(groups)
    y = np.array([1.0 if g in POS else 0.0 for g in groups]); sw = weights(groups, y)
    trainer = (lambda Xa, ya, wa: fit_mlp(Xa, ya, wa)) if mlp else (lambda Xa, ya, wa: fit(Xa, ya, wa))
    print("head", "MLP 768-256-1" if mlp else "linear", "| train vectors", len(y), dict(sorted(Counter(groups).items())), flush=True)
    # 5-fold CV grouped by source file -> out-of-fold logits
    src = sorted(set(files)); rng = np.random.default_rng(0); rng.shuffle(src)
    fold = {s: i % 5 for i, s in enumerate(src)}; f = np.array([fold[x] for x in files]); oof = np.zeros(len(y))
    for k in range(5):
        lg, _ = trainer(X[f != k], y[f != k], sw[f != k]); oof[f == k] = lg(X[f == k]); print("fold", k, flush=True)
    fpr = opt("--fpr", 0.02); safe = ~np.isin(G, list(POS))
    thr = float(np.quantile(oof[safe], 1 - fpr))
    print(f"\nCV (out of fold, all screens), threshold logit {thr:.3f} = {fpr:.0%} of safe-group vectors")
    print("| group | n | blocked |"); print("|---|---|---|")
    cv = {}
    for g in sorted(set(groups)):
        cv[g] = float(np.mean(oof[G == g] >= thr)); print(f"| {g} | {np.sum(G == g)} | {100 * cv[g]:.0f}% |")
    lg, model = trainer(X, y, sw)
    meta = dict(version=opt("--version", "1.0"), tokens=140, threshold_logit=round(thr, 4), threshold=round(float(1 / (1 + np.exp(-thr))), 6),
                cv_safe_fpr=fpr, positives=sorted(POS), trained_on=len(y), cv_blocked={g: round(v, 4) for g, v in cv.items()})
    if mlp:
        export_onnx(model, out / "head.onnx")
        import onnxruntime as ort
        s = ort.InferenceSession(str(out / "head.onnx"), providers=["CPUExecutionProvider"])
        chk = np.abs(s.run(None, {"vector": X[:2000].astype(np.float32)})[0][:, 0] - lg(X[:2000])).max()
        print(f"\nhead.onnx vs torch, max logit difference on 2,000 vectors: {chk:.2e}")
        meta = dict(format="onnx-mlp", file="head.onnx", input="vector", output="logit", hidden=256, **meta)
    else:
        W, B = model; meta = dict(format="linear", weights=[round(float(v), 6) for v in W], bias=float(B), **meta)
    # held-out
    z = np.load(a[1]); HX = z["X"].astype(np.float64); HM = [tuple(m) for m in z["meta"]]; hs = lg(HX)
    dets = {}
    for spec in [a[i + 1] for i, x in enumerate(a) if x == "--det"]:
        name, path = spec.split("=", 1); dets[name] = {(r["group"], r["file"], r["variant"]): float(r["det_exp"]) for r in csv.DictReader(open(path))}
    cols = ["head"] + [f"head or {n} exp" for n in dets] + [f"{n} exp only" for n in dets]
    print(f"\nHeld out at logit {thr:.2f} (screens pooled over the non-'alone' variants)\n| group | variant | n | " + " | ".join(cols) + " |")
    print("|---|---|---|" + "---|" * len(cols))
    rows = defaultdict(list); held = {}
    for i, m in enumerate(HM): rows[(m[0], "alone" if m[2] == "alone" else "screens")].append(i)
    for key in sorted(rows):
        idx = rows[key]; s = hs[idx] >= thr
        de = {n: np.array([d.get(HM[i], 0.0) >= 0.4 for i in idx]) for n, d in dets.items()}
        vals = [np.mean(s)] + [np.mean(s | de[n]) for n in dets] + [np.mean(de[n]) for n in dets]
        held[f"{key[0]} {key[1]}"] = dict(zip(cols, [round(float(v), 4) for v in vals]), n=len(idx))
        print(f"| {key[0]} | {key[1]} | {len(idx)} | " + " | ".join(f"{100 * v:.0f}%" for v in vals) + " |")
    meta["heldout_blocked"] = held
    (out / "head.json").write_text(json.dumps(meta, indent=1))
    print("\nwrote", out / "head.json", "and head.onnx" if mlp else "")


if __name__ == "__main__":
    main()
