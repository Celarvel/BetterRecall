"""Stage the fine-tuned NER model (full + CPU INT8 mix) for the Hugging Face models repo.

Copies model.onnx, tokenizer.json, config.json and LICENSE from --src-full and model.onnx as
model.int8.onnx from --src-int8 into OUT/ner/, checks size and SHA-256 pins for both model files,
and writes OUT/ner/manifest.json with ner.cpuFile set to model.int8.onnx and both model files
listed. Uploading stays a manual step.

    python Scripts/models/stage_ner.py [--src-full DIR] [--src-int8 DIR] [--out DIR]
"""
import argparse
import hashlib
import json
import shutil
import sys
from pathlib import Path

# (which source arg, source filename, shipped name, expected size or None, expected sha256 or None)
FULL_PIN = (
    138730912,
    "9a29e1211217c49ad32519e1fc043813d4d273211de0b56c0d796877d467c8c3",
)
INT8_PIN = (
    115438844,
    "a56c606cc5be3f53a1198662719b3293dfa09023edd59e68e0258f10dfde3932",
)
CPU_FILE = "model.int8.onnx"
MODEL_ID = "Celarvel/BetterRecall-NER-1.0"
MODEL_REVISION = "ffafad75590f7fa57bf60218246e6ca11184d35b"
MODEL_SOURCE = f"https://huggingface.co/{MODEL_ID}/tree/{MODEL_REVISION}"
BASE_MODEL = "Wismut/nym-pii-multilingual-small@4348999cd3c2e20c49615e9af7c6bbb45b64cd85"

FILES = [
    ("full", "model.onnx", "model.onnx", FULL_PIN[0], FULL_PIN[1]),
    ("int8", "model.onnx", CPU_FILE, INT8_PIN[0], INT8_PIN[1]),
    ("full", "tokenizer.json", "tokenizer.json", None, None),
    ("full", "config.json", "config.json", None, None),
    ("full", "LICENSE", "LICENSE", None, None),
]


def sha256(p: Path) -> str:
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--src-full", default="K:/artifacts/ner-ft5")
    ap.add_argument("--src-int8", default="K:/artifacts/ner-ft5-q8mix")
    ap.add_argument("--out", default="K:/scratch/br-feat/ner-hf")
    a = ap.parse_args()

    srcs = {"full": Path(a.src_full), "int8": Path(a.src_int8)}
    out = Path(a.out) / "ner"
    out.mkdir(parents=True, exist_ok=True)

    m = json.loads((srcs["full"] / "manifest.json").read_text(encoding="utf-8"))
    source = m.get("source", "")

    bad = 0
    staged: dict[str, tuple[int, str]] = {}
    print(f"Folder: {out}")
    print(f"{'Status':6} {'File':20} {'Size':>12} {'SHA-256'}")
    for which, src_name, dst_name, want_size, want_sha in FILES:
        src = srcs[which] / src_name
        dst = out / dst_name
        src_size = src.stat().st_size
        if not dst.is_file() or dst.stat().st_size != src_size:
            shutil.copyfile(src, dst)
        size = dst.stat().st_size
        got = sha256(dst)
        ok = (want_size is None or size == want_size) and (want_sha is None or got == want_sha)
        bad += not ok
        staged[dst_name] = (size, got)
        print(f"{'ok' if ok else 'BAD':6} {dst_name:20} {size:>12} {got}")

    if bad:
        print(f"{bad} file(s) do not match their pins", file=sys.stderr)
        return 1

    ner = m["ner"]
    new_ner = {}
    for k, v in ner.items():
        if k == "cpuFile":
            continue
        new_ner[k] = v
        if k == "file":
            new_ner["cpuFile"] = CPU_FILE
    if "cpuFile" not in new_ner:
        new_ner["cpuFile"] = CPU_FILE
    m["ner"] = new_ner

    existing_sources = {f["file"]: f.get("source", source) for f in m.get("files", [])}
    m["id"] = MODEL_ID
    m["revision"] = MODEL_REVISION
    m["source"] = MODEL_SOURCE
    m["baseModel"] = BASE_MODEL

    files = []
    for name in ("model.onnx", CPU_FILE, "tokenizer.json", "config.json"):
        size, got = staged[name]
        entry = {"file": name, "size": size, "sha256": got}
        if name in ("model.onnx", CPU_FILE):
            entry["source"] = MODEL_SOURCE
        else:
            file_source = existing_sources.get(name, source)
            if file_source:
                entry["source"] = file_source
        files.append(entry)
    m["files"] = files

    mp = out / "manifest.json"
    mp.write_bytes(json.dumps(m, indent=2, ensure_ascii=False).encode("utf-8") + b"\n")
    mp_size = mp.stat().st_size
    mp_sha = sha256(mp)
    print(f"{'ok':6} {'manifest.json':20} {mp_size:>12} {mp_sha}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
