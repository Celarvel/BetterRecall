# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Writes rust/crates/br-fetch/models-catalog.json: every file of the converted models on Hugging Face at one pinned
commit, with size and SHA-256, so the installer and the app download only what the catalog names and check each file.

Reads metadata only: the repo tree (sizes, LFS SHA-256) and the small non-LFS files (manifest.json, LICENSE, XML and
JSON configs), which it hashes itself. Downloads no model weights. Needs network access, so run it only with the
maintainer's go-ahead, when the converted models on Hugging Face change.

Usage: python model_catalog.py [REVISION]   (default: the repo's current head commit)
"""
import hashlib
import json
import sys
import urllib.request
from pathlib import Path

REPO = "Celarvel/BetterRecall-models"
API = f"https://huggingface.co/api/models/{REPO}"
OUT = Path(__file__).resolve().parents[2] / "rust" / "crates" / "br-fetch" / "models-catalog.json"
UA = {"User-Agent": "br-catalog/1"}

# Which components each install mode downloads (docs/rust-port.md, R6; Lite: plan 0.4.2 item 9).
MINIMAL = ["embeddinggemma-2", "nsfw-filter", "adult-text", "ocr", "ner"]
FULL_ONLY = ["siglip2-base", "whisper-large-v3-turbo", "whisper-small", "whisper-base", "silero-vad"]
LITE = ["embeddinggemma-2-lite", "nsfw-filter", "adult-text", "ocr"]
LITE_ONLY = ["embeddinggemma-2-lite"]
# Still in the Hugging Face repo for older versions, never downloaded by this one: the PaddleOCR recognisers
# and the int8 file of NER 1.0 (0.7.1).
OLD_OCR = ["arabic", "cyrillic", "devanagari", "el", "korean", "main", "ta", "te", "th"]
EXCLUDE = {f"ocr/{name}" for s in OLD_OCR for name in (f"dict-{s}.txt", f"rec-{s}.onnx")} | {"ner/model.int8.onnx"}
# Components shipped as OpenVINO IR plus an ONNX twin of every graph (0.4.3): each file is tagged
# with its backend, so Setup and the agent download only the graphs the PC's backends load.
# 0.4.5 part3: a component with no IR (BetterRecall Embedding 1.0 is ONNX only, read by OpenVINO
# and ONNX Runtime alike) is not a twin: its graphs stay untagged so every PC downloads them.
TWIN_GRAPHS = ["embeddinggemma-2", "siglip2-base"]


def backend_of(comp: str, rel: str, has_ir: bool) -> str | None:
    if comp not in TWIN_GRAPHS or not has_ir:
        return None
    if rel.endswith((".xml", ".bin")):
        return "openvino"
    if rel.endswith(".onnx"):
        return "onnx"
    return None


def catalog_order(present: set[str]) -> list[str]:
    return MINIMAL + FULL_ONLY + [c for c in LITE_ONLY if c in present]


def sets_of(comp: str) -> list[str]:
    sets = ["lite"] if comp in LITE_ONLY else ["full", "minimal"] if comp in MINIMAL else ["full"]
    if comp in LITE and comp not in LITE_ONLY:
        sets.append("lite")
    return sets


def get(url: str) -> bytes:
    with urllib.request.urlopen(urllib.request.Request(url, headers=UA), timeout=60) as r:
        return r.read()


def build(revision: str, tree: list[dict]) -> dict:
    tree = [e for e in tree if e["path"] not in EXCLUDE]
    base = f"https://huggingface.co/{REPO}/resolve/{revision}/"
    components = []
    present = {e["path"].split("/", 1)[0] for e in tree if e["type"] == "file"}
    for comp in catalog_order(present):
        files = []
        index_version = None
        has_ir = any(e["type"] == "file" and e["path"].startswith(comp + "/") and e["path"].endswith(".xml") for e in tree)
        for e in sorted((e for e in tree if e["type"] == "file" and e["path"].startswith(comp + "/")), key=lambda e: e["path"]):
            rel = e["path"].split("/", 1)[1]
            if "lfs" in e:
                size, sha = e["lfs"]["size"], e["lfs"]["oid"]
                index_version = e.get("indexVersion", index_version)
            else:
                data = get(base + e["path"])
                if len(data) != e["size"]:
                    raise SystemExit(f"{e['path']}: size {len(data)} != tree {e['size']}")
                size, sha = len(data), hashlib.sha256(data).hexdigest()
                if rel == "manifest.json":
                    index_version = json.loads(data).get("indexVersion")
            entry = {"path": rel, "size": size, "sha256": sha}
            backend = backend_of(comp, rel, has_ir)
            if backend:
                entry["backend"] = backend
            files.append(entry)
        if not any(f["path"] == "manifest.json" for f in files):
            raise SystemExit(f"{comp}: no manifest.json at {revision}")
        component = {"id": comp, "sets": sets_of(comp), "bytes": sum(f["size"] for f in files)}
        if index_version is not None:
            component["indexVersion"] = index_version
        components.append(component | {"files": files})
    return {"repo": REPO, "revision": revision, "baseUrl": base, "components": components}


def catalog_text(catalog: dict) -> str:
    return json.dumps(catalog, indent=2) + "\n"


def main(revision: str | None) -> None:
    if not revision:
        revision = json.loads(get(API))["sha"]
    catalog = build(revision, json.loads(get(f"{API}/tree/{revision}?recursive=true")))
    components = catalog["components"]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(catalog_text(catalog), encoding="utf-8", newline="\n")
    for c in components:
        print(f"{c['id']:24} {len(c['files']):3} files {c['bytes'] / 1e9:6.3f} GB  {'/'.join(c['sets'])}")
    minimal = sum(c["bytes"] for c in components if "minimal" in c["sets"])
    lite = sum(c["bytes"] for c in components if "lite" in c["sets"])
    full = sum(c["bytes"] for c in components if "full" in c["sets"])
    print(f"full {full / 1e9:.2f} GB, minimal {minimal / 1e9:.2f} GB, lite {lite / 1e9:.2f} GB -> {OUT}")


def _self_test() -> None:
    shipped = OUT.read_text(encoding="utf-8")
    current = json.loads(shipped)
    tree = [{"type": "file", "path": f"{c['id']}/{f['path']}", "lfs": {"size": f["size"], "oid": f["sha256"]}}
            for c in current["components"] for f in c["files"]]
    versions = {c["id"]: c["indexVersion"] for c in current["components"] if "indexVersion" in c}
    for e in tree:
        comp, rel = e["path"].split("/", 1)
        if rel == "manifest.json" and comp in versions:
            e["indexVersion"] = versions[comp]
    tree += [{"type": "file", "path": p, "lfs": {"size": 1, "oid": "0"}} for p in EXCLUDE]
    # F5: the shipped catalog was edited by hand, so a rerun of the generator would have undone the edits
    made = build(current["revision"], tree)
    for a, b in zip(made["components"], current["components"]):
        assert a == b, (b["id"], a["sets"], b["sets"], [f["path"] for f in a["files"] if f not in b["files"]])
    assert made == current, [c["id"] for c in made["components"]]
    assert catalog_text(made) == shipped, "same content, other text: rerun the generator"
    print("model_catalog self-test ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        _self_test()
    else:
        main(sys.argv[1] if len(sys.argv) > 1 else None)
