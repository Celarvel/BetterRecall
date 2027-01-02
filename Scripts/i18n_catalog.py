# UI translation catalogs for br-ui (0.4.5).
#
#   python -I -X utf8 Scripts/i18n_catalog.py extract     -> rust/crates/br-ui/locales/keys.json
#   python -I -X utf8 Scripts/i18n_catalog.py check       -> every locale has every key, same {n} and line breaks
#   python -I -X utf8 Scripts/i18n_catalog.py delta OUT   -> keys missing from any locale, with context, to OUT (JSON)
#   python -I -X utf8 Scripts/i18n_catalog.py merge DIR   -> merges DIR/<code>.json (English -> text) into the locales
#   python -I -X utf8 Scripts/i18n_catalog.py prune       -> drops locale keys that are no longer in keys.json
#
#   python -I -X utf8 Scripts/i18n_catalog.py setup-check | setup-delta OUT | setup-merge DIR | setup-prune
#                                                         -> the same for Setup (br-installer/locales; keys are read from
#                                                            br-installer/src/strings.rs and assets/tour/tour.json)
#
#   python -I -X utf8 Scripts/i18n_catalog.py agent-check | agent-merge DIR | agent-prune
#                                                         -> the same for the agent's notifications (br-agent/locales; keys.json
#                                                            there is kept by hand: a new notification text needs a line in it)
#
# Keys are the English strings: every literal passed to tr/trf/trn, every UI-looking literal in
# br-ui (static tables are translated where shown), format!() strings as {0},{1}..., and the
# br-contracts labels br-ui shows (edition feature labels, MCP tool titles, MCP approval prompt). Non-UI literals
# that slip in are harmless: translators copy them unchanged.
#
# locales/en.json (0.8.0) holds the English text that is shown where it differs from its key.
import json
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
UI = os.path.join(ROOT, "rust", "crates", "br-ui")
SRC = os.path.join(UI, "src")
LOC = os.path.join(UI, "locales")
CONTRACTS = os.path.join(ROOT, "rust", "crates", "br-contracts", "src")
SETUP = os.path.join(ROOT, "rust", "crates", "br-installer")
AGENT = os.path.join(ROOT, "rust", "crates", "br-agent")
CODES = ["ja", "ko", "de", "zh-CN", "es", "fr", "pt-BR", "vi", "ru"]
SKIP_FILES = {os.path.join("mock", "access.rs"), os.path.join("mock", "agent.rs"), os.path.join("mock", "mod.rs"), "short_search.rs"}
SKIP_CALLS = ("assert", "assert_eq", "assert_ne", "eprintln", "panic", "unreachable", "env", "w", "json",
              "matches", "writeln", "write", "debug_assert", "include_str")


def lex(text):
    """(line, value, text before) for every string literal outside comments."""
    i, n, line = 0, len(text), 1
    while i < n:
        c = text[i]
        if c == "\n":
            line += 1
            i += 1
            continue
        if text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j
            continue
        if text.startswith("/*", i):
            j = text.find("*/", i + 2)
            line += text[i:j + 2].count("\n")
            i = j + 2
            continue
        m = re.match(r'b?r(#*)"', text[i:i + 10])
        if m and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
            hashes = m.group(1)
            start = i + len(m.group(0))
            end = text.find('"' + hashes, start)
            yield line, text[start:end], text[max(0, i - 80):i]
            line += text[i:end].count("\n")
            i = end + 1 + len(hashes)
            continue
        if c == "'":
            m = re.match(r"'(\\.|\\u\{[0-9a-fA-F]+\}|[^\\'])'", text[i:i + 12])
            i += len(m.group(0)) if m else 1
            continue
        if c == '"':
            j, buf = i + 1, []
            while text[j] != '"':
                if text[j] == "\\":
                    e = text[j + 1]
                    if e == "n":
                        buf.append("\n")
                        j += 2
                    elif e == "t":
                        buf.append("\t")
                        j += 2
                    elif e == "u":
                        k = text.index("}", j)
                        buf.append(chr(int(text[j + 3:k], 16)))
                        j = k + 1
                    elif e == "\n":
                        j += 2
                        while text[j] in " \t\r\n":
                            j += 1
                    else:
                        buf.append(e)
                        j += 2
                else:
                    buf.append(text[j])
                    j += 1
            yield line, "".join(buf), text[max(0, i - 80):i]
            line += text[i:j].count("\n")
            i = j + 1
            continue
        i += 1


ID = re.compile(r"^[A-Za-z0-9_.\-/:#@%+]*$")


