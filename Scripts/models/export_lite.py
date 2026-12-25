# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""BetterRecall Lite embedder (plan 0.4.2 item 9): the text tower of the EmbeddingGemma 2 export as an int8 ONNX graph.

Builds <out>\\embeddinggemma-2-lite from the full export in <src>\\embeddinggemma-2 (run export_onnx.py first: it
needs the float32 text.onnx):
  text.onnx           mixed int8: dynamic int8 quantization (onnxruntime quantize_dynamic, signed int8
                      per-channel weights, activations quantized at run time) of every constant-weight MatMul
                      except the MLP down_proj ones, which stay float32: their inputs carry the outlier
                      activations that cost most of the accuracy (alone they drop real-text cosine to 0.981;
                      every other group stays >= 0.999). inputs_embeds [1,S,512] + attention_mask [1,S] ->
                      embedding [1,768], S dynamic
  embed_tokens.bf16   token table, copied unchanged (stays bf16)
  tokenizer.model     copied unchanged
  manifest.json       same id and revision as the full manifest, so Lite text vectors live in the same embedding
                      space as Full's image vectors (the store keys the space by model id + revision); "variant":
                      "text-int8"; no vision graphs; the text entries keep the IR name and the "onnx" map points
                      them at text.onnx, as in the full manifest

