# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Stage `nsfw-filter` and Embedding 1.1 (`embeddinggemma-2` + `nsfwHead`) for Hugging Face.

Builds both folders under OUT:
- OUT/nsfw-filter/: LICENSE, model.fp32.onnx, model.fp16.onnx, model.int8.onnx, manifest.json
- OUT/embeddinggemma-2/: copies 1.0 manifest + graphs, adds nsfw_head.fp32.onnx / nsfw_head.int8.onnx,
  sets release="1.1" and source="https://huggingface.co/Celarvel/BetterRecall-Embedding-1.1", while
  preserving id, revision, textRevision, and graph SHA-256s so existing installs do not re-embed.

Usage:
    python Scripts/models/stage_nsfw_046.py [--cnn-src DIR] [--emb10 DIR] [--emb11 DIR] [--out DIR] [--check]
"""
import argparse
import json
import re
import shutil
import sys
from pathlib import Path

from common import sha256

CNN_FILES = [
    ("model.onnx", "model.fp32.onnx"),
    ("model-fp16.onnx", "model.fp16.onnx"),
    ("model-int8.onnx", "model.int8.onnx"),
    ("LICENSE", "LICENSE"),
]

EMB11_SOURCE = "https://huggingface.co/Celarvel/BetterRecall-Embedding-1.1"
HF_CELARVEL = "https://huggingface.co/Celarvel/"


def parse_card_hashes(readme: Path) -> dict[str, str]:
    if not readme.is_file():
        return {}
    out: dict[str, str] = {}
    rx = re.compile(r"`([A-Za-z0-9_.\-]+)`[^`]*`([0-9a-f]{64})`")
    for line in readme.read_text(encoding="utf-8", errors="ignore").splitlines():
        m = rx.search(line)
        if m:
            out[m.group(1)] = m.group(2)
    return out


def stage_cnn(cnn_src: Path, out: Path, cnn_rev: str) -> None:
    dst_dir = out / "nsfw-filter"
    dst_dir.mkdir(parents=True, exist_ok=True)
    card_hashes = parse_card_hashes(cnn_src / "README.md")
    config = json.loads((cnn_src / "config.json").read_text(encoding="utf-8"))
    files_meta = []
    for src_name, dst_name in CNN_FILES:
        src = cnn_src / src_name
        dst = dst_dir / dst_name
        shutil.copyfile(src, dst)
        size = dst.stat().st_size
        digest = sha256(dst)
        if src_name in card_hashes and card_hashes[src_name] != digest:
            raise SystemExit(
                f"{src_name}: SHA-256 mismatch vs README ({digest} != {card_hashes[src_name]})"
            )
        files_meta.append({"file": dst_name, "size": size, "sha256": digest})

    manifest = {
        "name": "nsfw-filter",
        "id": "Celarvel/" + config["name"],
        "revision": cnn_rev,
        "source": HF_CELARVEL + config["name"],
        "licence": "Apache-2.0",
        "precisions": ["fp32", "fp16", "int8"],
        "filter": {
            "file": "model.onnx",
            "input": "image",
            "cellsOutput": "cells",
            "frameOutput": "frame",
            "fit": [1280, 720],
            "pad": [1280, 736],
            "stride": 32,
            "resample": "bilinear",
            "rescale": 1.0 / 255.0,
            "classes": ["safe", "borderline", "nsfw"],
            "blockBorderline": True,
            "thresholds": {
                p: {"nsfw": t["nsfw"], "border": t["borderline"]}
                for p, t in config["thresholds"].items()
            },
        },
        "files": files_meta,
    }
    (dst_dir / "manifest.json").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n"
    )


def stage_emb(emb10_dir: Path, emb11_dir: Path, out: Path) -> None:
    base_manifest = json.loads((emb10_dir / "manifest.json").read_text(encoding="utf-8"))
    dst_dir = out / "embeddinggemma-2"
    dst_dir.mkdir(parents=True, exist_ok=True)

    # Copy all existing 1.0 files and verify their SHA-256 matches the 1.0 manifest.
    existing_files = {}
    for entry in base_manifest.get("files", []):
        fname = entry["file"]
        src = emb10_dir / fname
        if not src.is_file():
            raise SystemExit(f"1.0 file missing: {src}")
        dst = dst_dir / fname
        shutil.copyfile(src, dst)
        got = sha256(dst)
        if got != entry["sha256"]:
            raise SystemExit(f"{fname}: SHA-256 differs from 1.0 manifest ({got} != {entry['sha256']})")
        existing_files[fname] = entry

    builds = {}
    head_entries = []
    for emb_prec, head_dst_name, src_sub in [
        ("fp16", "nsfw_head.fp32.onnx", "fp32"),
        ("int8", "nsfw_head.int8.onnx", "int8"),
    ]:
        src_dir = emb11_dir / src_sub
        m11 = json.loads((src_dir / "manifest.json").read_text(encoding="utf-8"))
        head_src = src_dir / "nsfw_head.onnx"
        head_dst = dst_dir / head_dst_name
        shutil.copyfile(head_src, head_dst)
        head_entries.append(
            {"file": head_dst_name, "size": head_dst.stat().st_size, "sha256": sha256(head_dst)}
        )
        cal = m11.get("nsfwHead", {}).get("calibration", {})
        builds[emb_prec] = {"file": head_dst_name, "calibration": cal}

    out_manifest = dict(base_manifest)
    # Guard against accidental space-key drift (X2).
    if (
        out_manifest.get("id") != base_manifest.get("id")
        or out_manifest.get("revision") != base_manifest.get("revision")
        or out_manifest.get("textRevision") != base_manifest.get("textRevision")
    ):
        raise SystemExit("Refusing to write manifest: id, revision, or textRevision differs from 1.0")

    out_manifest["release"] = "1.1"
    out_manifest["source"] = EMB11_SOURCE
    out_manifest["nsfwHead"] = {
        "version": "1.1",
        "input": "vector",
        "output": "scores",
        "tokens": [70, 140, 280],
        "blockBorderline": True,
        "builds": builds,
    }
    files_list = [e for e in base_manifest["files"] if not e["file"].startswith("nsfw_head.")]
    files_list.extend(head_entries)
    out_manifest["files"] = files_list
    (dst_dir / "manifest.json").write_text(
        json.dumps(out_manifest, indent=2) + "\n", encoding="utf-8", newline="\n"
    )


def check_staged(out: Path, comps: tuple[str, ...]) -> int:
    bad = 0
    for comp in comps:
        mpath = out / comp / "manifest.json"
        if not mpath.is_file():
            print(f"MISSING {mpath}")
            bad += 1
            continue
        m = json.loads(mpath.read_text(encoding="utf-8"))
        for entry in m.get("files", []):
            fp = out / comp / entry["file"]
            if not fp.is_file():
                print(f"MISSING {fp}")
                bad += 1
                continue
            size = fp.stat().st_size
            digest = sha256(fp)
            if size != entry["size"] or digest != entry["sha256"]:
                print(f"BAD {fp}: size={size}/{entry['size']} sha={digest}/{entry['sha256']}")
                bad += 1
            else:
                print(f"OK  {comp}/{entry['file']} ({size} bytes)")
    return 1 if bad else 0


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--cnn-src", default="K:/artifacts/hf-page/Celarvel-NSFW-Filter-1.1")
    ap.add_argument("--emb10", default="J:/Agent/projects/models-emb10/embeddinggemma-2")
    ap.add_argument("--emb11", default="J:/Agent/projects/hf-embedding-1.1/full")
    ap.add_argument("--cnn-rev", default="TODO(user)")
    ap.add_argument("--out", default="K:/scratch/br-feat/nsfw-046-hf")
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--only-filter", action="store_true", help="stage nsfw-filter alone")
    a = ap.parse_args()

    out = Path(a.out)
    comps = ("nsfw-filter",) if a.only_filter else ("nsfw-filter", "embeddinggemma-2")
    if a.check:
        return check_staged(out, comps)

    stage_cnn(Path(a.cnn_src), out, a.cnn_rev)
    if not a.only_filter:
        stage_emb(Path(a.emb10), Path(a.emb11), out)
    return check_staged(out, comps)


if __name__ == "__main__":
    sys.exit(main())
