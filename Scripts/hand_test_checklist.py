# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Local hand-testing checklist: serve the page on 127.0.0.1, save results and pasted images next to the round JSON, summarize a version into one Markdown file."""

import argparse
import json
import re
import secrets
import shutil
import sys
import threading
import webbrowser
from datetime import date
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BASE = ROOT / "HandTestChecklist"
APP = BASE / "app"
STATUSES = {
    "works": "Tested, works as intended",
    "fix": "Tested, need fixing",
    "deferred": "Deferred",
    "next": "Deferred to next round",
    "cant": "Can't test",
    "changing": "Changing behavior",
    "ai": "AI assisted testing",
}
VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.]+)?$")
PAGE_RE = re.compile(r"^/hand-testing-checklist-(.+)-([0-9]+)\.html$")
DATA_RE = re.compile(r"^/data/([^/]+)/checklist-([0-9]+)\.json$")
APP_FILES = {"/app/style.css": ("style.css", "text/css"), "/app/app.js": ("app.js", "text/javascript")}
MAX_BODY = 2 * 1024 * 1024
MAX_IMAGE = 20 * 1024 * 1024
IMG_RE = re.compile(r"^/data/([^/]+)/images/(r[0-9]+-[0-9a-f]{12}\.(?:png|jpg|webp|gif))$")
IMG_UPLOAD_RE = re.compile(r"^/data/([^/]+)/images/([0-9]+)$")
IMG_NAME_RE = re.compile(r"^r[0-9]+-[0-9a-f]{12}\.(?:png|jpg|webp|gif)$")
IMG_TYPES = {
    "image/png": ("png", (b"\x89PNG\r\n\x1a\n",)),
    "image/jpeg": ("jpg", (b"\xff\xd8\xff",)),
    "image/webp": ("webp", (b"RIFF",)),
    "image/gif": ("gif", (b"GIF87a", b"GIF89a")),
}
IMG_CTYPES = {ext: ct for ct, (ext, _) in IMG_TYPES.items()}
LOCK = threading.Lock()


def checklist_path(version: str, rnd: str) -> Path | None:
    if not VERSION_RE.match(version):
        return None
    return BASE / version / f"checklist-{int(rnd)}.json"


def images_dir(version: str) -> Path | None:
    if not VERSION_RE.match(version):
        return None
    return BASE / version / "images"


def clean_note(r: dict, folder: Path) -> tuple[str, list[str]]:
    note = r.get("note", "")
    imgs = r.get("images", [])
    imgs = [i for i in imgs if isinstance(i, str) and IMG_NAME_RE.match(i) and (folder / i).is_file()] if isinstance(imgs, list) else []
    return (note if isinstance(note, str) else ""), imgs


