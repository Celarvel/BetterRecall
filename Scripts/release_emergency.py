# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Rules for emergency.json, the mark that makes installed copies take a patch at once (docs/release-procedure.md).

Used by ci_release.py (makes the unsigned mark in release-pack) and ci_sign.py (checks it before it is signed).

Without arguments: checks the rules against made-up releases.
"""

from __future__ import annotations

import json
import re
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REPO = "Celarvel/BetterRecall"
MARK = "emergency.json"
SIGS = ("emergency.pq.sig.json", "emergency.sig.json")
CLASSES = ("privacy", "data-loss", "security", "other-critical")
MAX_REASON = 120
FIXES = "Critical fixes"
OTHER_HEADINGS = ("Checked",)
VERSION_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$")
BULLET_RE = re.compile(r"^- \*\*(" + "|".join(CLASSES) + r")\*\* \S")


def version_key(version: str) -> tuple:
    m = VERSION_RE.match(version)
    if not m:
        raise SystemExit(f"emergency: '{version}' is not a version")
    parts = [(0, int(p), "") if p.isdigit() else (1, 0, p) for p in (m[4] or "").split(".") if p]
    return int(m[1]), int(m[2]), int(m[3]), not parts, parts


def same_line(a: str, b: str) -> bool:
    return version_key(a)[:2] == version_key(b)[:2]


def line_name(version: str) -> str:
    return ".".join(map(str, version_key(version)[:2]))


def changelog_problems(text: str) -> list[str]:
    problems, section, fixes = [], "", 0
    for n, line in enumerate(text.splitlines(), 1):
        if line.startswith("## "):
            section = line[3:].strip()
            if section != FIXES and section not in OTHER_HEADINGS:
                problems.append(f"line {n}: heading '{section}'")
        elif line.startswith("### "):
            problems.append(f"line {n}: heading '{line[4:].strip()}'")
        elif re.match(r"^\s*[-*+] |^\s*\d+\. ", line) and section not in OTHER_HEADINGS:
            if section == FIXES and BULLET_RE.match(line):
                fixes += 1
            else:
                problems.append(f"line {n}: '{line.strip()[:60]}' is not '- **{'|'.join(CLASSES)}** ...' under '## {FIXES}'")
    if not fixes:
        problems.append(f"no fix is listed under '## {FIXES}'")
    return problems


def plan(version: str, on: bool, cls: str, reason: str, earlier: dict[str, dict | None], changelog: str | None) -> dict | None:
    """The mark this release gets, or None. `earlier` maps every published version to its mark, or None."""
    line = {v: m for v, m in earlier.items() if same_line(v, version) and version_key(v) < version_key(version)}
    if not on:
        if cls or reason:
            raise SystemExit("emergency: a class or reason was given, but the release is not marked as an emergency")
        marked = [m for m in line.values() if m]
        last = max(marked, key=lambda m: version_key(m["emergencySince"]), default=None)
        return {k: last[k] for k in ("class", "reason", "emergencySince")} if last else None
    if cls not in CLASSES:
        raise SystemExit(f"emergency: the class must be one of {', '.join(CLASSES)} (got '{cls}')")
    if not reason or reason != reason.strip() or len(reason) > MAX_REASON or not reason.isprintable():
        raise SystemExit(f"emergency: the reason must be one plain line of 1 to {MAX_REASON} characters")
    if not line:
        raise SystemExit(f"emergency: {version} changes the major or minor number (no earlier {line_name(version)} "
                         "release); only a patch can be an emergency update")
    if changelog is None:
        raise SystemExit(f"emergency: docs/releases/CHANGELOG-{version}.md is missing")
    problems = changelog_problems(changelog)
    if problems:
        raise SystemExit("emergency: the changelog may hold critical fixes only:\n  " + "\n  ".join(problems))
    return {"class": cls, "reason": reason, "emergencySince": version}


def published() -> dict[str, dict | None]:
    def get(url: str) -> bytes:
        req = urllib.request.Request(url, headers={"User-Agent": "release-tool"})
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.read()
    out: dict[str, dict | None] = {}
    for page in range(1, 20):
        batch = json.loads(get(f"https://api.github.com/repos/{REPO}/releases?per_page=100&page={page}"))
        for rel in batch:
            version = rel["tag_name"].removeprefix("v")
            if rel["draft"] or not VERSION_RE.match(version):
                continue
            url = next((a["browser_download_url"] for a in rel["assets"] if a["name"] == MARK), None)
            mark = json.loads(get(url)) if url else None
            if mark and mark.get("version") != version:
                raise SystemExit(f"emergency: {url} is for {mark.get('version')}")
            out[version] = mark
        if len(batch) < 100:
            break
    return out


def changelog_of(version: str) -> str | None:
    p = ROOT / "docs" / "releases" / f"CHANGELOG-{version}.md"
    return p.read_text(encoding="utf-8") if p.is_file() else None


def planned(version: str, on: bool, cls: str, reason: str) -> dict | None:
    return plan(version, on, cls, reason, published(), changelog_of(version))


def make_command(br_sign: Path, update_json: Path, mark: dict) -> list[str]:
    return [str(br_sign), "emergency", "--update", str(update_json), "--class", mark["class"], "--reason",
            mark["reason"], "--since", mark["emergencySince"], "--out", str(update_json.parent)]


def file_problems(folder: Path, mark: dict | None) -> list[str]:
    p = folder / MARK
    if mark is None:
        return [f"{MARK} is there, but this release is not an emergency"] if p.exists() else []
    if not p.is_file():
        return [f"{MARK} is missing ({mark})"]
    got = json.loads(p.read_bytes())
    return [f"{MARK} has {k} '{got.get(k)}', expected '{v}'" for k, v in mark.items() if got.get(k) != v]


def _self_test() -> None:
    def refused(*args) -> str:
        try:
            plan(*args)
        except SystemExit as e:
            return str(e.code)
        raise AssertionError(f"accepted {args}")
    good = "# BetterRecall 0.8.1\n\nText.\n\n## Critical fixes\n\n- **privacy** Hidden programs were saved.\n\n## Checked\n\n- Suite\n"
    why = "Screens of hidden programs were saved"
    first = {"0.8.0-beta": None, "0.7.1-beta": None}
    mark = {"class": "privacy", "reason": why, "emergencySince": "0.8.1-beta"}
    assert plan("0.8.1-beta", True, "privacy", why, first, good) == mark
    assert plan("0.8.1-beta", False, "", "", first, None) is None, "off by default"
    full = {**mark, "format": 1, "version": "0.8.1-beta", "updateSha256": "0" * 64}
    later = {**first, "0.8.1-beta": full}
    assert plan("0.8.2-beta", False, "", "", later, None) == mark, "a later release of the line carries the mark on"
    assert plan("0.8.3-beta", False, "", "", {**later, "0.8.2-beta": None}, None) == mark, "a gap does not lose it"
    assert plan("0.9.0-beta", False, "", "", later, None) is None, "a new minor version starts without it"
    assert plan("0.8.2-beta", True, "security", "x", later, good)["emergencySince"] == "0.8.2-beta"
    assert "class" in refused("0.8.1-beta", True, "", why, first, good)
    assert "class" in refused("0.8.1-beta", True, "speed", why, first, good)
    for bad in ("", " x", "a\nb", "x" * 121):
        assert "reason" in refused("0.8.1-beta", True, "privacy", bad, first, good), repr(bad)
    assert "patch" in refused("0.9.0-beta", True, "privacy", why, first, good)
    assert "patch" in refused("0.8.0-beta", True, "privacy", why, first, good)
    assert "missing" in refused("0.8.1-beta", True, "privacy", why, first, None)
    assert "not marked" in refused("0.8.1-beta", False, "privacy", "", first, None)
    for extra in ("## New features\n", "## Critical fixes\n- Faster search\n",
                  "### Small things\n", "## Critical fixes\n1. Something else\n"):
        assert "critical fixes only" in refused("0.8.1-beta", True, "privacy", why, first, good + extra), extra
    assert changelog_problems("# x\n") and changelog_problems("- **privacy** above the heading\n" + good)
    assert version_key("0.8.0-beta") < version_key("0.8.0-beta.2") < version_key("0.8.0-beta.10") < version_key("0.8.0")
    print("release_emergency self-test ok")


if __name__ == "__main__":
    if len(sys.argv) > 1:
        raise SystemExit(__doc__)
    _self_test()
