# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Rules for emergency.json, the mark that makes installed copies take a patch at once (docs/procedures/release-procedure.md).

Used by ci_release.py (makes the unsigned mark in release-pack) and ci_sign.py (checks it before it is signed).

Without arguments: checks the rules against made-up releases.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path
from typing import Callable

ROOT = Path(__file__).resolve().parent.parent
REPO = "Celarvel/BetterRecall"
MARK = "emergency.json"
SIGS = ("emergency.pq.sig.json", "emergency.sig.json")
CLASSES = ("privacy", "data-loss", "security", "other-critical")
MAX_REASON = 120
MAX_FILE = 64 * 1024
MAX_LIST = 32 * 1024 * 1024
HIDDEN = ((0x00, 0x1F), (0x7F, 0x9F), (0xAD, 0xAD), (0x600, 0x605), (0x61C, 0x61C), (0x6DD, 0x6DD), (0x70F, 0x70F),
          (0x890, 0x891), (0x8E2, 0x8E2), (0x180E, 0x180E), (0x200B, 0x200F), (0x2028, 0x202E), (0x2060, 0x206F),
          (0xFEFF, 0xFEFF), (0xFFF0, 0xFFFB), (0x110BD, 0x110BD), (0x110CD, 0x110CD), (0x13430, 0x1343F),
          (0x1BCA0, 0x1BCA3), (0x1D173, 0x1D17A), (0xE0000, 0xE0FFF))
FIXES = "Critical fixes"
CHECKED = "Checked"
RELEASES = f"https://github.com/{REPO}/releases/download/"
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


def reason_problem(reason: str) -> str | None:
    """The same rules as EmergencyManifest::validate in br-integrity; both self-tests hold the same examples."""
    units = len(reason.encode("utf-16-le", "surrogatepass")) // 2
    if not reason or reason != reason.strip() or units > MAX_REASON or not reason.isprintable() \
            or any(lo <= ord(c) <= hi for c in reason for lo, hi in HIDDEN):
        return f"the reason must be one plain line of 1 to {MAX_REASON} characters (an emoji counts as 2 or more)"
    if "://" in reason or "www." in reason.lower():
        return "the reason must not hold a web address"
    return None


def changelog_problems(text: str) -> list[str]:
    """Allowed: one title, one paragraph of intro, `## Critical fixes` with tagged bullets, `## Checked` with one paragraph."""
    problems, section, seen, fixes = [], "", [], 0
    paragraphs = {"intro": 0, CHECKED: 0}
    after_blank, in_fix = True, False
    for n, line in enumerate(text.splitlines(), 1):
        def bad(why: str) -> None:
            problems.append(f"line {n}: {why}: '{line.strip()[:60]}'")
        if not line.strip():
            after_blank = True
            continue
        starts, after_blank = after_blank, False
        if not section:
            if re.match(r"^# \S", line):
                section, after_blank = "intro", True
                continue
            bad("the first line must be the title '# ...'")
            section = "intro"
        if line.lstrip().startswith("#"):
            in_fix, name = False, line[3:].strip() if line.startswith("## ") else ""
            if name not in (FIXES, CHECKED):
                bad(f"only the headings '## {FIXES}' and '## {CHECKED}' are allowed")
            elif name in seen or (name == FIXES and seen):
                bad(f"'## {FIXES}' comes first, and each heading only once")
            seen.append(name)
            section, after_blank = name or "other", True
        elif section == FIXES:
            if BULLET_RE.match(line):
                fixes, in_fix = fixes + 1, True
            elif not (in_fix and re.match(r"^ {2,3}[^\s#|<>=*+`~-]", line) and "|" not in line
                      and not re.match(r"^\s*\d+[.)]\s", line)):
                bad(f"not '- **{'|'.join(CLASSES)}** ...'")
        elif section in paragraphs:
            if re.match(r"^(\s|[-*+_#|<>=`~]|\d+[.)]\s)", line) or "|" in line:
                bad("only plain text is allowed here")
            elif starts:
                paragraphs[section] += 1
                if paragraphs[section] > 1:
                    bad("only one paragraph is allowed here")
        else:
            bad("text under a heading that is not allowed")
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
    problem = reason_problem(reason)
    if problem:
        raise SystemExit(f"emergency: {problem}")
    if not line:
        raise SystemExit(f"emergency: {version} changes the major or minor number (no earlier {line_name(version)} "
                         "release); only a patch can be an emergency update")
    last = max(line, key=version_key)
    if version_key(version)[2] <= version_key(last)[2]:
        raise SystemExit(f"emergency: {version} does not raise the patch number of {last}; only a higher patch number "
                         "can be an emergency update")
    if changelog is None:
        raise SystemExit(f"emergency: docs/releases/CHANGELOG-{version}.md is missing")
    problems = changelog_problems(changelog)
    if problems:
        raise SystemExit("emergency: the changelog may hold critical fixes only:\n  " + "\n  ".join(problems))
    return {"class": cls, "reason": reason, "emergencySince": version}


