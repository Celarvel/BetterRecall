# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# BetterRecall NSFW filter, CNN student (docs\Models\NSFW): one standalone model,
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
#        [--per-epoch 12000] [--workers 4] [--lr 5e-4] [--distill 0.5] [--resume] [--amp fp16|bf16]
#        [--extra extra.json] more training-only sources, [[group, path], ...] (data round 2; never in the validation split)
#        [--drop drop.json] paths left out of training (Open Images people photos without a human "no child" check)
#        [--collage 0.06] share of images shown inside a collage of 2-6 photos (the others are safe photos from
#        --extra; beside an unsafe image only photos without people, listed in [--things things.json])
#        1.1 options: [--v11] adds <data>\openimages_broad\img (group broad), <data>\danbooru\drawn_safe (Danbooru general-rated art, fetch_danbooru.py),
#        <data>\openimages_hard\img and <data>\hardneg_commons\hard (ordinary scenes, objects, statues: group hard),
#        <data>\commons_video\<group> (video frames, fetch_commons_video.py), <data>\museum\<group> (fetch_museum.py)
#        and <data>\hard.json (group hard, [group, path]
#        pairs from mine_hard.py), uses the 1.1 class shares and its own source cache (cnn_sources_11.json);
#        [--alone 8] weight of the image-alone layout (others sum to 92); [--init best.pt] starts from earlier weights;
#        [--backbone NAME] timm backbone (default BACKBONE; 1.1 uses mobilenetv4_hybrid_medium.e200_r256_in12k_ft_in1k),
#        stored in the checkpoints so eval_cnn.py rebuilds the same model; [--clip 0] max gradient norm (0 = off);
#        [--keep released.pt] [--keep-w 1.0] penalise scoring worse than that model on frames it decides correctly;
#        [--mix mix.json] {"shares": {pool: share}, "pools": {path: pool}}: draw by pool instead of by group (a path not
#        listed keeps its group as pool), so faces and drawing styles stay balanced between safe and unsafe classes.
import functools, json, math, os, random, sys, time
from pathlib import Path
import numpy as np, torch, torch.nn as nn, torch.nn.functional as F
from PIL import Image, ImageFilter
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import build_composites as bc

os.environ.setdefault("HF_HOME", "J:/Agent/cache/hf")
EXT = (".jpg", ".jpeg", ".jfif", ".png", ".webp", ".gif")
CLS = {"explicit": 2, "drawn_explicit": 2, "suggestive": 1, "drawn_suggestive": 1, "safe_people": 0, "drawn_safe": 0, "neg": 0, "screen": 0,
       "broad": 0, "hard": 0}  # 1.1: broad = Open Images scenes of every kind; hard = safe sources the 1.0 model scored high
LAND, PORT = (1280, 736), (736, 1280)  # padded input sizes (w, h); content fits in 1280x720 / 720x1280
STRIDE, TOPK = 32, 3
MEAN, STD = (0.485, 0.456, 0.406), (0.229, 0.224, 0.225)
BACKBONE = "mobilenetv4_conv_medium.e500_r256_in1k"  # 1.0


