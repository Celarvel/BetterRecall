"""Stage BetterRecall OCR 2.0 and 2.0 Lite for Celarvel/BetterRecall-models: only the files that change (0.8.0).

Takes the files of the two published models (SRC/full and SRC/lite, checked against the pins below), gives them
the names the app uses and writes OUT/ocr/manifest.json from the manifest that the app has now (--base). Uploading
stays a manual step; after it, run model_catalog.py with the new revision.

    python Scripts/models/stage_ocr2.py --src DIR --base manifest.json --out DIR
"""
import argparse
import json
import shutil
import sys
from pathlib import Path

from common import sha256

FULL = "https://huggingface.co/Celarvel/BetterRecall-OCR-2.0/tree/627787c5b79d9ecc49db59fe0d55585364192d11"
LITE = "https://huggingface.co/Celarvel/BetterRecall-OCR-2.0-Lite/tree/7b2ee9a7f7c4b88da4c3fbf416f3896a05fabdd9"
# (published file, name in the app, size, sha256, source)
FILES = [
    ("full/rec-fp32.onnx", "rec-br.onnx", 86419313,
     "46424f5a21d81eed0ed3019dc009680c531be0e6bdbcd618041cb7abdb691852", FULL),
    ("full/rec-fp16.onnx", "rec-br.fp16.onnx", 43278005,
     "cf1ea139cba3d4f836e59ca7f366e569f7dfdf0e2d70271c127c94df09145a7f", FULL),
    ("full/rec-int8.onnx", "rec-br.int8.onnx", 22381027,
     "b5fc2db895ba2276862444799847b0b5e95a9c298c5cdff407e3bd4cb17eb3c4", FULL),
    ("full/dict.txt", "dict-2.txt", 125249,
     "c422b3f8cad0dc6701c14941bb224f07970fe9f0d3becabcf1acc64985515029", FULL),
    ("lite/rec-fp32.onnx", "rec-br-lite.onnx", 21241441,
     "66e4ba798c7897b7b81e8fd52cc92cf0cd92adc6781184164ca6daea4fd9aaf8", LITE),
    ("lite/rec-fp16.onnx", "rec-br-lite.fp16.onnx", 10685057,
     "5d222265a9cc4b4ec66dc6fafce0237cfbcd03a81870789b819751be718f632f", LITE),
    ("lite/rec-int8.onnx", "rec-br-lite.int8.onnx", 5746380,
     "26b149988a02f8223f9a574314c86d8e748a3f01171bbe3f997537a0a243c08c", LITE),
    ("lite/dict-vi.txt", "dict-vi.txt", 75299,
     "3f90319ec2b643de5122efe7f4c263ba77141d8d637297098a6939eb5dd9e653", LITE),
]
LATIN = ["latin", "vi", "en", "ca", "cs", "da", "de", "es", "et", "fi", "fr", "hr", "hu", "id", "it", "lt", "lv",
         "nl", "no", "nb", "nn", "pl", "pt", "ro", "sk", "sl", "sv", "tr"]
SCRIPTS = ["ko", "th", "ar", "fa", "ur", "hi", "mr", "ne", "te", "ta", "el", "ru", "uk", "bg"]
RECS = {
    "br": {"file": "rec-br.onnx", "dict": "dict-2.txt", "languages": ["zh", "ja"] + LATIN + SCRIPTS,
           "classes": 31433, "model": "medium"},
    "br-lite": {"file": "rec-br-lite.onnx", "dict": "dict-vi.txt", "languages": ["zh", "ja"] + LATIN,
                "classes": 18798, "model": "lite"},
}


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", required=True, type=Path)
    ap.add_argument("--base", required=True, type=Path)
    ap.add_argument("--out", required=True, type=Path)
    a = ap.parse_args()
    out = a.out / "ocr"
    out.mkdir(parents=True, exist_ok=True)
    m = json.loads(a.base.read_text(encoding="utf-8"))
    new = {name for _, name, *_ in FILES}
    files = [f for f in m["files"] if f["file"] not in new]
    for rel, name, size, want, source in FILES:
        shutil.copyfile(a.src / rel, out / name)
        got = sha256(out / name)
        if (out / name).stat().st_size != size or got != want:
            print(f"{rel} does not match its pin", file=sys.stderr)
            return 1
        files.append({"file": name, "size": size, "sha256": got, "source": source})
    seen = set()
    for r in m["ocr"]["rec"]:
        if r["name"] in RECS:
            r.update(RECS[r["name"]])
            seen.add(r["name"])
    if seen != set(RECS):
        print("the base manifest lacks a BetterRecall recogniser", file=sys.stderr)
        return 1
    m["files"] = files
    m["id"] = m["id"].replace("BetterRecall OCR 1.0 Medium and Lite", "BetterRecall OCR 2.0 and 2.0 Lite")
    (out / "manifest.json").write_text(json.dumps(m, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"staged {len(FILES)} files and manifest.json in {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