def get(url: str, limit: int) -> bytes:
    req = urllib.request.Request(url, headers={"User-Agent": "release-tool"})
    token = os.environ.get("GH_TOKEN", "").strip()
    if token and url.startswith("https://api.github.com/"):
        req.add_unredirected_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            data = r.read(limit + 1)
    except urllib.error.HTTPError as e:
        if e.code == 429 or (e.code == 403 and (e.headers.get("X-RateLimit-Remaining") == "0" or e.headers.get("Retry-After"))):
            raise SystemExit("emergency: GitHub's limit for requests is used up"
                             + ("" if token else "; set GH_TOKEN to get a higher one") + ", or try again in an hour") from None
        raise SystemExit(f"emergency: GitHub answered {e.code} for {url}"
                         + (" (is GH_TOKEN still valid?)" if e.code == 401 else "")) from None
    except urllib.error.URLError as e:
        raise SystemExit(f"emergency: {url} could not be read: {e.reason}") from None
    if len(data) > limit:
        raise SystemExit(f"emergency: {url} is larger than {limit} bytes")
    return data


def release_trust(folder: Path) -> tuple[Path, Path]:
    import argparse
    import ci_release
    ci_release.cmd_trust(argparse.Namespace(kind="release", out=str(folder)))
    return folder / "trust-pq", folder / "trust"


def checked_mark(version: str, files: dict[str, bytes], br_sign: Path, trust: tuple[Path, Path], work: Path) -> dict:
    """The mark of a published release, only if the release key signed it for the update.json next to it."""
    folder = work / version
    folder.mkdir(parents=True)
    for name, data in files.items():
        (folder / name).write_bytes(data)
    env = {k: v for k, v in os.environ.items() if k not in ("BR_SIGN_PASSPHRASE", "GH_TOKEN")}
    r = subprocess.run([str(br_sign), "verify-file", str(folder / MARK), "--kind", "emergency", "--trust", str(trust[0]),
                        "--classic-trust", str(trust[1]), "--version", version], env=env, capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f"emergency: the {MARK} of the published release {version} is not signed with the release key for "
                         f"its update.json; look at that release on GitHub before you sign anything: {r.stderr.strip()}")
    return json.loads(files[MARK])


def published(version: str, carry: bool, br_sign: Callable[[], Path],
              trust_of: Callable[[Path], tuple[Path, Path]] = release_trust) -> dict[str, dict | None]:
    """Every published version, with its verified mark if `carry` is set and the mark could go on to `version`."""
    out: dict[str, dict | None] = {}
    marked: dict[str, dict[str, str]] = {}
    for page in range(1, 20):
        batch = json.loads(get(f"https://api.github.com/repos/{REPO}/releases?per_page=100&page={page}", MAX_LIST))
        for rel in batch:
            v = rel["tag_name"].removeprefix("v")
            if rel["draft"] or not VERSION_RE.match(v):
                continue
            out[v] = None
            urls = {a["name"]: a["browser_download_url"] for a in rel["assets"]}
            if carry and MARK in urls and same_line(v, version) and version_key(v) < version_key(version):
                marked[v] = urls
        if len(batch) < 100:
            break
    if not marked:
        return out
    with tempfile.TemporaryDirectory(dir=os.environ.get("BR_TEST_TMP") or None) as tmp:
        trust = trust_of(Path(tmp, "chains"))
        for v, urls in marked.items():
            files = {}
            for name in ("update.json", MARK, *SIGS):
                url = urls.get(name, "")
                if not url.startswith(RELEASES):
                    raise SystemExit(f"emergency: the published release {v} has {MARK} but no {name}; look at it on GitHub")
                files[name] = get(url, MAX_FILE)
            out[v] = checked_mark(v, files, br_sign(), trust, Path(tmp, "marks"))
    return out


