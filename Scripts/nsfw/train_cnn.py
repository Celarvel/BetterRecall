# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# BetterRecall NSFW filter, CNN student (docs\model-finetune-version1.md, section 18): one standalone model,
# 720p in (landscape 1280x736 or portrait 736x1280, the frame fitted inside 1280x720 / 720x1280 without
# upscaling, padded bottom/right with zeros), a dense grid of cells out (stride 32: 40x23), 3 classes per cell
# (0 safe, 1 borderline, 2 NSFW). Frame scores are the mean of the top-k cells, so a small thumbnail still fires.
#   Backbone: MobileNetV4-Conv-Medium (timm, ImageNet-1k, Apache-2.0), stride-16 and stride-32 features fused.
#   Labels: every source is pasted into a screen on the fly (build_composites.py layouts); a pseudo-box over the
#     whole source gives the paste rectangle after every move, clip and cover. Cells mostly inside it take the
#     source's class, cells outside are safe, edge and padding cells are ignored. Screens alone are safe.
#   Distillation: DINOv2-small (Apache-2.0) on the same frame at 560x322 gives one 384-d patch feature per cell;
#     the student matches it (cosine) through a training-only 1x1 conv.
# Classes: explicit, drawn_explicit -> 2; suggestive, drawn_suggestive (and Open Images relabelled suggestive) -> 1;
#   safe_people, Open Images, drawn_safe, background screens -> 0. Sources near-duplicate to the held-out set skipped.
# usage: <venv-cu python> -I -X utf8 train_cnn.py <data_root> <eval_root> <run_dir> [--epochs 25] [--batch 12]
#        [--per-epoch 12000] [--workers 4] [--lr 5e-4] [--distill 0.5] [--resume]
import functools, json, math, os, random, sys, time
from pathlib import Path
import numpy as np, torch, torch.nn as nn, torch.nn.functional as F
from PIL import Image, ImageFilter
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import build_composites as bc

os.environ.setdefault("HF_HOME", "J:/Agent/cache/hf")
EXT = (".jpg", ".jpeg", ".jfif", ".png", ".webp", ".gif")
CLS = {"explicit": 2, "drawn_explicit": 2, "suggestive": 1, "drawn_suggestive": 1, "safe_people": 0, "drawn_safe": 0, "neg": 0, "screen": 0}
LAND, PORT = (1280, 736), (736, 1280)  # padded input sizes (w, h); content fits in 1280x720 / 720x1280
STRIDE, TOPK = 32, 3
MEAN, STD = (0.485, 0.456, 0.406), (0.229, 0.224, 0.225)


# ---------------------------------------------------------------- data
def sources(data, evroot, cache):
    if cache.exists(): return json.loads(cache.read_text())
    held = [bc.dhash(Image.open(p)) for g in CLS if (evroot / "commons" / g).is_dir()
            for p in (evroot / "commons" / g).iterdir() if p.suffix.lower() in EXT]
    out = []
    for base in ("train", "commons", "openverse", "openimages"):
        for g in CLS:
            d = data / base / (("img" if g == "neg" else g) if base == "openimages" else g)
            if base != "openimages" and g == "neg" or not d.is_dir(): continue
            for p in sorted(d.iterdir()):
                if p.suffix.lower() not in EXT: continue
                try: h = bc.dhash(Image.open(p))
                except Exception: continue
                if any(bin(h ^ x).count("1") <= 6 for x in held): continue
                out.append([g, str(p).replace("\\", "/")])
    out += [["screen", str(p).replace("\\", "/")] for p in sorted((data / "bgs").rglob("*.png"))]
    cache.write_text(json.dumps(out)); return out


def fit_pad(c, rects, portrait):
    """Fit c inside 1280x720 (720x1280) without upscaling, pad to the input size. Returns array, rects, valid (w, h)."""
    tw, th = (720, 1280) if portrait else (1280, 720); pw, ph = PORT if portrait else LAND
    s = min(1.0, tw / c.width, th / c.height); w, h = max(1, round(c.width * s)), max(1, round(c.height * s))
    if s < 1: c = c.resize((w, h), Image.BILINEAR)
    a = np.zeros((ph, pw, 3), np.uint8); a[:h, :w] = np.asarray(c)
    return a, [(x0 * s, y0 * s, x1 * s, y1 * s) for x0, y0, x1, y1 in rects], (w, h)