def looks_ui(s):
    t = s.strip()
    if len(t) < 2 or not re.search(r"[A-Za-z]{2}", t):
        return False
    if t.startswith(("http", "\\\\", "C:", "%", "Segoe", "#", "{:", "--")):
        return False
    if re.search(r"\.(exe|json|dll|db|onnx|txt|log|png|mp4|ps1|toml|md)\b", t) and " " not in t:
        return False
    if ID.match(t):
        if not re.match(r"^[A-Z][a-z]+$|^[A-Z]{2,5}$", t) or t in ("Some", "None", "Ok", "Err", "Self"):
            return False
    if re.match(r"^[a-z_]+(\.[a-zA-Z_]+)+$", t):
        return False
    if "\\" in t and " " not in t:
        return False
    return True


def positional(s):
    k = [0]

    def rep(m):
        if m.group(0) in ("{{", "}}"):
            return m.group(0)[0]
        r = "{%d}" % k[0]
        k[0] += 1
        return r

    return re.sub(r"\{\{|\}\}|\{[^{}]*\}", rep, s)


def strip_test_mods(text):
    """Blanks every `#[cfg(test)] mod x { ... }` (keeps line numbers); code after it stays."""
    out, pos = [], 0
    for m in re.finditer(r"#\[cfg\(test\)\]\s*mod \w+\s*\{", text):
        if m.start() < pos:
            continue
        depth, j = 1, m.end()
        while j < len(text) and depth:
            depth += {"{": 1, "}": -1}.get(text[j], 0)
            j += 1
        out.append(text[pos:m.start()])
        out.append(re.sub(r"[^\n]", " ", text[m.start():j]))
        pos = j
    out.append(text[pos:])
    return "".join(out)