def changelog_of(version: str) -> str | None:
    p = ROOT / "docs" / "releases" / f"CHANGELOG-{version}.md"
    return p.read_text(encoding="utf-8") if p.is_file() else None


def planned(version: str, on: bool, cls: str, reason: str, br_sign: Callable[[], Path]) -> dict | None:
    return plan(version, on, cls, reason, published(version, not on, br_sign), changelog_of(version))


def confirm_carried(version: str, mark: dict, ask: Callable[[str], str] | None = None) -> None:
    print(f"{version} was not started with --emergency, but an earlier release of this line is marked. Carried on:\n"
          f"  since {mark['emergencySince']}, class {mark['class']}, reason shown to users: {mark['reason']}", flush=True)
    if ask is None and not sys.stdin.isatty():
        raise SystemExit("emergency: a carried mark needs your yes in a terminal; nothing was signed")
    if (ask or input)(f"Type {mark['emergencySince']} to sign this mark for {version}: ").strip() != mark["emergencySince"]:
        raise SystemExit("emergency: the carried mark was not confirmed; nothing was signed")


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
    good = ("# BetterRecall 0.8.1\n\nText.\n\n## Critical fixes\n\n- **privacy** Hidden programs were saved.\n"
            "  Only with two screens.\n\n## Checked\nFull test suite and an update from 0.8.0.\n")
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
    for bad in REFUSED_REASONS:
        assert "reason" in refused("0.8.1-beta", True, "privacy", bad, first, good), repr(bad)
    for ok in ("x" * 120, "\U0001F512" * 60, "Größe, 日本語, e.g. a \"quoted\" word"):
        assert reason_problem(ok) is None, repr(ok)
    assert "patch" in refused("0.9.0-beta", True, "privacy", why, first, good)
    assert "patch" in refused("0.8.0-beta", True, "privacy", why, first, good)
    assert "missing" in refused("0.8.1-beta", True, "privacy", why, first, None)
    assert "not marked" in refused("0.8.1-beta", False, "privacy", "", first, None)
    assert "patch number" in refused("0.8.0", True, "privacy", why, first, good), "review 6: a new suffix is no patch"
    assert "patch number" in refused("0.8.1", True, "privacy", why, later, good), "review 6"
    for extra in ("## New features\n", "## Critical fixes\n- Faster search\n", "### Small things\n",
                  "## Critical fixes\n1. Something else\n", "\nSearch is faster too.\n", "\n- Faster search\n",
                  "#### Small things\n", "# Another title\n", "\n| New | Yes |\n", "\n**New:** faster search\n",
                  "\n<b>New</b>\n", "\n    faster search\n", "\nNew\n---\n"):
        assert "critical fixes only" in refused("0.8.1-beta", True, "privacy", why, first, good + extra), \
            f"review 3: {extra!r} is not a critical fix and passed"
    for old, new in (("Text.", "Text.\n\nSearch is faster."), ("Text.", "- Faster search"), ("Text.", "a | b"),
                     ("# BetterRecall 0.8.1\n", ""), ("  Only with two screens.", "Search is faster."),
                     ("  Only with two screens.", "  - Faster search"), ("  Only with two screens.", "\nMore."),
                     ("## Critical fixes", "## Checked\n\nSuite.\n\n## Critical fixes")):
        assert changelog_problems(good.replace(old, new)), f"review 3: {new!r}"
    assert changelog_problems(good) == [] and changelog_problems(good.replace("\n", "\r\n")) == []
    assert changelog_problems("# x\n") and changelog_problems("- **privacy** above the heading\n" + good)
    assert version_key("0.8.0-beta") < version_key("0.8.0-beta.2") < version_key("0.8.0-beta.10") < version_key("0.8.0")
    _test_published(mark, full)
    print("release_emergency self-test ok")


REFUSED_REASONS = ("", " x", "a\nb", "x" * 121, "\U0001F512" * 61, "See https://example.com", "Go to WWW.example.com",
                   "a\u200bb", "a\u202eb", "a\u2060b", "a\u00adb", "a\u061cb", "a\U000E0041b", "a\x7fb", "a\ufff9b")