Gate: cosine between the fp32 and int8 graphs on CPU over real text, tokenized with the model's own
tokenizer and the manifest prompts: OCR-like screen texts as documents (one long enough for seq 512) and short
queries. Every vector must reach MIN_COS and every query must find the same document in Lite as in Full;
otherwise no manifest is written and the exit code is 1. Random token rows (export_onnx.gemma's embeds()) are
also scored but only reported: they drive activations far outside real text and fail any int8 graph.
Prints the numbers, fp32 vs int8 CPU latency and the folder size; they also go to export_lite_report.json.

Usage: python Scripts/models/export_lite.py [--src <models root>] [--out <models root>] [--threads N]
  --src   models root holding embeddinggemma-2 (default: the models folder)
  --out   models root to write embeddinggemma-2-lite into (default: --src)
Main venv (numpy, onnx, onnxruntime, sentencepiece). model_catalog.py lists the folder once it is uploaded to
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
VARIANT = "text-int8-mixed"
# MatMuls left in float32 (see the docstring).
KEEP_FP32 = ("/mlp/down_proj/",)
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


def quantize(src: Path, dst: Path) -> tuple[float, int, int]:
    import onnx
    from onnxruntime.quantization import QuantType, quantize_dynamic
    g = onnx.load(str(src), load_external_data=False).graph
    inits = {i.name for i in g.initializer}
    const_mm = [n.name for n in g.node if n.op_type == "MatMul" and n.input[1] in inits]
    keep = [n for n in const_mm if any(k in n for k in KEEP_FP32)]
    if not keep:
        die(f"{src.name}: no MatMul matches {KEEP_FP32}; the graph's node names changed")
    t = time.perf_counter()
    quantize_dynamic(str(src), str(dst), op_types_to_quantize=["MatMul"], weight_type=QuantType.QInt8,
                     per_channel=True, nodes_to_exclude=keep, extra_options={"MatMulConstBOnly": True})
    return round(time.perf_counter() - t, 1), len(const_mm) - len(keep), len(const_mm)


# Screen-like documents and the queries that should find them (index i finds document i).
DOCS = [
    "Invoice 2024-0042 Contoso Ltd. Total due: $1,284.50 Payment terms net 30 days. Bank transfer to IBAN on file.",
    "Inbox (3) - Outlook  Re: Quarterly review meeting moved to Thursday 3 PM, room 4B. Please bring the slide deck.",
    "Visual Studio Code - main.rs  fn main() { let args = std::env::args(); println!(\"hello\"); } Problems 0 Warnings 2",
    "Flight confirmation VN 254 Hanoi (HAN) to Ho Chi Minh City (SGN) departs 07:45 gate 12 seat 23C boarding 07:05",
    "Wikipedia - Photosynthesis is the process by which green plants convert light energy into chemical energy stored in glucose.",
    "Slack #design  Anna: can we make the onboarding cards narrower? Minh: yes, pushing a fix to the branch tonight.",
    "Đơn hàng #88123 đã được giao. Tổng cộng 450.000 ₫. Cảm ơn bạn đã mua sắm tại cửa hàng của chúng tôi.",
    "Excel - Budget 2025.xlsx  Rent 1200 Utilities 180 Groceries 420 Transport 90 Savings 600 Total 2490",
    "YouTube - How to repot a monstera plant without damaging roots  1.2M views  12:34  Subscribe",
    "Terminal  PS E:\\BetterRecall> cargo test -p br-core  test result: ok. 412 passed; 0 failed; finished in 38.2s",
    "GitHub pull request #128: Fix crash when the replay buffer is full. 2 reviewers approved. Merge when ready.",
    "Weather today: Partly cloudy, high 31°C low 25°C, humidity 78%, chance of rain 40% in the afternoon.",
    " ".join(["Meeting notes, product sync. Attendees: design, engineering, support. Decisions: ship the Lite edition "
              "with text search only, keep history and keys on switch, review crash reports weekly."] * 9),
]
QUERIES = ["contoso invoice amount", "when is the quarterly review", "rust hello world code", "flight to saigon seat",
           "how plants make energy", "onboarding card width", "đơn hàng đã giao", "monthly budget spreadsheet",
           "monstera repotting video", "br-core test results", "replay buffer crash fix", "weather forecast rain",
           "lite edition decisions from the product sync"]


def real_gate(fp32, int8, src: Path, full: dict, table: np.ndarray, names: tuple[str, str, str],
              report: dict) -> bool:
    import sentencepiece as spm
    embeds_name, mask_name, out_name = names
    tok = full["tokenizer"]
    sp = spm.SentencePieceProcessor(model_file=str(src / tok["file"]))
    seqs = sorted(int(t["seq"]) for t in full["text"])

    def feed(text: str, kind: str) -> dict:
        ids = sp.encode(full["prompts"][kind].format(text=text))
        ids = ([int(tok["bosId"])] if tok.get("addBos") else []) + ids + ([int(tok["eosId"])] if tok.get("addEos") else [])
        ids = ids[: seqs[-1]]
        seq = next(s for s in seqs if s >= len(ids))
        n = len(ids)
        ids = ids + [int(tok.get("padId", 0))] * (seq - n)
        return {embeds_name: table[ids][None].astype(np.float32),
                mask_name: np.concatenate([np.ones(n, np.int64), np.zeros(seq - n, np.int64)])[None]}

    def vecs(sess, texts, kind):
        v = np.array([sess.run([out_name], feed(x, kind))[0][0] for x in texts], dtype=np.float32)
        return v / np.linalg.norm(v, axis=1, keepdims=True)

    d32, d8 = vecs(fp32, DOCS, "document"), vecs(int8, DOCS, "document")
    q32, q8 = vecs(fp32, QUERIES, "query"), vecs(int8, QUERIES, "query")
    cos = np.concatenate([(d32 * d8).sum(1), (q32 * q8).sum(1)])
    full_top = (q32 @ d32.T).argmax(1)
    same = float(np.mean((q8 @ d32.T).argmax(1) == full_top)), float(np.mean((q8 @ d8.T).argmax(1) == full_top))
    lo, mean = float(cos.min()), float(cos.mean())
    report["real"] = {"cos_min": round(lo, 6), "cos_mean": round(mean, 6), "texts": int(cos.size),
                      "top1_lite_query_full_docs": same[0], "top1_lite": same[1]}
    ok = lo >= MIN_COS and same == (1.0, 1.0)
    print(f"  {'OK  ' if ok else 'FAIL'} real text, {cos.size} vectors: min cosine {lo:.6f}, mean {mean:.6f} "
          f"(min {MIN_COS}); same top hit as Full: {same[0]:.2f} (Full documents), {same[1]:.2f} (Lite documents)")
    return ok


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
    print(f"  info random token rows, {len(cos_all)} samples: min cosine {lo:.6f}, mean {mean:.6f}")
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
    report["quantize_s"], n_q, n_mm = quantize(fp32_path, out / GRAPH)
    print(f"  quantized {n_q} of {n_mm} MatMuls of {fp32_name} -> {GRAPH} in {report['quantize_s']} s "
          f"({fp32_path.stat().st_size / 1e6:.0f} MB -> {(out / GRAPH).stat().st_size / 1e6:.0f} MB)")
    for f in COPIED:
        shutil.copy2(src / f, out / f)

    table = load_table(src, full["embeddings"])
    fp32, int8 = ort_session(fp32_path, args.threads), ort_session(out / GRAPH, args.threads)
    gate(fp32, int8, table, pad, names, report)
    if not full.get("prompts"):
        die(f"{mpath}: no prompts; the real-text gate needs them")
    ok = real_gate(fp32, int8, src, full, table, names, report)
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
        "indexVersion": full.get("indexVersion", 1),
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
