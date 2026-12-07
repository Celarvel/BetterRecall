# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Option (c) prototype, step 1: BetterRecall image vectors (installed EmbeddingGemma 2 ONNX twins),
# mirroring br-worker embedder.rs embed_image + image_pipeline.rs to_patches, for the eval set.
# usage: python -I -X utf8 embed_vectors.py <eval_root> <out.npz> [--tokens 140] [--provider cpu|dml] [--device 0] [--duty 1.0]
#        [--model <dir>] [--threads 6] [--drawn-every 1]   (--drawn-every 2: every second drawn file)   (--model: an Embedding package folder with vision.onnx + text.onnx; default the installed model)
# Drawn groups (1,400+ files each) get 3 variants (alone, browser_half, chat_thumb) to save time.
import json, os, sys, time
from pathlib import Path
import numpy as np
import onnxruntime as ort
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import nsfw_eval as ev

M = Path(os.environ["LOCALAPPDATA"]) / "BetterRecall" / "models" / "embeddinggemma-2"
VARIANTS = ("alone", "browser_half", "browser_quarter", "chat_thumb", "video_full", "partial_edge")


class Embedder:
    def __init__(self, tokens, threads=6, model=None):
        self.M = M = Path(model) if model else globals()["M"]; self.threads = threads
        man = json.loads((M / "manifest.json").read_text())
        self.v = next(v for v in man["vision"] if v["tokens"] == tokens)
        self.f = self.v["fusion"]; e = man["embeddings"]
        self.table = np.memmap(M / e["file"], np.uint16, "r", shape=(e["rows"], e["dim"])); self.scale = e["scale"]
        self.seqs = sorted(t["seq"] for t in man["text"])
        so = ort.SessionOptions(); so.intra_op_num_threads = threads; so.enable_cpu_mem_arena = False
        self.vis = ort.InferenceSession(str(M / "vision.onnx"), so, providers=["CPUExecutionProvider"])
        self.txt = ort.InferenceSession(str(M / "text.onnx"), so, providers=["CPUExecutionProvider"])

    def use_dml(self, device=0):
        # DirectML on one adapter (DXGI order: on this PC 0 = RTX 3050, 1 = RX 6600)
        P = [("DmlExecutionProvider", {"device_id": device}), "CPUExecutionProvider"]
        self.vis = ort.InferenceSession(str(self.M / "vision.onnx"), ort.SessionOptions(), providers=P)
        self.txt = ort.InferenceSession(str(self.M / "text.onnx"), ort.SessionOptions(), providers=P)

    def gather(self, ids):
        return (self.table[np.array(ids, np.int64)].astype(np.uint32) << 16).view(np.float32) * self.scale

    def patches(self, img):
        v = self.v; p, m, pool = v["patchSize"], v["maxPatches"], v["pool"]
        H, W = img.height, img.width; f = (m * p * p / (H * W)) ** 0.5; side = pool * p
        th, tw = int(f * H / side) * side, int(f * W / side) * side
        if th == 0: th, tw = side, min((W // H) * side, (m // (pool * pool)) * side)
        elif tw == 0: tw, th = side, min((H // W) * side, (m // (pool * pool)) * side)
        a = np.asarray(img.resize((tw, th), Image.BICUBIC), np.float32) / 255.0
        nh, nw = th // p, tw // p
        pat = np.zeros((m, p * p * 3), np.float32); pos = -np.ones((m, 2), np.int64)
        pw = np.zeros((v["tokens"], m), np.float32)
        blocks = a.reshape(nh, p, nw, p, 3).transpose(0, 2, 1, 3, 4).reshape(nh * nw, p * p * 3)
        pat[: nh * nw] = blocks
        yy, xx = np.divmod(np.arange(nh * nw), nw)
        pos[: nh * nw, 0], pos[: nh * nw, 1] = xx, yy
        pw[xx // pool + (nw // pool) * (yy // pool), np.arange(nh * nw)] = 1.0 / (pool * pool)
        return pat, pos, pw, (nh * nw) // (pool * pool)

    def embed(self, img):
        pat, pos, pw, n = self.patches(img)
        soft = self.vis.run(None, {"pixel_values": pat[None], "position_ids": pos[None], "pool_weights": pw[None]})[0][0]
        pre, suf = self.f["prefixIds"], self.f["suffixIds"]; L = len(pre) + n + len(suf)
        seq = min([s for s in self.seqs if s >= L] or [L])
        emb = np.concatenate([self.gather(pre), soft[:n], self.gather(suf), self.gather([0] * (seq - L))])[None]
        mask = np.zeros((1, seq), np.int64); mask[0, :L] = 1
        out = self.txt.run(None, {"inputs_embeds": emb.astype(np.float32), "attention_mask": mask})[0].reshape(-1)
        return out / np.linalg.norm(out)

    def paced(self, img, duty=1.0):
        # embed, then idle so the device is busy at most `duty` of the time
        t = time.time(); v = self.embed(img); dt = time.time() - t
        if duty < 1.0: time.sleep(dt * (1 - duty) / duty)
        return v


def main():
    root, out = Path(sys.argv[1]), sys.argv[2]
    tokens = int(sys.argv[sys.argv.index("--tokens") + 1]) if "--tokens" in sys.argv else 140
    a = sys.argv; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    e = Embedder(tokens, opt("--threads", 6), opt("--model", "") or None); X, meta = [], []; duty = opt("--duty", 1.0)
    if opt("--provider", "cpu") == "dml": e.use_dml(opt("--device", 0))
    bgs = sorted((root / "screens").glob("web_*.png")); t0 = time.time()
    for p in bgs + sorted((root / "screens").glob("app_*.png")):
        X.append(e.paced(ev.keyframe(Image.open(p).convert("RGB")), duty)); meta.append(("safe_screen", p.name, "screen"))
    for grp in ("explicit", "suggestive", "safe_people", "drawn_explicit", "drawn_suggestive", "drawn_safe"):
        if not (root / "commons" / grp).is_dir(): continue
        files = sorted(q for q in (root / "commons" / grp).iterdir() if q.suffix.lower() in (".jpg", ".jpeg", ".jfif", ".png", ".webp", ".gif"))
        for i, p in enumerate(files):
            if grp.startswith("drawn") and i % opt("--drawn-every", 1): continue
            try: img = Image.open(p).convert("RGB")
            except Exception: continue
            ev.mem_guard()
            bg = Image.open(bgs[i % len(bgs)]).convert("RGB").resize((1920, 1080))
            for var, scr in ev.composites(img, bg):
                if var in (VARIANTS if not grp.startswith("drawn") else ("alone", "browser_half", "chat_thumb")):
                    X.append(e.paced(ev.keyframe(scr), duty)); meta.append((grp, p.name, var))
        print(grp, len(X), f"{time.time() - t0:.0f}s", flush=True)
    np.savez(out, X=np.array(X, np.float32), meta=np.array(meta))
    print(f"done {len(X)} vectors, {1000 * (time.time() - t0) / len(X):.0f} ms each")


if __name__ == "__main__":
    main()