def _test_published(mark: dict, full: dict) -> None:
    import types
    g = globals()
    saved = {k: g[k] for k in ("get", "subprocess", "urllib")}
    host = RELEASES.removesuffix("download/")
    names = ("update.json", MARK, *SIGS)

    def rel(version: str, assets: tuple = names, base: str = RELEASES) -> dict:
        return {"tag_name": f"v{version}", "draft": False,
                "assets": [{"name": n, "browser_download_url": f"{base}v{version}/{n}"} for n in assets]}

    def refused(fn, *args) -> str:
        try:
            fn(*args)
        except SystemExit as e:
            return str(e.code)
        raise AssertionError(f"accepted {args}")
    releases = [rel("0.8.1-beta"), rel("0.8.0-beta", ("update.json",)), rel("0.7.1-beta")]
    read, runs = [], []

    def fake_get(url: str, _limit: int) -> bytes:
        read.append(url)
        return json.dumps(releases if "api.github.com" in url else full).encode()

    def look(version: str, carry: bool = True) -> dict:
        return published(version, carry, lambda: Path("br-sign"), lambda d: (d, d))
    answer = types.SimpleNamespace(returncode=0, stderr="")
    try:
        g["get"] = fake_get
        g["subprocess"] = types.SimpleNamespace(run=lambda cmd, **kw: (runs.append((cmd, kw)), answer)[1])
        assert plan("0.8.2-beta", False, "", "", look("0.8.2-beta"), None) == mark
        assert len(runs) == 1 and runs[0][0][1] == "verify-file" and "emergency" in runs[0][0] and "0.8.1-beta" in runs[0][0]
        assert not any("0.7.1" in u for u in read), "a mark of another line is not even read"
        look("0.8.2-beta", carry=False)
        look("0.9.0-beta")
        assert len(runs) == 1
        answer.returncode, answer.stderr = 1, "no valid signature"
        assert "not signed with the release key" in refused(look, "0.8.2-beta"), \
            "review 2: a mark planted with GitHub access and no key was carried on and signed"
        answer.returncode = 0
        for assets in (("update.json", MARK), (MARK, *SIGS)):
            releases[0] = rel("0.8.1-beta", assets)
            assert "has emergency.json but no" in refused(look, "0.8.2-beta"), "review 2"
        releases[0] = rel("0.8.1-beta", base="https://example.com/")
        assert "but no update.json" in refused(look, "0.8.2-beta"), "review 2: only files of this repository count"
        g["get"] = saved["get"]

        seen = []

        def answering(code: int, headers: dict):
            def urlopen(req, timeout):
                seen.append(req)
                raise urllib.error.HTTPError(req.full_url, code, "x", headers, None)
            return types.SimpleNamespace(request=types.SimpleNamespace(Request=urllib.request.Request, urlopen=urlopen),
                                         error=urllib.error)
        real = urllib
        token = os.environ.get("GH_TOKEN")
        os.environ["GH_TOKEN"] = "secret-of-the-test"
        try:
            for url, code, headers, want in (
                    ("https://api.github.com/x", 403, {"X-RateLimit-Remaining": "0"}, "limit for requests"),
                    ("https://api.github.com/x", 429, {}, "limit for requests"),
                    ("https://api.github.com/x", 403, {}, "answered 403"), (host, 404, {}, "answered 404")):
                g["urllib"] = answering(code, headers)
                said = refused(get, url, 1)
                g["urllib"] = real
                assert want in said and "secret" not in said, f"review 5: {said}"
                sent = seen.pop().get_header("Authorization")
                assert (sent == "Bearer secret-of-the-test") == ("api." in url), "review 5: the token goes to the API only"
        finally:
            os.environ.pop("GH_TOKEN")
            if token is not None:
                os.environ["GH_TOKEN"] = token
        confirm_carried("0.8.2-beta", mark, lambda _: mark["emergencySince"])
        assert "not confirmed" in refused(confirm_carried, "0.8.2-beta", mark, lambda _: ""), "review 2"
        stdin, sys.stdin = sys.stdin, types.SimpleNamespace(isatty=lambda: False)
        try:
            assert "in a terminal" in refused(confirm_carried, "0.8.2-beta", mark), "review 2: no terminal, no signature"
        finally:
            sys.stdin = stdin
    finally:
        g.update(saved)


if __name__ == "__main__":
    if len(sys.argv) > 1:
        raise SystemExit(__doc__)
    _self_test()
