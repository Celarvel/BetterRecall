#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Vectors for the search by meaning in Settings, the user guide and the docs of the rule editor (rust/crates/br-ui/src/meaning.vec).

    python Scripts/meaning.py build --model <folder of the search model>   # after a text changed
    python Scripts/meaning.py check                                        # no model needed; the test suite does the same

The program lists its own texts (br-ui, meaning.rs `rows`); this script embeds the changed ones with the model's
document prompt (text.int8.onnx on the CPU) and keeps the other vectors. build needs onnxruntime, numpy and sentencepiece.
"""
import argparse
import json
import os
import struct
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "rust", "crates", "br-ui", "src", "meaning.vec")
MAGIC, DIM, HEAD, RELEASE = b"BRMV", 512, 48, 32


def texts():
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "texts.json")
        cmd = ["cargo", "test", "-q", "-p", "br-ui", "--", "--ignored", "meaning::tests::write_texts"]
        run = subprocess.run(cmd, cwd=os.path.join(ROOT, "rust"), env={**os.environ, "BR_MEANING_TEXTS": path},
                             capture_output=True, text=True, encoding="utf-8", errors="replace")
        if run.returncode or not os.path.exists(path):
            sys.exit(f"the program can't list its texts:\n{run.stdout[-3000:]}{run.stderr[-3000:]}")
        with open(path, encoding="utf-8") as f:
            return json.load(f)


def read():
    if not os.path.exists(OUT):
        return None
    with open(OUT, "rb") as f:
        data = f.read()
    if len(data) < HEAD or data[:4] != MAGIC:
        return None
    version, dim, count = struct.unpack_from("<III", data, 4)
    release = data[16:16 + RELEASE].rstrip(b"\0").decode()
    hashes = [f"{h:016x}" for h in struct.unpack_from(f"<{count}Q", data, HEAD)]
    body = data[HEAD + 8 * count:]
    if len(body) != count * dim:
        return None
    return {"version": version, "dim": dim, "release": release, "hashes": hashes,
            "vectors": [body[i * dim:(i + 1) * dim] for i in range(count)]}


def embedder(folder):
    import numpy as np
    import onnxruntime as ort
    import sentencepiece as spm
    with open(os.path.join(folder, "manifest.json"), encoding="utf-8") as f:
        m = json.load(f)
    tokens = spm.SentencePieceProcessor(model_file=os.path.join(folder, m["tokenizer"]["file"]))
    e = m["embeddings"]
    table = np.memmap(os.path.join(folder, e["file"]), dtype="<u2", mode="r", shape=(e["rows"], e["dim"]))
    graph = ort.InferenceSession(os.path.join(folder, "text.int8.onnx"), providers=["CPUExecutionProvider"])
    lengths = sorted({t["seq"] for t in m["text"]})
    bos, eos = m["tokenizer"]["bosId"], m["tokenizer"]["eosId"]

    def embed(text):
        ids = [bos] + tokens.encode(m["prompts"]["document"].replace("{text}", text))[:lengths[-1] - 2] + [eos]
        n = next(x for x in lengths if x >= len(ids))
        padded = np.full(n, m["tokenizer"]["padId"], np.int64)
        padded[:len(ids)] = ids
        mask = (np.arange(n) < len(ids)).astype(np.int64)[None]
        wide = (np.asarray(table[padded]).astype(np.uint32) << 16).view(np.float32).reshape(1, n, e["dim"]) * e["scale"]
        v = graph.run(["embedding"], {"inputs_embeds": wide, "attention_mask": mask})[0].reshape(-1)[:DIM]
        return np.round(v / np.abs(v).max() * 127).astype(np.int8).tobytes()

    return f'{m["id"].rsplit("BetterRecall-", 1)[-1]}@{m["textRevision"][:7]}'[:RELEASE], embed


def build(folder):
    want, old = texts(), read()
    release, embed = embedder(folder)
    keep = {}
    if old and (old["version"], old["dim"], old["release"]) == (want["indexVersion"], DIM, release):
        keep = dict(zip(old["hashes"], old["vectors"]))
    hashes = [r["hash"] for r in want["rows"]]
    vectors = [keep.get(r["hash"]) or embed(r["text"]) for r in want["rows"]]
    head = MAGIC + struct.pack("<III", want["indexVersion"], DIM, len(hashes)) + release.encode().ljust(RELEASE, b"\0")
    with open(OUT, "wb") as f:
        f.write(head + struct.pack(f"<{len(hashes)}Q", *(int(h, 16) for h in hashes)) + b"".join(vectors))
    new = sum(h not in keep for h in hashes)
    print(f"{len(hashes)} texts, {new} embedded, {len(hashes) - new} kept, {os.path.getsize(OUT)} bytes, {release}")


def check():
    want, have = texts(), read()
    if not have or have["version"] != want["indexVersion"]:
        sys.exit("meaning.vec is missing or of another index version: python Scripts/meaning.py build --model <folder>")
    hashes = [r["hash"] for r in want["rows"]]
    if hashes != have["hashes"]:
        known = set(have["hashes"])
        for r in want["rows"]:
            if r["hash"] not in known:
                print(f'no vector: {r["target"]}: {r["text"][:100]}')
        sys.exit("texts and vectors don't match: python Scripts/meaning.py build --model <folder>")
    print(f'meaning.vec ok: {len(hashes)} texts, {have["dim"]} dimensions, {have["release"]}')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("build").add_argument("--model", required=True)
    sub.add_parser("check")
    a = p.parse_args()
    build(a.model) if a.cmd == "build" else check()


if __name__ == "__main__":
    main()
