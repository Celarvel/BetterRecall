# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
"""BetterRecall Lite embedder (plan 0.4.2 item 9): the text tower of the EmbeddingGemma 2 export as an int8 ONNX graph.

Builds <out>\\embeddinggemma-2-lite from the full export in <src>\\embeddinggemma-2 (run export_onnx.py first: it
needs the float32 text.onnx):
  text.onnx           MatMul-only dynamic int8 quantization of the fp32 text.onnx (onnxruntime quantize_dynamic,
                      signed int8 per-channel weights, activations quantized at run time; constant-weight MatMuls
                      only). inputs_embeds [1,S,512] + attention_mask [1,S] -> embedding [1,768], S dynamic
  embed_tokens.bf16   token table, copied unchanged (stays bf16)
  tokenizer.model     copied unchanged
  manifest.json       same id and revision as the full manifest, so Lite text vectors live in the same embedding
                      space as Full's image vectors (the store keys the space by model id + revision); "variant":
                      "text-int8"; no vision graphs; the text entries keep the IR name and the "onnx" map points
                      them at text.onnx, as in the full manifest

Gate: cosine between the fp32 and int8 graphs on CPU, inputs built from rows of the real token table (like
export_onnx.gemma's embeds()), several (tokens, seq) pairs up to seq 512. Every sample must reach MIN_COS; otherwise
no manifest is written and the exit code is 1. Prints min/mean cosine, fp32 vs int8 CPU latency and the folder size;
the numbers also go to export_lite_report.json.

Usage: python Scripts/models/export_lite.py [--src <models root>] [--out <models root>] [--threads N]
  --src   models root holding embeddinggemma-2 (default: the models folder)
  --out   models root to write embeddinggemma-2-lite into (default: --src)
Main venv (numpy, onnx, onnxruntime). model_catalog.py lists the folder once it is uploaded to
Celarvel/BetterRecall-models.
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import time
from pathlib import Path

import numpy as np

from common import MODELS, cosine, die, file_entry

FULL = "embeddinggemma-2"
LITE = "embeddinggemma-2-lite"
VARIANT = "text-int8"
MIN_COS = 0.99
COPIED = ["tokenizer.model", "embed_tokens.bf16"]
GRAPH = "text.onnx"
# (real tokens, graph length): short queries up to long OCR documents at the longest text length.
PAIRS = [(8, 64), (40, 64), (30, 256), (200, 256), (120, 512), (500, 512)]
DRAWS = 3


def worker_threads() -> int:
    """Same intra-op thread count as the worker's ONNX Runtime sessions (cpus / 4, 2..4)."""
    return max(2, min(4, (os.cpu_count() or 4) // 4))


def ort_session(path: Path, threads: int):
    import onnxruntime as ort
    o = ort.SessionOptions()
    o.intra_op_num_threads = threads
    o.inter_op_num_threads = 1
    o.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    return ort.InferenceSession(str(path), o, providers=["CPUExecutionProvider"])


def load_table(model_dir: Path, spec: dict) -> np.ndarray:
    """bf16 token table as float32 [rows, dim], times the manifest scale (the worker's EmbeddingTable)."""
    if spec.get("dType", "bf16") != "bf16":
        die(f"embedding table dType {spec.get('dType')} is not bf16")
    raw = np.fromfile(model_dir / spec["file"], dtype=np.uint16)
    rows, dim = int(spec["rows"]), int(spec["dim"])
    if raw.size != rows * dim:
        die(f"{spec['file']}: {raw.size} values, manifest says {rows} x {dim}")
    table = (raw.astype(np.uint32) << 16).view(np.float32).reshape(rows, dim)
    return table * np.float32(spec.get("scale", 1.0))


def quantize(src: Path, dst: Path) -> float:
    from onnxruntime.quantization import QuantType, quantize_dynamic
    t = time.perf_counter()
    quantize_dynamic(str(src), str(dst), op_types_to_quantize=["MatMul"], weight_type=QuantType.QInt8,
                     per_channel=True, extra_options={"MatMulConstBOnly": True})
    return round(time.perf_counter() - t, 1)


def gate(fp32, int8, table: np.ndarray, pad: int, names: tuple[str, str, str], report: dict) -> bool:
    embeds_name, mask_name, out_name = names
    rng = np.random.default_rng(9)
    cos_all = []
    for n, seq in PAIRS:
        for d in range(DRAWS):
            ids = list(rng.integers(3, table.shape[0], n)) + [pad] * (seq - n)
            feed = {embeds_name: table[ids][None].astype(np.float32),
                    mask_name: np.concatenate([np.ones(n, np.int64), np.zeros(seq - n, np.int64)])[None]}
            ref = fp32.run([out_name], feed)[0][0]
            got = int8.run([out_name], feed)[0][0]
            c = cosine(got, ref)
            cos_all.append(c)
            report["samples"].append({"n": n, "seq": seq, "draw": d, "cos": round(c, 6)})
    finite = [c for c in cos_all if c == c]
    lo = min(finite) if len(finite) == len(cos_all) else float("nan")
    mean = statistics.fmean(finite) if finite else float("nan")
    report["cos_min"], report["cos_mean"] = round(lo, 6), round(mean, 6)
    ok = lo == lo and lo >= MIN_COS
    print(f"  {'OK  ' if ok else 'FAIL'} int8 vs fp32 over {len(cos_all)} samples: min cosine {lo:.6f}, "
          f"mean {mean:.6f} (min {MIN_COS})")
    return ok


def latency(fp32, int8, table: np.ndarray, pad: int, names: tuple[str, str, str], report: dict) -> None:
    embeds_name, mask_name, out_name = names
    rng = np.random.default_rng(3)
    for n, seq in ((12, 64), (200, 256), (500, 512)):
        ids = list(rng.integers(3, table.shape[0], n)) + [pad] * (seq - n)
        feed = {embeds_name: table[ids][None].astype(np.float32),
                mask_name: np.concatenate([np.ones(n, np.int64), np.zeros(seq - n, np.int64)])[None]}
        row = {"seq": seq}
        for label, s in (("fp32", fp32), ("int8", int8)):
            s.run([out_name], feed)  # warm-up
            times = []
            for _ in range(5):
                t = time.perf_counter()
                s.run([out_name], feed)
                times.append((time.perf_counter() - t) * 1000)
            row[f"{label}_ms"] = round(statistics.median(times), 2)
        row["speedup"] = round(row["fp32_ms"] / row["int8_ms"], 2) if row["int8_ms"] else None
        report["latency"].append(row)
        print(f"  seq {seq}: fp32 {row['fp32_ms']} ms, int8 {row['int8_ms']} ms (x{row['speedup']})")


def folder_bytes(d: Path) -> int:
    return sum(f.stat().st_size for f in d.iterdir() if f.is_file())


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", type=Path, default=MODELS, help="models root with embeddinggemma-2")
    ap.add_argument("--out", type=Path, help="models root to write embeddinggemma-2-lite into (default: --src)")
    ap.add_argument("--threads", type=int, default=worker_threads(), help="CPU threads for the checks")
    args = ap.parse_args()
    src, out = args.src / FULL, (args.out or args.src) / LITE

    mpath = src / "manifest.json"
    if not mpath.exists():
        die(f"{src} has no manifest.json; run export_embeddinggemma2.py and export_onnx.py first")
    full = json.loads(mpath.read_text(encoding="utf-8"))
    text = full.get("text") or []
    if not text or not full.get("tokenizer") or not full.get("embeddings"):
        die(f"{mpath}: no text graphs, tokenizer or embedding table")
    onnx_map = full.get("onnx") or {}
    fp32_name = onnx_map.get(text[0]["file"], text[0]["file"])
    fp32_path = src / fp32_name
    if not fp32_name.endswith(".onnx") or not fp32_path.exists():
        die(f"{src} has no ONNX text graph ({fp32_name}); run export_onnx.py first")
    first = text[0]
    names = (first.get("inputsEmbeds") or "inputs_embeds", first.get("attentionMask") or "attention_mask",
             first.get("output") or "embedding")
    pad = int(full["tokenizer"].get("padId", 0))

    out.mkdir(parents=True, exist_ok=True)
    stale = out / "manifest.json"
    if stale.exists():
        stale.unlink()  # a failed gate must not leave a manifest that points at new files
    print(f"== {FULL} -> {out}")
    report: dict = {"source": str(fp32_path.name), "variant": VARIANT, "threads": args.threads,
                    "samples": [], "latency": []}
    report["quantize_s"] = quantize(fp32_path, out / GRAPH)
    print(f"  quantized {fp32_name} -> {GRAPH} in {report['quantize_s']} s "
          f"({fp32_path.stat().st_size / 1e6:.0f} MB -> {(out / GRAPH).stat().st_size / 1e6:.0f} MB)")
    for f in COPIED:
        shutil.copy2(src / f, out / f)

    table = load_table(src, full["embeddings"])
    fp32, int8 = ort_session(fp32_path, args.threads), ort_session(out / GRAPH, args.threads)
    ok = gate(fp32, int8, table, pad, names, report)
    latency(fp32, int8, table, pad, names, report)
    del fp32, int8
    (out / "export_lite_report.json").write_text(json.dumps(report, indent=1), encoding="utf-8")
    if not ok:
        print(f"{LITE}: int8 graph below cosine {MIN_COS}; manifest not written")
        raise SystemExit(1)

    source = full.get("source")
    lite = {
        "name": LITE,
        "id": full["id"],
        "revision": full["revision"],
        "variant": VARIANT,
        "licence": full.get("licence", ""),
        "source": source or "",
        "dim": full["dim"],
        "tokenizer": full["tokenizer"],
        "embeddings": full["embeddings"],
        "text": text,
        "vision": [],
        "onnx": {t["file"]: GRAPH for t in text},
        "files": [file_entry(out, f, source) for f in COPIED + [GRAPH]],
    }
    if full.get("prompts"):
        lite["prompts"] = full["prompts"]
    (out / "manifest.json").write_text(json.dumps(lite, indent=2, ensure_ascii=False), encoding="utf-8")
    print(f"wrote {out / 'manifest.json'}")
    print(f"{LITE}: {folder_bytes(out) / 1e6:.0f} MB in {out}")


if __name__ == "__main__":
    main()