class Handler(BaseHTTPRequestHandler):
    server_version = "HandTestChecklist"

    def log_message(self, fmt, *args):
        pass

    def host_ok(self) -> bool:
        port = self.server.server_address[1]
        return self.headers.get("Host", "") in (f"127.0.0.1:{port}", f"localhost:{port}")

    def write_ok(self) -> bool:
        host = self.headers.get("Host")
        return self.host_ok() and self.headers.get("Origin", f"http://{host}") == f"http://{host}"

    def send(self, code: int, body: bytes, ctype: str = "text/plain; charset=utf-8"):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if not self.host_ok():
            return self.send(403, b"forbidden")
        path = self.path.split("?", 1)[0]
        if PAGE_RE.match(path):
            return self.send(200, (APP / "index.html").read_bytes(), "text/html; charset=utf-8")
        if path in APP_FILES:
            name, ctype = APP_FILES[path]
            return self.send(200, (APP / name).read_bytes(), ctype + "; charset=utf-8")
        m = DATA_RE.match(path)
        if m:
            p = checklist_path(m.group(1), m.group(2))
            if p is None or not p.is_file():
                return self.send(404, b"no such checklist")
            return self.send(200, p.read_bytes(), "application/json; charset=utf-8")
        m = IMG_RE.match(path)
        if m:
            folder = images_dir(m.group(1))
            f = folder / m.group(2) if folder else None
            if f is None or not f.is_file():
                return self.send(404, b"no such image")
            return self.send(200, f.read_bytes(), IMG_CTYPES[f.suffix[1:]])
        return self.send(404, b"not found")

    def do_POST(self):
        if not self.write_ok():
            return self.send(403, b"forbidden")
        m = IMG_UPLOAD_RE.match(self.path)
        folder = images_dir(m.group(1)) if m else None
        if folder is None or checklist_path(m.group(1), m.group(2)) is None or not checklist_path(m.group(1), m.group(2)).is_file():
            return self.send(404, b"no such checklist")
        kind = IMG_TYPES.get(self.headers.get("Content-Type", "").split(";", 1)[0].strip().lower())
        if kind is None:
            return self.send(415, b"png, jpeg, webp or gif only")
        n = int(self.headers.get("Content-Length", "0") or 0)
        if n <= 0 or n > MAX_IMAGE:
            return self.send(413, b"image too large (20 MB max)")
        body = self.rfile.read(n)
        if not body.startswith(kind[1]):
            return self.send(415, b"file does not match its type")
        name = f"r{int(m.group(2))}-{secrets.token_hex(6)}.{kind[0]}"
        folder.mkdir(parents=True, exist_ok=True)
        (folder / name).write_bytes(body)
        return self.send(200, json.dumps({"name": name}).encode(), "application/json; charset=utf-8")

    def do_PUT(self):
        if not self.write_ok():
            return self.send(403, b"forbidden")
        m = DATA_RE.match(self.path)
        p = checklist_path(m.group(1), m.group(2)) if m else None
        if p is None or not p.is_file():
            return self.send(404, b"no such checklist")
        n = int(self.headers.get("Content-Length", "0") or 0)
        if n <= 0 or n > MAX_BODY:
            return self.send(413, b"bad size")
        try:
            body = json.loads(self.rfile.read(n).decode("utf-8"))
            results = body["results"]
            extra = body.get("extra")
        except (ValueError, KeyError, TypeError, UnicodeDecodeError):
            return self.send(400, b"bad body")
        folder = images_dir(m.group(1))
        with LOCK:
            data = json.loads(p.read_text(encoding="utf-8"))
            for section in data.get("sections", []):
                for item in section.get("items", []):
                    r = results.get(item.get("id"))
                    if not isinstance(r, dict):
                        continue
                    status = r.get("status")
                    item["status"] = status if status in STATUSES else None
                    item["note"], item["images"] = clean_note(r, folder)
            if isinstance(extra, dict):
                note, imgs = clean_note(extra, folder)
                data["extra"] = {"note": note, "images": imgs}
            tmp = p.with_suffix(".json.tmp")
            tmp.write_text(json.dumps(data, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
            tmp.replace(p)
        return self.send(200, b"saved")


def latest_round(version: str) -> int:
    rounds = [int(m.group(1)) for f in (BASE / version).glob("checklist-*.json") if (m := re.match(r"checklist-(\d+)\.json$", f.name))]
    if not rounds:
        raise SystemExit(f"hand_test_checklist: no checklist-<round>.json in {BASE / version}")
    return max(rounds)


def cmd_serve(a):
    rnd = a.round or latest_round(a.version)
    if checklist_path(a.version, str(rnd)) is None:
        raise SystemExit("hand_test_checklist: bad version")
    srv = ThreadingHTTPServer(("127.0.0.1", a.port), Handler)
    url = f"http://127.0.0.1:{srv.server_address[1]}/hand-testing-checklist-{a.version}-{rnd}.html"
    print(url, flush=True)
    if not a.no_browser:
        webbrowser.open(url)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


def cmd_summarize(a):
    folder = BASE / a.version
    files = sorted(folder.glob("checklist-*.json"), key=lambda f: int(re.search(r"(\d+)", f.stem).group(1)))
    if not files:
        raise SystemExit(f"hand_test_checklist: no checklist JSON in {folder}")
    out = [f"# BetterRecall {a.version}: hand test summary", "", f"Written {date.today().isoformat()} from {len(files)} round(s). Status per item, last round wins; notes from every round are kept.", ""]
    final: dict[str, tuple[str, str, str | None]] = {}
    for f in files:
        d = json.loads(f.read_text(encoding="utf-8"))
        rnd = d.get("round", f.stem)
        items = [(s.get("title", ""), it) for s in d.get("sections", []) for it in s.get("items", [])]
        counts = {k: sum(1 for _, it in items if it.get("status") == k) for k in STATUSES}
        open_n = sum(1 for _, it in items if not it.get("status"))
        out += [f"## Round {rnd}", ""]
        meta = ", ".join(x for x in (d.get("build") and f"build {d['build']}", d.get("created") and f"created {d['created']}") if x)
        if meta:
            out += [meta, ""]
        out += ["| Result | Count |", "| --- | --- |"]
        out += [f"| {STATUSES[k]} | {counts[k]} |" for k in STATUSES]
        out += [f"| Not tested | {open_n} |", ""]
        out += ["| Area | Item | Result | Notes |", "| --- | --- | --- | --- |"]
        for area, it in items:
            st = it.get("status")
            note = (it.get("note") or "").replace("\n", " ").replace("|", "\\|")
            if it.get("images"):
                note = (note + f" ({len(it['images'])} image(s), local only)").strip()
            out.append(f"| {area} | {it.get('title', '')} | {STATUSES.get(st, 'Not tested')} | {note} |")
            final[it.get("id", it.get("title", ""))] = (area, it.get("title", ""), st)
        out.append("")
        extra = d.get("extra") or {}
        if (extra.get("note") or "").strip() or extra.get("images"):
            out += ["### Additional note", "", (extra.get("note") or "").strip()]
            if extra.get("images"):
                out.append(f"({len(extra['images'])} image(s), local only)")
            out.append("")
    out += ["## Final state", ""]
    for k, label in list(STATUSES.items()) + [(None, "Not tested")]:
        rows = [f"- {area}: {title}" for area, title, st in final.values() if st == k]
        if rows:
            out += [f"### {label} ({len(rows)})", ""] + rows + [""]
    md = folder / f"hand-test-summary-{a.version}.md"
    md.write_text("\n".join(out), encoding="utf-8")
    print(md)
    if a.remove_json:
        for f in files:
            f.unlink()
            print(f"removed {f.name}")
        if (folder / "images").is_dir():
            shutil.rmtree(folder / "images")
            print("removed images")


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("serve", help="serve the checklist page on 127.0.0.1 and open it")
    s.add_argument("--version", required=True)
    s.add_argument("--round", type=int, default=0, help="round number (default: highest checklist-<n>.json)")
    s.add_argument("--port", type=int, default=0, help="port (default: any free port)")
    s.add_argument("--no-browser", action="store_true")
    s.set_defaults(func=cmd_serve)
    m = sub.add_parser("summarize", help="write hand-test-summary-<version>.md from every round JSON")
    m.add_argument("--version", required=True)
    m.add_argument("--remove-json", action="store_true", help="delete the round JSON files and pasted images after writing the summary (after release)")
    m.set_defaults(func=cmd_summarize)
    a = ap.parse_args()
    a.func(a)


if __name__ == "__main__":
    sys.exit(main())