def extract():
    items = {}

    def add(key, ref, ctx):
        it = items.setdefault(key, {"en": key, "refs": [], "code": ctx})
        if len(it["refs"]) < 3:
            it["refs"].append(ref)

    for root, _, files in os.walk(SRC):
        for f in files:
            if not f.endswith(".rs"):
                continue
            p = os.path.join(root, f)
            rel = os.path.relpath(p, SRC)
            if f == "tests.rs" or f.endswith("_tests.rs") or f == "i18n.rs":
                continue
            only_tr = rel in SKIP_FILES
            text = open(p, encoding="utf-8").read().replace("\r\n", "\n")
            text = strip_test_mods(text)
            lines = text.split("\n")
            for ln, val, before in lex(text):
                ref = f"{rel.replace(os.sep, '/')}:{ln}"
                ctx = lines[ln - 1].strip()[:200]
                if re.search(r"\b(tr|trf)\(\s*$", before) or re.search(r"\btrn\([^()]*,\s*$", before):
                    add(val, ref, ctx)
                    continue
                if only_tr:
                    continue
                call = re.search(r"([a-z_]+)!\(\s*$", before)
                if call and call.group(1) in SKIP_CALLS:
                    continue
                if re.search(r"\.(expect|read_as|id|key_context|on_action|with_id)\(\s*$|ElementId::", before):
                    continue
                if re.search(r"\bsend_(main|media)_raw\(\s*(&\s*format!\(\s*)?$", before):
                    continue
                if re.search(r"\bLog::[a-z_]+\(\s*(&\s*format!\(\s*)?$", before):
                    continue
                if not looks_ui(val):
                    continue
                add(positional(val) if re.search(r"format!\(\s*$", before) else val, ref, ctx)
    ed = open(os.path.join(CONTRACTS, "edition.rs"), encoding="utf-8").read()
    body = ed[ed.index("pub fn label(self)"):]
    body = body[:body.index("\n    }\n") if "\n    }\n" in body else len(body)]
    for m in re.finditer(r'=> "([^"]+)"', body):
        add(m.group(1), "br-contracts/edition.rs", "Feature::label")
    wiki = os.path.join(ROOT, "docs", "userguide")
    for name in sorted(os.listdir(wiki)):
        m = re.search(r"^group: (.+)$", open(os.path.join(wiki, name), encoding="utf-8").read(), re.M) if name.endswith(".md") else None
        if m:
            add(m.group(1).strip(), f"docs/userguide/{name}", "group of the user guide")
    mt = open(os.path.join(CONTRACTS, "mcp_tools.rs"), encoding="utf-8").read()
    for m in re.finditer(r'\bt\(\s*"[^"]*",\s*"[^"]*",\s*"([^"]+)"', mt):
        add(m.group(1), "br-contracts/mcp_tools.rs", "McpToolDef.title")
    for m in re.finditer(r'\bt\([^)]*McpApproval::Ask\w*,\s*"([^"]+)"', mt):
        add("{0} wants to " + m.group(1), "br-contracts/mcp_tools.rs", "MCP approval prompt: {0} is a program name")
    mp = open(os.path.join(CONTRACTS, "mcp_prompt.rs"), encoding="utf-8").read().replace("\r\n", "\n")
    for ln, val, _ in lex(strip_test_mods(mp)):
        if looks_ui(val):
            add(val, f"br-contracts/mcp_prompt.rs:{ln}", "MCP approval prompt")
    keys = sorted(items.values(), key=lambda x: x["en"])
    with open(os.path.join(LOC, "keys.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump([k["en"] for k in keys], f, ensure_ascii=False, indent=0)
        f.write("\n")
    return keys


def setup_keys():
    text = open(os.path.join(SETUP, "src", "strings.rs"), encoding="utf-8").read().replace("\r\n", "\n")
    text = strip_test_mods(text)
    out = {}
    for ln, val, before in lex(text):
        if re.search(r"format!\(\s*$|WINDOW_TITLE: &str =\s*$", before) or val in ("BetterRecall", "Lite", "https://", "http://"):
            continue
        if looks_ui(val.removesuffix("...")):
            out.setdefault(val, f"strings.rs:{ln}")
    tour = json.load(open(os.path.join(ROOT, "assets", "tour", "tour.json"), encoding="utf-8"))
    for s in tour["slides"]:
        out.setdefault(s["title"], "tour.json slide title")
        out.setdefault(s["text"], "tour.json slide text")
        if s.get("image"):
            out.setdefault(s["alt"], "tour.json picture description")
    return out


def load(code):
    p = os.path.join(LOC, code + ".json")
    return json.load(open(p, encoding="utf-8")) if os.path.exists(p) else {}


def save(code, d):
    with open(os.path.join(LOC, code + ".json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump(dict(sorted(d.items())), f, ensure_ascii=False, indent=1)
        f.write("\n")


def keys():
    if LOC.startswith(SETUP):
        return list(setup_keys())
    return json.load(open(os.path.join(LOC, "keys.json"), encoding="utf-8"))


def ph(s):
    return sorted(re.findall(r"\{\d+\}", s))


def base(k):
    for suf in ("#one", "#few"):
        if k.endswith(suf):
            return k[: -len(suf)]
    return k


def check():
    ks = keys()
    bad = 0
    for code in CODES:
        d = load(code)
        bases = {base(k) for k in d}
        missing = [k for k in ks if k not in d]
        extra = [k for k in bases if k not in set(ks)]
        wrong = [k for k, v in d.items() if ph(base(k)) != ph(v) or base(k).count("\n") != v.count("\n")]
        print(f"{code}: {len(d)} entries, {len(missing)} missing, {len(extra)} extra, {len(wrong)} placeholder/line-break problems")
        for k in (missing[:5] + wrong[:5]):
            print("   ", repr(k)[:100])
        bad += len(missing) + len(extra) + len(wrong)
    d = load("en")
    wrong = [k for k, v in d.items() if k not in set(ks) or ph(k) != ph(v) or k.count("\n") != v.count("\n")]
    print(f"en: {len(d)} new wordings, {len(wrong)} unknown or with placeholder/line-break problems")
    for k in wrong[:5]:
        print("   ", repr(k)[:100])
    bad += len(wrong)
    return bad == 0


def delta(out):
    ks = [{"en": k, "refs": [r], "code": ""} for k, r in setup_keys().items()] if LOC.startswith(SETUP) else extract()
    want = []
    for k in ks:
        if any(k["en"] not in load(c) for c in CODES):
            w = len(k["en"].split())
            kind = "label" if (w <= 4 and not k["en"].rstrip().endswith((".", "?", "!"))) else "text"
            want.append({"en": k["en"], "kind": kind, "where": k["refs"], "code": k["code"]})
    json.dump(want, open(out, "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    print(f"{len(want)} keys missing in at least one locale -> {out}")


def merge(d):
    for code in CODES:
        p = os.path.join(d, code + ".json")
        if not os.path.exists(p):
            print(f"{code}: no file")
            continue
        cur = load(code)
        new = json.load(open(p, encoding="utf-8"))
        cur.update({k: v for k, v in new.items() if isinstance(v, str) and v.strip()})
        save(code, cur)
        print(f"{code}: {len(new)} merged, {len(cur)} total")


def prune():
    ks = set(keys())
    for code in CODES:
        d = load(code)
        kept = {k: v for k, v in d.items() if base(k) in ks}
        save(code, kept)
        print(f"{code}: {len(d) - len(kept)} dropped")


if __name__ == "__main__":
    cmd = sys.argv[1] if len(sys.argv) > 1 else "check"
    if cmd.startswith("setup-") and cmd != "setup-extract":
        cmd = cmd[len("setup-"):]
        LOC = os.path.join(SETUP, "locales")
    if cmd in ("agent-check", "agent-merge", "agent-prune"):
        cmd = cmd[len("agent-"):]
        LOC = os.path.join(AGENT, "locales")
    if cmd == "extract":
        print(f"{len(extract())} keys")
    elif cmd == "check":
        sys.exit(0 if check() else 1)
    elif cmd == "delta":
        delta(sys.argv[2])
    elif cmd == "merge":
        merge(sys.argv[2])
    elif cmd == "prune":
        prune()
    else:
        print(__doc__ or "extract | check | delta OUT | merge DIR | prune")
        sys.exit(2)