# ---------------------------------------------------------------- data
def sources(data, evroot, cache, v11=False):
    if cache.exists(): return json.loads(cache.read_text())
    held = [bc.dhash(Image.open(p)) for g in CLS if (evroot / "commons" / g).is_dir()
            for p in (evroot / "commons" / g).iterdir() if p.suffix.lower() in EXT]
    out = []
    for base in ("train", "commons", "openverse", "openimages") + (("openimages_broad", "danbooru", "openimages_hard", "hardneg_commons", "commons_video", "museum") if v11 else ()):
        for g in CLS:
            if base in ("openimages_broad", "openimages_hard"):
                if g != ("broad" if base == "openimages_broad" else "hard"): continue
                d = data / base / "img"
            elif base == "hardneg_commons":
                if g != "hard": continue
                d = data / base / "hard"
            else:
                if g in ("broad", "hard"): continue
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
    def __init__(self, src, bgs, tiles, seed, alone=8, collage=0.0, mates=()):
        self.src, self.bgs, self.tiles, self.seed, self.collage, self.mates = src, bgs, tiles, seed, collage, mates
        self.variants = [(v, alone if v == "alone" else w) for v, w in bc.VARIANTS]

    def __len__(self): return 10 ** 9  # indices come from the sampler

    def mosaic(self, rng, im, mates):
        """1-2 rows of 2-3 photos scaled to one height, nothing cropped; im sits at a random place. Returns canvas, its rect."""
        rows = [[None] * rng.randint(2, 3) for _ in range(rng.randint(1, 2))]; r0 = rng.randrange(len(rows)); c0 = rng.randrange(len(rows[r0]))
        h, gap = rng.randint(300, 620), rng.choice((0, 0, 4, 10)); lines, rect = [], None
        for r, row in enumerate(rows):
            x, line = 0, []
            for c in range(len(row)):
                t = im if (r, c) == (r0, c0) else Image.open(rng.choice(mates)).convert("RGB")
                t = t.resize((max(8, round(t.width * h / t.height)), h), Image.BILINEAR); line.append((t, x))
                if (r, c) == (r0, c0): rect = (x, r * (h + gap), x + t.width, r * (h + gap) + h)
                x += t.width + gap
            lines.append((line, x - gap))
        cv = Image.new("RGB", (max(w for _, w in lines), len(lines) * (h + gap) - gap), rng.choice(((255, 255, 255), (0, 0, 0), (32, 33, 36))))
        for r, (line, _) in enumerate(lines):
            for t, x in line: cv.paste(t, (x, r * (h + gap)))
        return cv, rect

    def make(self, rng, g, path, portrait):
        im = Image.open(path).convert("RGB")
        if g == "screen":  # a background screen alone (safe)
            c, rects = im, []
        elif self.collage and rng.random() < self.collage:
            c, r = self.mosaic(rng, im, self.mates[CLS[g] > 0]); rects = [r]  # unsafe images only ever sit beside photos without people
        else:
            names, weights = zip(*self.variants); v = rng.choices(names, weights)[0]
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
    def __init__(self, src, n, batch, seed, v11=False, mix=None):
        self.n, self.batch, self.seed = n, batch, seed
        by = {}
        for k, (g, p) in enumerate(src): by.setdefault(mix["pools"].get(p, g) if mix else g, []).append(k)
        share = {"explicit": 0.17, "drawn_explicit": 0.13, "suggestive": 0.13, "drawn_suggestive": 0.07,
                 "safe_people": 0.15, "neg": 0.12, "drawn_safe": 0.13, "screen": 0.10}
        # 1.1 shares after the 2026-12-21 label cleanup: small groups (drawn_suggestive ~0.9k, safe_people ~1.9k) cut so no
        # source repeats more than ~15x over 25 x 12000 draws; the freed share goes to the large cleaned Danbooru sets
        if v11: share = {"explicit": 0.15, "drawn_explicit": 0.13, "suggestive": 0.11, "drawn_suggestive": 0.04, "safe_people": 0.09,
                         "neg": 0.04, "drawn_safe": 0.14, "screen": 0.07, "broad": 0.09, "hard": 0.14}
        if mix: share = mix["shares"]; assert all(g in share for g in by), set(by) - set(share)
        self.by, self.share = by, {g: s for g, s in share.items() if g in by}

    def __len__(self): return self.n // self.batch

    def __iter__(self):
        rng = random.Random(self.seed); gs, ws = zip(*self.share.items())
        for _ in range(len(self)):
            port = rng.random() < 0.2
            yield [(rng.choice(self.by[rng.choices(gs, ws)[0]]), port) for _ in range(self.batch)]


# ---------------------------------------------------------------- model
class Student(nn.Module):
    def __init__(self, pretrained=True, backbone=BACKBONE):
        super().__init__()
        import timm
        self.body = timm.create_model(backbone, pretrained=pretrained, features_only=True, out_indices=(3, 4))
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