def cell_labels(cls, rects, valid, portrait):
    """Per-cell target: cls where a cell is >= 30% covered by the paste (or holds a tiny paste's centre),
    0 where uncovered, -1 (ignored) for partly covered or mostly padded cells."""
    pw, ph = PORT if portrait else LAND; gw, gh = pw // STRIDE, ph // STRIDE
    lab = np.zeros((gh, gw), np.int64); cov = np.zeros((gh, gw), np.float32)
    for x0, y0, x1, y1 in rects:
        for j in range(max(0, int(y0 // STRIDE)), min(gh, int(math.ceil(y1 / STRIDE)))):
            for i in range(max(0, int(x0 // STRIDE)), min(gw, int(math.ceil(x1 / STRIDE)))):
                ix = min(x1, (i + 1) * STRIDE) - max(x0, i * STRIDE); iy = min(y1, (j + 1) * STRIDE) - max(y0, j * STRIDE)
                cov[j, i] = max(cov[j, i], max(0, ix) * max(0, iy) / STRIDE ** 2)
        cx, cy = int((x0 + x1) / 2 // STRIDE), int((y0 + y1) / 2 // STRIDE)
        if 0 <= cx < gw and 0 <= cy < gh: cov[cy, cx] = max(cov[cy, cx], 0.3)
    if cls > 0: lab[cov >= 0.3] = cls; lab[(cov > 0.02) & (cov < 0.3)] = -1
    vx, vy = valid  # cells more than half padding are ignored
    xs = np.minimum(1, np.maximum(0, (vx - np.arange(gw) * STRIDE) / STRIDE)); ys = np.minimum(1, np.maximum(0, (vy - np.arange(gh) * STRIDE) / STRIDE))
    lab[np.outer(ys, xs) < 0.5] = -1
    return lab


class Composites(torch.utils.data.Dataset):
    def __init__(self, src, bgs, tiles, seed):
        self.src, self.bgs, self.tiles, self.seed = src, bgs, tiles, seed

    def __len__(self): return 10 ** 9  # indices come from the sampler

    def make(self, rng, g, path, portrait):
        im = Image.open(path).convert("RGB")
        if g == "screen":  # a background screen alone (safe)
            c, rects = im, []
        else:
            names, weights = zip(*bc.VARIANTS); v = rng.choices(names, weights)[0]
            c, bx = bc.FN[v](im, [(99, 0, 0, im.width, im.height)], bc.CTX, rng)
            rects = [b[1:] for b in bx if b[0] == 99]
            if not rects and v != "alone": return None  # paste mostly hidden: label unclear, draw again
            if not rects: rects = [(0, 0, c.width, c.height)]
        if portrait and c.width > c.height:  # a 9:16 strip of a landscape screen, around the paste
            sw = min(c.width, round(c.height * 9 / 16))
            cx = (rects[0][0] + rects[0][2]) / 2 if rects else rng.uniform(0, c.width)
            x = int(min(max(0, cx - sw / 2 + rng.uniform(-sw / 4, sw / 4)), c.width - sw)); c = c.crop((x, 0, x + sw, c.height))
            kept = []
            for x0, y0, x1, y1 in rects:
                u0, u1 = max(0, x0 - x), min(sw, x1 - x)
                if u1 - u0 >= 0.4 * (x1 - x0): kept.append((u0, y0, u1, y1))
            if rects and not kept: return None
            rects = kept
        if rng.random() < 0.6:
            import io
            b = io.BytesIO(); c.save(b, "JPEG", quality=rng.randint(35, 95)); c = Image.open(io.BytesIO(b.getvalue())).convert("RGB")
        if rng.random() < 0.1: c = c.filter(ImageFilter.GaussianBlur(rng.uniform(0.5, 1.2)))
        a, rects, valid = fit_pad(c, rects, portrait)
        return a, cell_labels(CLS[g], rects, valid, portrait)

    def __getitem__(self, key):
        i, portrait = key; rng = random.Random(f"{self.seed}|{i}")
        for t in range(20):
            g, path = self.src[rng.randrange(len(self.src))] if t else self.src[i % len(self.src)]
            try: r = self.make(rng, g, path, portrait)
            except Exception: r = None
            if r is not None: break
        if r is None: g, path = next(x for x in self.src if x[0] == "screen") if any(x[0] == "screen" for x in self.src) else (g, path); r = self.make(rng, "screen", path, portrait); g = "screen"
        a, lab = r; frame = int(lab.max()) if (lab >= 0).any() else 0
        return torch.from_numpy(a).permute(2, 0, 1), torch.from_numpy(lab), CLS[g], frame


def winit(bgs, tiles, _):
    bc.init(bgs, tiles)  # spawned workers start with an empty composite context


class Batches(torch.utils.data.Sampler):
    """Class-balanced source draws; every batch is all landscape or all portrait (20%)."""
    def __init__(self, src, n, batch, seed):
        self.n, self.batch, self.seed = n, batch, seed
        by = {}
        for k, (g, _) in enumerate(src): by.setdefault(g, []).append(k)
        share = {"explicit": 0.17, "drawn_explicit": 0.13, "suggestive": 0.13, "drawn_suggestive": 0.07,
                 "safe_people": 0.15, "neg": 0.12, "drawn_safe": 0.13, "screen": 0.10}
        self.by, self.share = by, {g: s for g, s in share.items() if g in by}

    def __len__(self): return self.n // self.batch

    def __iter__(self):
        rng = random.Random(self.seed); gs, ws = zip(*self.share.items())
        for _ in range(len(self)):
            port = rng.random() < 0.2
            yield [(rng.choice(self.by[rng.choices(gs, ws)[0]]), port) for _ in range(self.batch)]


# ---------------------------------------------------------------- model
class Student(nn.Module):
    def __init__(self, pretrained=True):
        super().__init__()
        import timm
        self.body = timm.create_model("mobilenetv4_conv_medium.e500_r256_in1k", pretrained=pretrained, features_only=True, out_indices=(3, 4))
        c16, c32 = self.body.feature_info.channels()
        self.neck = nn.Sequential(nn.Conv2d(c16 + c32, 256, 1, bias=False), nn.BatchNorm2d(256), nn.ReLU(inplace=True),
                                  nn.Conv2d(256, 256, 3, padding=1, bias=False), nn.BatchNorm2d(256), nn.ReLU(inplace=True))
        self.cls = nn.Conv2d(256, 3, 1)
        self.distill = nn.Conv2d(256, 384, 1)  # training only
        self.register_buffer("mean", torch.tensor(MEAN).view(1, 3, 1, 1)); self.register_buffer("std", torch.tensor(STD).view(1, 3, 1, 1))

    def forward(self, x):  # x: [B, 3, H, W] float 0-1 RGB
        f16, f32 = self.body((x - self.mean) / self.std)
        n = self.neck(torch.cat([F.avg_pool2d(f16, 2), f32], 1))
        return self.cls(n), n


def frame_scores(logits, valid=None):
    """Top-k mean over cells of P(nsfw) and P(borderline or nsfw). logits [B, 3, h, w] float32 -> [B, 2]."""
    p = logits.softmax(1); s = torch.cat([p[:, 2:3], p[:, 1:2] + p[:, 2:3]], 1).flatten(2)  # slices, not Gather: fp16 converter
    if valid is not None: s = s.masked_fill(~valid.flatten(1)[:, None], 0)
    return s.topk(TOPK, -1).values.mean(-1)


class Export(nn.Module):
    """ONNX graph: image [1, 3, H, W] 0-1 RGB -> cells [1, 3, H/32, W/32] probabilities, frame [1, 2]."""
    def __init__(self, m):
        super().__init__(); self.m = m

    def forward(self, image):
        logits, _ = self.m(image); return logits.softmax(1), frame_scores(logits)


# ---------------------------------------------------------------- training
def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    data, evroot, run = Path(a[0]), Path(a[1]), Path(a[2]); run.mkdir(parents=True, exist_ok=True)
    E, B, N, lr, wd = opt("--epochs", 25), opt("--batch", 12), opt("--per-epoch", 12000), opt("--lr", 5e-4), opt("--distill", 0.5)
    log = open(run / "train.log", "a", encoding="utf-8")
    def say(*x):
        s = " ".join(str(v) for v in x); print(s, flush=True); log.write(s + "\n"); log.flush()
    src = sources(data, evroot, data / "cnn_sources.json")  # shared by runs: same list, same validation split
    rng = random.Random(0); val_idx = set(rng.sample(range(len(src)), len(src) // 20))
    tr = [s for k, s in enumerate(src) if k not in val_idx]; va = [s for k, s in enumerate(src) if k in val_idx]
    bgs = [Path(p) for g, p in src if g == "screen"]; tiles = [p for g, p in tr if CLS[g] == 0 and g != "screen"][:3000]
    bc.init(bgs, tiles)
    say(f"sources train {len(tr)} val {len(va)}", {g: sum(1 for s in tr if s[0] == g) for g in CLS})
    dev = torch.device("cuda")
    model = Student().to(dev)  # no channels_last: 13x slower depthwise convs on the RTX 3050
    from transformers import AutoModel
    teacher = AutoModel.from_pretrained("facebook/dinov2-small").to(dev).half().eval()
    for p in teacher.parameters(): p.requires_grad_(False)
    params = [{"params": model.body.parameters(), "lr": lr * 0.5}, {"params": [p for n, p in model.named_parameters() if not n.startswith("body.")], "lr": lr}]
    optim = torch.optim.AdamW(params, weight_decay=0.02); scaler = torch.amp.GradScaler()
    steps = E * (N // B); sched = torch.optim.lr_scheduler.OneCycleLR(optim, [lr * 0.5, lr], total_steps=steps, pct_start=0.05)
    start = 0; ck = run / "last.pt"
    if "--resume" in a and ck.exists():
        st = torch.load(ck, map_location=dev); model.load_state_dict(st["model"]); optim.load_state_dict(st["optim"])
        sched.load_state_dict(st["sched"]); scaler.load_state_dict(st["scaler"]); start = st["epoch"] + 1; say("resumed at epoch", start)
    w_cell = torch.tensor([1.0, 2.0, 2.0], device=dev)
    mean, std = torch.tensor(MEAN, device=dev).view(1, 3, 1, 1), torch.tensor(STD, device=dev).view(1, 3, 1, 1)
    workers = opt("--workers", 4); best = -1e9
    vds = Composites(va, bgs, tiles, seed=12345)
    vdl = torch.utils.data.DataLoader(vds, batch_sampler=Batches(va, 600, B, 777), num_workers=workers, worker_init_fn=functools.partial(winit, bgs, tiles))
    for ep in range(start, E):
        ds = Composites(tr, bgs, tiles, seed=ep)
        dl = torch.utils.data.DataLoader(ds, batch_sampler=Batches(tr, N, B, ep), num_workers=workers, pin_memory=True, prefetch_factor=2,
                                         worker_init_fn=functools.partial(winit, bgs, tiles))
        model.train(); t0 = time.time(); tot = np.zeros(4); n = 0
        for x, lab, scls, frame in dl:
            x = x.to(dev, non_blocking=True).float().div_(255); lab = lab.to(dev); frame = frame.to(dev)
            with torch.no_grad(), torch.autocast("cuda", torch.float16):
                th, tw = lab.shape[1] * 14, lab.shape[2] * 14
                tf = teacher(pixel_values=F.interpolate((x - mean) / std, (th, tw), mode="bilinear", align_corners=False).half()).last_hidden_state[:, 1:]
                tf = F.normalize(tf.float(), dim=-1).transpose(1, 2).reshape(x.shape[0], 384, lab.shape[1], lab.shape[2])
            with torch.autocast("cuda", torch.float16):
                logits, neck = model(x)
            logits = logits.float(); valid = lab >= 0
            l_cell = F.cross_entropy(logits, lab, weight=w_cell, ignore_index=-1)
            fs = frame_scores(logits, valid)
            l_frame = F.binary_cross_entropy(fs.clamp(1e-6, 1 - 1e-6), torch.stack([(frame == 2), (frame >= 1)], 1).float())
            sf = F.normalize(model.distill(neck.float()), dim=1)
            l_dist = ((1 - (sf * tf).sum(1)) * valid).sum() / valid.sum().clamp(min=1)
            loss = l_cell + l_frame + wd * l_dist
            optim.zero_grad(set_to_none=True); scaler.scale(loss).backward(); scaler.step(optim); scaler.update(); sched.step()
            tot += [loss.item(), l_cell.item(), l_frame.item(), l_dist.item()]; n += 1
            if n % 25 == 0: say(f"ep {ep} it {n}/{len(dl)} loss {tot[0] / n:.3f} cell {tot[1] / n:.3f} frame {tot[2] / n:.3f} dist {tot[3] / n:.3f} {(time.time() - t0) / n:.2f}s/it")
        # validation: frame decisions at 0.5 on fixed composites of the 5% validation sources
        model.eval(); P, T = [], []
        with torch.no_grad(), torch.autocast("cuda", torch.float16):
            for x, lab, scls, frame in vdl:
                x = x.to(dev).float().div_(255); logits, _ = model(x)
                P.append(frame_scores(logits.float()).cpu()); T.append(torch.as_tensor(scls))
        P, T = torch.cat(P).numpy(), torch.cat(T).numpy()
        rec_n = float(np.mean(P[T == 2, 0] >= 0.5)) if (T == 2).any() else 0; rec_b = float(np.mean(P[T == 1, 1] >= 0.5)) if (T == 1).any() else 0
        fp = float(np.mean(P[T == 0, 1] >= 0.5)) if (T == 0).any() else 0; score = rec_n + rec_b - 3 * fp
        say(f"epoch {ep} done {time.time() - t0:.0f}s | val nsfw recall {rec_n:.3f} borderline-or-nsfw recall {rec_b:.3f} safe blocked {fp:.3f}")
        st = dict(model=model.state_dict(), optim=optim.state_dict(), sched=sched.state_dict(), scaler=scaler.state_dict(), epoch=ep)
        torch.save(st, ck)
        if score > best: best = score; torch.save(dict(model=model.state_dict(), epoch=ep, val=[rec_n, rec_b, fp]), run / "best.pt"); say("  new best")
    say("TRAIN_DONE")


if __name__ == "__main__":
    main()