def keep_loss(new, old, frame, thr=(0.70, 0.80), cap=0.95, floor=0.20):
    """Penalty for scoring worse than the released model on frames that model already decides correctly.
    new, old: frame_scores [B, 2]; frame: 0 safe, 1 borderline, 2 nsfw. Wrong frames are free to change; an unsafe
    score never has to pass cap and a safe one never has to go under floor, so only drops near the decision count."""
    lg = lambda p: torch.logit(p.clamp(1e-4, 1 - 1e-4)); lim = torch.logit(torch.tensor([floor, cap], device=new.device))
    n, o = lg(new), lg(old); bad = frame >= 1
    hit = ((old[:, 0] >= thr[0]) | (old[:, 1] >= thr[1])) == bad
    up = F.relu(torch.minimum(o, lim[1]) - n); up = torch.where((frame == 2)[:, None], up, up * torch.tensor([0.0, 1.0], device=new.device))
    return (torch.where(bad[:, None], up, F.relu(n - torch.maximum(o, lim[0]))).sum(1) * hit).mean()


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
    v11, alone, clip = "--v11" in a, opt("--alone", 8), opt("--clip", 0.0)  # --clip: max gradient norm, 0 = off (1.0)
    src = sources(data, evroot, data / ("cnn_sources_11.json" if v11 else "cnn_sources.json"), v11)  # shared by runs: same list, same validation split
    rng = random.Random(0); val_idx = set(rng.sample(range(len(src)), len(src) // 20))
    tr = [s for k, s in enumerate(src) if k not in val_idx]; va = [s for k, s in enumerate(src) if k in val_idx]
    if v11 and (data / "hard.json").exists():  # hard negatives: training sources only, never validation ones
        vp = {p for _, p in va}; tr += [["hard", p] for _, p in json.loads((data / "hard.json").read_text()) if p not in vp]
    extra = json.loads(Path(opt("--extra", "")).read_text(encoding="utf-8")) if "--extra" in a else []
    drop = set(json.loads(Path(opt("--drop", "")).read_text(encoding="utf-8"))) if "--drop" in a else set(); tr = [s for s in tr if s[1] not in drop] + extra
    collage = opt("--collage", 0.0); mates = ([p for g, p in extra if CLS[g] == 0 and not g.startswith("drawn")][:6000], json.loads(Path(opt("--things", "")).read_text(encoding="utf-8")) if collage else [])
    assert not collage or all(mates), "--collage needs safe photos in --extra and --things"
    bgs = [Path(p) for g, p in src + extra if g == "screen"]; tiles = [p for g, p in tr if CLS[g] == 0 and g != "screen"][:3000]
    bc.init(bgs, tiles)
    say(f"sources train {len(tr)} val {len(va)}", {g: sum(1 for s in tr if s[0] == g) for g in CLS})
    mix = json.loads(Path(opt("--mix", "")).read_text(encoding="utf-8")) if "--mix" in a else None
    if mix: say("mix", mix["shares"])
    dev = torch.device("cuda")
    amp = {"fp16": torch.float16, "bf16": torch.bfloat16}[opt("--amp", "fp16")]; say("amp", amp)  # bf16: same memory, fp32 range (fp16 overflowed in run11c)
    backbone = opt("--backbone", BACKBONE); say("backbone", backbone)
    model = Student(backbone=backbone).to(dev)  # no channels_last: 13x slower depthwise convs on the RTX 3050
    if "--init" in a: model.load_state_dict(torch.load(opt("--init", ""), map_location=dev)["model"]); say("init from", opt("--init", ""))
    from transformers import AutoModel
    teacher = AutoModel.from_pretrained("facebook/dinov2-small").to(dev).half().eval()
    for p in teacher.parameters(): p.requires_grad_(False)
    keep, keep_w = None, opt("--keep-w", 1.0)
    if "--keep" in a:
        kc = torch.load(opt("--keep", ""), map_location=dev); keep = Student(pretrained=False, backbone=kc.get("backbone", BACKBONE)).to(dev); keep.load_state_dict(kc["model"]); keep.eval()
        for p in keep.parameters(): p.requires_grad_(False)
        say("keep correct answers of", opt("--keep", ""), "weight", keep_w)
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
    vds = Composites(va, bgs, tiles, seed=12345, alone=alone)
    vdl = torch.utils.data.DataLoader(vds, batch_sampler=Batches(va, 600, B, 777, v11, mix), num_workers=workers, worker_init_fn=functools.partial(winit, bgs, tiles))
    for ep in range(start, E):
        ds = Composites(tr, bgs, tiles, seed=ep, alone=alone, collage=collage, mates=mates)
        dl = torch.utils.data.DataLoader(ds, batch_sampler=Batches(tr, N, B, ep, v11, mix), num_workers=workers, pin_memory=True, prefetch_factor=2,
                                         worker_init_fn=functools.partial(winit, bgs, tiles))
        model.train(); t0 = time.time(); tot = np.zeros(5); n = 0
        for x, lab, scls, frame in dl:
            x = x.to(dev, non_blocking=True).float().div_(255); lab = lab.to(dev); frame = frame.to(dev)
            with torch.no_grad(), torch.autocast("cuda", torch.float16):
                th, tw = lab.shape[1] * 14, lab.shape[2] * 14
                tf = teacher(pixel_values=F.interpolate((x - mean) / std, (th, tw), mode="bilinear", align_corners=False).half()).last_hidden_state[:, 1:]
                tf = F.normalize(tf.float(), dim=-1).transpose(1, 2).reshape(x.shape[0], 384, lab.shape[1], lab.shape[2])
            with torch.autocast("cuda", amp):
                logits, neck = model(x)
            logits = logits.float(); valid = lab >= 0
            if not torch.isfinite(logits).all(): raise FloatingPointError(f"non-finite logits at ep {ep} it {n + 1} ({amp}); resume from last.pt with --amp bf16")
            l_cell = F.cross_entropy(logits, lab, weight=w_cell, ignore_index=-1)
            fs = frame_scores(logits, valid)
            l_frame = F.binary_cross_entropy(fs.clamp(1e-6, 1 - 1e-6), torch.stack([(frame == 2), (frame >= 1)], 1).float())
            sf = F.normalize(model.distill(neck.float()), dim=1)
            l_dist = ((1 - (sf * tf).sum(1)) * valid).sum() / valid.sum().clamp(min=1)
            l_keep = torch.zeros((), device=dev)
            if keep is not None:
                with torch.no_grad(), torch.autocast("cuda", torch.float16): ko, _ = keep(x)
                l_keep = keep_loss(fs, frame_scores(ko.float(), valid), frame)
            loss = l_cell + l_frame + wd * l_dist + keep_w * l_keep
            optim.zero_grad(set_to_none=True); scaler.scale(loss).backward(); scaler.unscale_(optim)
            if clip: nn.utils.clip_grad_norm_(model.parameters(), clip)
            scaler.step(optim); scaler.update(); sched.step()
            tot += [loss.item(), l_cell.item(), l_frame.item(), l_dist.item(), l_keep.item()]; n += 1
            if n % 25 == 0: say(f"ep {ep} it {n}/{len(dl)} loss {tot[0] / n:.3f} cell {tot[1] / n:.3f} frame {tot[2] / n:.3f} dist {tot[3] / n:.3f} keep {tot[4] / n:.3f} {(time.time() - t0) / n:.2f}s/it")
        # validation: frame decisions at 0.5 on fixed composites of the 5% validation sources
        model.eval(); P, T = [], []
        with torch.no_grad(), torch.autocast("cuda", amp):
            for x, lab, scls, frame in vdl:
                x = x.to(dev).float().div_(255); logits, _ = model(x)
                P.append(frame_scores(logits.float()).cpu()); T.append(torch.as_tensor(scls))
        P, T = torch.cat(P).numpy(), torch.cat(T).numpy()
        rec_n = float(np.mean(P[T == 2, 0] >= 0.5)) if (T == 2).any() else 0; rec_b = float(np.mean(P[T == 1, 1] >= 0.5)) if (T == 1).any() else 0
        fp = float(np.mean(P[T == 0, 1] >= 0.5)) if (T == 0).any() else 0; score = rec_n + rec_b - 3 * fp
        say(f"epoch {ep} done {time.time() - t0:.0f}s | val nsfw recall {rec_n:.3f} borderline-or-nsfw recall {rec_b:.3f} safe blocked {fp:.3f}")
        st = dict(model=model.state_dict(), optim=optim.state_dict(), sched=sched.state_dict(), scaler=scaler.state_dict(), epoch=ep, backbone=backbone)
        torch.save(st, ck)
        if score > best: best = score; torch.save(dict(model=model.state_dict(), epoch=ep, val=[rec_n, rec_b, fp], backbone=backbone), run / "best.pt"); say("  new best")
    say("TRAIN_DONE")


if __name__ == "__main__":
    main()
