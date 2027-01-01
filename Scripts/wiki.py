#!/usr/bin/env python3
# User guide (docs/userguide): one Markdown file per page, built into the app and the command line by br-wiki/build.rs and usable
# for a website. docs/userguide/ai: the short version of each page for the MCP tool `wiki`. How to write a page: docs/procedures/wiki-writing.md.
# `check` and `text` need cargo: the ASCII text comes from br-wiki.
#   python -I -X utf8 Scripts/wiki.py check        -> every setting, settings page and app page is covered, links work, SUMMARY.md is current
#   python -I -X utf8 Scripts/wiki.py write        -> writes the contents list docs/userguide/SUMMARY.md
#   python -I -X utf8 Scripts/wiki.py text PAGE    -> the page as `betterrecall wiki PAGE` shows it
#   python -I -X utf8 Scripts/wiki.py stamp PAGE.. -> the AI text of the page was written again: puts the hash of the full page into its header
#   python -I -X utf8 Scripts/wiki.py index [OUT]  -> page, title, group, summary, headings, settings and app pages as JSON

import hashlib
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WIKI = os.path.join(ROOT, "docs", "userguide")
AI = os.path.join(WIKI, "ai")
UI = os.path.join(ROOT, "rust", "crates", "br-ui", "src")
FIELDS = {"title", "group", "order", "summary", "pages", "settings", "keys", "related", "source", "draft", "asks"}
MAIL = "mailto:br-feedback@celarvel.com"
CONTROLS = r"^<!-- controls: ([a-z-]+(?:, [a-z-]+)*) -->$"
LISTS = ("pages", "settings", "keys", "related")
# Settings that the guide leaves out on purpose (D-66): docs/system/developer-mode.md is for people who read the source.
NOT_IN_GUIDE = {"developer.mode", "inference.fake", "notifications.show.developerMode"}
NOT_ALLOWED = (
    (r"^#{4,} ", "headings go down to ### only"),
    (r"!\[[^\]]*\]\(", "pictures have no form on the command line"),
    (r"</?[a-zA-Z!][^>]*>", "no HTML; put <placeholders> in `code`"),
    (r"^\s*[*+] ", "list items start with '- '"),
    (r"\*\*\*|__|~~", "only **bold**, *slanted* and `code`"),
    (r"^(-{3,}|\*{3,}|={3,})$", "no lines between parts and no underlined headings"),
    (r"^\[[^\]]+\]:", "links are written in place: [text](page.md)"),
)


def read(*parts):
    with open(os.path.join(*parts), encoding="utf-8") as f:
        return f.read().replace("\r\n", "\n")


def anchor(heading):
    return re.sub(r"[^\w-]", "", heading.lower().replace(" ", "-"))


def load():
    pages, bad = [], []
    for name in sorted(os.listdir(WIKI)):
        if not name.endswith(".md") or name == "SUMMARY.md":
            continue
        text = read(WIKI, name)
        m = re.match(r"---\n(.*?)\n---\n", text, re.S)
        if not m:
            bad.append(f"{name}: no header between --- lines at the top")
            continue
        page = {"id": name[:-3], "body": text[m.end():]}
        for line in m[1].split("\n"):
            key, sep, value = line.partition(":")
            if not sep or key not in FIELDS:
                bad.append(f"{name}: unknown header line {line!r}")
                continue
            page[key] = value.strip()
        for key in LISTS:
            page[key] = [v.strip() for v in page.get(key, "").split(",") if v.strip()]
        for key in ("title", "group", "summary"):
            if not page.get(key):
                bad.append(f"{name}: no {key}")
        if not page.get("order", "").isdigit():
            bad.append(f"{name}: order is not a number")
            page["order"] = "0"
        if page.get("source"):
            page["body"] = read(WIKI, page["source"])
        page["draft"] = page.get("draft") == "true"
        prose = re.sub(r"^```.*?^```", "", page["body"], flags=re.S | re.M)
        page["headings"] = re.findall(r"^## (.+)$", prose, re.M)
        page["anchors"] = re.findall(r"^###? (.+)$", prose, re.M)
        page["prose"] = prose
        page["links"] = re.findall(r"\]\(([^)\s]+)\)", prose)
        pages.append(page)
    pages.sort(key=lambda p: int(p["order"]))
    return pages, bad


def block(text, start, end="\n];"):
    i = text.index(start)
    return text[i:text.index(end, i)]


def flat(d, prefix=""):
    for k, v in d.items():
        if isinstance(v, dict) and v:
            yield from flat(v, prefix + k + ".")
        else:
            yield prefix + k


def app():
    """Setting keys with their label in the app (None: no label), ids of the settings pages and of the app pages."""
    schema = read(UI, "views", "settings_schema.rs")
    consts = dict(re.findall(r'const (\w+): &str = "([^"]*)";', schema + read(UI, "views", "engine_choice.rs")))

    def value(s):
        s = s.strip()
        return s[1:-1] if s.startswith('"') else consts[s.rsplit("::", 1)[-1]]

    keys = {}
    for text in (block(schema, "ALL_SETTINGS: &[SettingDescriptor]"), block(schema, "SHORTCUT_SPECS: &[ShortcutSpec]")):
        rows = re.findall(r"\bkey:\s*([^,\n]+),.*?\blabel:\s*(\"[^\"]*\"|[\w:]+)", text, re.S)
        if len(rows) != len(re.findall(r"\bkey:\s", text)) or not rows:
            sys.exit("wiki.py can't read the settings schema any more: fix app() in Scripts/wiki.py")
        keys.update({value(k): value(label) for k, label in rows})
    hidden = set(re.findall(r'"([^"]+)"', block(schema, "HIDDEN_KEYS: &[&str]")))
    for key in flat(json.loads(read(ROOT, "tests", "fixtures", "contracts", "Settings.json"))):
        keys.setdefault(key, None)
    for key, _ in re.findall(r'\("([^"]+)", "([^"]+)"\)', block(schema, "PAGE_KEYS: &[(&str, &str)]")):
        if not key.endswith("."):
            keys.setdefault(key, None)
    groups = re.findall(r'SettingsNavGroup \{ id: "([^"]+)"', schema)
    groups += [s for s in re.findall(r'\bsub\(\s*"([^"]+)"', block(schema, "SUB_CATEGORIES: &[SubCategory]")) if s not in groups]
    nav = re.findall(r'^\s+"(\w+)" => Self::\w+,$', block(read(UI, "args.rs"), "fn from_nav_id", "\n    }\n"), re.M)
    if not groups or not nav:
        sys.exit("wiki.py can't read the pages of the app any more: fix app() in Scripts/wiki.py")
    gone = NOT_IN_GUIDE - set(keys)
    if gone:
        sys.exit(f"the app has no setting {', '.join(sorted(gone))} any more: take it out of NOT_IN_GUIDE in Scripts/wiki.py")
    return {k: v for k, v in keys.items() if k not in hidden | NOT_IN_GUIDE}, groups, nav


def readme(pages):
    out = ["# BetterRecall user guide", "",
           "The same pages are built into BetterRecall: Settings > User guide. They describe this version of the source code.", "",
           "<!-- Written by Scripts/wiki.py write. Do not edit. -->"]
    group = None
    for p in pages:
        if p["draft"]:
            continue
        if p["group"] != group:
            group = p["group"]
            out += ["", f"## {group}", ""]
        out.append(f"- [{p['title']}]({p.get('source') or p['id'] + '.md'}): {p['summary']}")
    return "\n".join(out) + "\n"


def ascii_text(*page):
    """The text of the command line, from the same code as betterrecall.exe."""
    cmd = ["cargo", "run", "-q", "-p", "br-wiki", "--example", "wiki_text", "--", *page]
    try:
        run = subprocess.run(cmd, cwd=os.path.join(ROOT, "rust"), capture_output=True, encoding="utf-8", errors="replace")
    except OSError as e:
        sys.exit(f"cargo did not start ({e}): the command line text of the user guide needs it")
    if run.returncode:
        sys.exit(run.stderr.strip() or "br-wiki failed")
    return run.stdout


def check_structure(name, text, bad):
    """What a reader loses without a message: cells, headings without text, open code blocks."""
    lines, plain, fence = text.split("\n"), [], 0
    for n, line in enumerate(lines, 1):
        if line.lstrip().startswith("```"):
            fence = 0 if fence else n
            plain.append("```")
        else:
            plain.append("x" if fence else re.sub(r"`[^`]*`", "`x`", line))
    if fence:
        bad.append(f"{name}: the code block that starts with {lines[fence - 1].strip()!r} has no end")
    cells = lambda line: len(re.sub(r"\\\|", "x", line).strip().strip("|").split("|"))
    head, in_list = None, False
    for line in plain:
        if line.startswith("|"):
            head = head or cells(line)
            if cells(line) != head:
                bad.append(f"{name}: {line[:50]!r}: the row has {cells(line)} cells, the head {head}")
        else:
            head = None
        if re.match(r"\s*(- |\d+\. )", line):
            in_list = True
        elif line.strip() and not line.startswith(" "):
            in_list = False
        if re.match(r"    |\t", line) and not in_list:
            bad.append(f"{name}: {line.strip()[:50]!r}: code stands between ``` lines, not behind 4 spaces")
    heads = [(i, len(m[1]), m[2]) for i, m in ((i, re.match(r"(#+) (.+)", line)) for i, line in enumerate(plain)) if m]
    for k, (i, level, title) in enumerate(heads):
        after = heads[k + 1] if k + 1 < len(heads) else (len(plain), 0, "")
        if level > 1 and after[1] <= level and not "".join(plain[i + 1:after[0]]).strip():
            bad.append(f"{name}: nothing stands below the heading {title!r}")
    names = [anchor(title) for _, level, title in heads if level > 1]
    bad += [f"{name}: the heading {n!r} is there more than once" for n in sorted({n for n in names if names.count(n) > 1})]


SHOWN_IN = {"capture.intervalMs": 1000, "ipc.maxPauseS": 3600}
ONE_SWITCH = {
    "notifications.show.captureStalled", "notifications.show.ocrDropped",
    "notifications.show.fallbackWhisper", "notifications.show.fallbackDevice", "notifications.show.fallbackOther",
}


def says(value, text):
    """Whether a default of Settings.json is what the text names."""
    if isinstance(value, bool):
        return text.lower() == ("on" if value else "off")
    if isinstance(value, (int, float)):
        try:
            return float(text.replace(",", "")) == value
        except ValueError:
            return False
    return text in ((value, f"`{value}`") if value else ("empty", "none", "off")) if isinstance(value, str) else True


def default_of(key):
    if key.startswith("notifications.show."):
        return True
    value = json.loads(read(ROOT, "tests", "fixtures", "contracts", "Settings.json"))
    for part in key.split("."):
        value = value[part]
    return value / SHOWN_IN[key] if key in SHOWN_IN else value


def check_defaults(p, keys, bad):
    for key in p["keys"]:
        label = keys.get(key)
        item = label and re.search(rf"^- \*\*{re.escape(label)}\*\*.*$", p["body"], re.M)
        if not item or re.match(r"- \*\*[^*]+\*\* and \*\*", item[0]):
            continue
        value = default_of(key)
        if isinstance(value, bool):
            named = re.findall(r"\b(on|off) by default", item[0])
        elif isinstance(value, (int, float)):
            named = re.findall(r"[Dd]efault is (\d[\d.,]*\d|\d)", item[0]) + re.findall(r"(?<![\d.,])(\d[\d.,]*\d|\d)(?: [A-Za-z]+){0,3} by default", item[0])
        else:
            continue
        for text in named:
            if not says(value, text):
                bad.append(f"{p['id']}.md: **{label}**: the text names the default {text}, the app has {json.dumps(value)}")


def check_groups(shown, bad):
    arms = block(read(UI, "views", "help.rs"), "match page.id {", "\n    }\n")
    glyphs = {name: icon for ids, icon in re.findall(r'^\s+("[^=]+") => (\w+),$', arms, re.M) for name in re.findall(r'"([^"]+)"', ids)}
    used = {}
    for p in shown:
        icon = glyphs.pop(p["id"], None)
        if not icon:
            bad.append(f"{p['id']}.md: no icon: add the page to page_glyph in br-ui/src/views/help.rs")
        elif (p["group"], icon) in used:
            bad.append(f"{p['id']}.md: has the icon {icon} of {used[p['group'], icon]}.md in the same group: choose another in page_glyph")
        used[p["group"], icon] = p["id"]
    bad += [f"page_glyph in br-ui/src/views/help.rs names {name!r}, which is no page" for name in glyphs]
    names = {f: json.loads(read(UI, "..", "locales", f)) for f in os.listdir(os.path.join(UI, "..", "locales")) if f.endswith(".json") and f != "en.json"}
    order = [p["group"] for p in shown]
    for group in dict.fromkeys(order):
        missing = [f.removesuffix(".json") for f in sorted(names) if group not in names[f]]
        if missing:
            bad.append(f"the group {group!r} is not in br-ui/locales: {', '.join(missing)}: run python Scripts/i18n_catalog.py extract, then delta and merge")
        at = [i for i, g in enumerate(order) if g == group]
        if at[-1] - at[0] >= len(at):
            bad.append(f"the pages of the group {group!r} do not stand together: change 'order:'")


def check_controls(p, bad):
    """Live controls of the window: known names above the steps that every other reader gets."""
    known = re.findall(r'"([^"]+)"', block(read(ROOT, "rust", "crates", "br-wiki", "src", "markdown.rs"), "CONTROLS: &[&str]", ";\n"))
    lines = p["prose"].split("\n")
    for i, line in enumerate(lines):
        m = re.match(CONTROLS, line)
        if not m:
            continue
        bad += [f"{p['id']}.md: the window has no control {name!r}, only {', '.join(known)}" for name in m[1].split(", ") if name not in known]
        if not re.match(r"1\. ", lines[i + 1] if i + 1 < len(lines) else ""):
            bad.append(f"{p['id']}.md: numbered steps must stand directly below {line!r}: other readers see them instead of the controls")


def check_asks(p, bad):
    """Example questions for the search by meaning: 3 to 10, each once, with the name of a section that exists."""
    asks = [q.strip() for q in p.get("asks", "").split("|") if q.strip()]
    if not 3 <= len(asks) <= 10:
        bad.append(f"{p['id']}.md: {len(asks)} example questions in 'asks:', 3 to 10 are needed (docs/procedures/wiki-writing.md)")
    known, seen = {anchor(h) for h in p["anchors"]}, set()
    for ask in asks:
        section, question = re.match(r"(?:#(\S+)\s+)?(.*)", ask).groups()
        if section and section not in known:
            bad.append(f"{p['id']}.md: 'asks:' names the section #{section}, which the page does not have")
        if question.lower() in seen:
            bad.append(f"{p['id']}.md: 'asks:' has {question!r} twice")
        seen.add(question.lower())


def check_markdown(p, bad):
    check_structure(p["id"] + ".md", p["body"], bad)
    check_controls(p, bad)
    check_asks(p, bad)
    prose = re.sub(r"`[^`\n]*`", "`x`", re.sub(CONTROLS, "", p["prose"], flags=re.M))
    for rule, why in NOT_ALLOWED:
        for m in re.finditer(rule, prose, re.M):
            bad.append(f"{p['id']}.md: {m[0].strip()!r}: {why} (docs/procedures/wiki-writing.md)")


def check_ascii(shown, bad):
    parts = re.split(r"^@@ (\S+)\n", ascii_text(), flags=re.M)
    texts = dict(zip(parts[1::2], parts[2::2]))
    titles = {p["id"]: p["title"] for p in shown}
    for p in shown:
        text = texts.get(p["id"])
        if text is None:
            bad.append(f"{p['id']}.md: the command line has no such page")
            continue
        source = "".join([p["title"], p["summary"], p["body"], *(titles.get(r, "") for r in p["related"])])
        if not text.isascii() or text.count("?") > source.count("?"):
            odd = sorted({c for c in source if not c.isascii()})
            bad.append(f"{p['id']}.md: a character has no ASCII form, one of {' '.join(odd)}: use another or add it to FOLDS in br-wiki/src/ascii.rs")
        for line in text.split("\n"):
            left = re.search(r"\*\*|`|\]\(|^#+ |^\|", line)
            if left and not line.startswith("    "):
                bad.append(f"{p['id']}.md: Markdown is left on the command line: {line.strip()!r}")


def full_hash(p):
    text = "\n".join([p.get("title", ""), p.get("summary", ""), ",".join(p["keys"]), p["body"]])
    return hashlib.sha256(text.encode("utf-8")).hexdigest()[:12]


def ai_text(page):
    """Header lines and text of the short version, or None."""
    path = os.path.join(AI, page + ".md")
    m = re.match(r"---\n(.*?)\n---\n(.*)", read(path), re.S) if os.path.exists(path) else None
    if not m:
        return None
    head = {k.strip(): v.strip() for k, _, v in (line.partition(":") for line in m[1].split("\n"))}
    return head, read(AI, head["source"]) if head.get("source") else m[2]


def check_ai(shown, keys, bad):
    ids = {p["id"] for p in shown}
    parts = {k.split(".")[0] for k in keys}
    bad += [f"ai/{f}: there is no page {f}: remove or rename it" for f in sorted(os.listdir(AI)) if f.removesuffix(".md") not in ids]
    for p in shown:
        name = f"ai/{p['id']}.md"
        found = ai_text(p["id"])
        if not found:
            bad.append(f"{name}: missing, or no header: write the short version of the page (docs/procedures/wiki-writing.md, step 3)")
            continue
        head, text = found
        if head.get("full") != full_hash(p):
            bad.append(f"{name}: {p['id']}.md changed since this text was written: change it to match, then run python Scripts/wiki.py stamp {p['id']}")
        if not 0 < len(head.get("about", "")) <= 60:
            bad.append(f"{name}: 'about:' needs a few words, 60 characters at most")
        prose = re.sub(r"^```.*?^```", "", text, flags=re.S | re.M)
        for h in re.findall(r"^#{2,3} (.+)$", prose, re.M):
            if h not in p["anchors"]:
                bad.append(f"{name}: the full page has no heading {h!r}: use the same headings")
        check_structure(name, text, bad)
        for key in p["keys"]:
            line = re.search(rf"^.*?`{re.escape(key)}`(.*)$", prose, re.M)
            own = line and re.split(r"`(?:" + "|".join(map(re.escape, p["keys"])) + ")`", line[1])[0]
            own = own and re.sub(r'^ "[^"]*"', "", own)
            value = default_of(key)
            if not line:
                bad.append(f"{name}: does not name the setting `{key}`")
            elif not re.search(r"\bdefault\b", own, re.I):
                bad.append(f"{name}: the line of `{key}` does not give its default, {json.dumps(value, ensure_ascii=False)[:60]}")
            elif isinstance(value, (bool, int, float, str)):
                named = re.search(r"\bdefault (`[^`]*`|[\d.,]*\d|[\w+]+)", own, re.I) or re.search(r"(`[^`]*`|\d[\d.]*)(?: = [\w ]+)? \(default", own)
                if not named or not says(value, named[1]):
                    bad.append(f"{name}: `{key}`: write 'default {json.dumps(value) if not isinstance(value, bool) else 'on' if value else 'off'}', the text has {named[0] if named else 'none'!r}")
        for key in re.findall(r"`([a-z]\w*(?:\.\w+)+)`", prose):
            if key.split(".")[0] in parts and key not in keys:
                bad.append(f"{name}: the app has no setting {key!r}")


def stamp(pages, names):
    known = {p["id"]: p for p in pages}
    for name in names:
        if name not in known or not ai_text(name):
            sys.exit(f"no page {name}, or no docs/userguide/ai/{name}.md with a header")
        path = os.path.join(AI, name + ".md")
        text, found = re.subn(r"^full:.*$", f"full: {full_hash(known[name])}", read(path), count=1, flags=re.M)
        if not found:
            sys.exit(f"ai/{name}.md: no line 'full:' in the header")
        with open(path, "w", encoding="utf-8", newline="\n") as f:
            f.write(text)
        print(f"ai/{name}.md stamped")


def check(pages, bad):
    keys, groups, nav = app()
    shown = [p for p in pages if not p["draft"]]
    for what, field, known, fix in (
        ("setting", "keys", keys, "describe it in a page of docs/userguide and add its key to 'keys:' there"),
        ("settings page", "settings", groups, "write a page in docs/userguide and add the id to 'settings:' there"),
        ("page of the app", "pages", nav, "write a page in docs/userguide and add the id to 'pages:' there"),
    ):
        owner = {}
        for p in shown:
            for v in p[field]:
                if v not in known:
                    bad.append(f"{p['id']}.md: the app has no {what} {v!r}: remove or rename it in '{field}:'")
                if v in owner:
                    bad.append(f"{p['id']}.md: {what} {v!r} is also in {owner[v]}.md: name it in one page only")
                owner[v] = p["id"]
        bad += [f"No page of the user guide covers the {what} {v!r}: {fix}" for v in known if v not in owner]
    ids = {p["id"]: p for p in shown}
    for p in shown:
        for key in p["keys"]:
            label = keys.get(key)
            if label and key not in ONE_SWITCH and f"**{label}**" not in p["body"]:
                bad.append(f"{p['id']}.md: the setting {key} is named {label!r} in the app, and the page has no **{label}**")
        for link in p["links"]:
            if link.startswith("https://") or link == MAIL:
                continue
            file, _, part = link.partition("#")
            to = ids.get(file.removesuffix(".md")) if file else p
            if to is None:
                bad.append(f"{p['id']}.md: the link {link} leads to no page")
            elif to is not p and to["id"] not in p["related"]:
                bad.append(f"{p['id']}.md: add {to['id']} to 'related:': links in the text need the mouse, 'See also' works with the keyboard")
            if to and part and part not in map(anchor, to["anchors"]):
                bad.append(f"{p['id']}.md: the link {link} leads to no heading")
        bad += [f"{p['id']}.md: related page {r!r} does not exist" for r in p["related"] if r not in {q["id"] for q in pages}]
    check_groups(shown, bad)
    for p in shown:
        check_markdown(p, bad)
        check_defaults(p, keys, bad)
    check_ascii(shown, bad)
    check_ai(shown, keys, bad)
    path = os.path.join(WIKI, "SUMMARY.md")
    if not os.path.exists(path) or read(path) != readme(pages):
        bad.append("docs/userguide/SUMMARY.md is not current: run python Scripts/wiki.py write")
    for line in bad:
        print(line)
    drafts = [p["id"] for p in pages if p["draft"]]
    print(f"user guide: {len(shown)} pages, {len(keys)} settings, {len(groups)} settings pages, {len(nav)} app pages, {len(bad)} problems"
          + (f"; drafts, not in the app: {', '.join(drafts)}" if drafts else ""))
    return not bad


def index(pages):
    return [{k: p[k] for k in ("id", "title", "group", "summary", "headings", *LISTS)}
            | {"file": p.get("source") or p["id"] + ".md"} for p in pages if not p["draft"]]


if __name__ == "__main__":
    cmd = sys.argv[1] if len(sys.argv) > 1 else "check"
    found, problems = load()
    if cmd == "check":
        sys.exit(0 if check(found, problems) else 1)
    elif cmd == "write":
        with open(os.path.join(WIKI, "SUMMARY.md"), "w", encoding="utf-8", newline="\n") as f:
            f.write(readme(found))
    elif cmd == "text" and len(sys.argv) == 3:
        sys.stdout.write(ascii_text(sys.argv[2]))
    elif cmd == "stamp" and len(sys.argv) > 2:
        stamp(found, sys.argv[2:])
    elif cmd == "index":
        text = json.dumps(index(found), ensure_ascii=False, indent=1)
        if len(sys.argv) > 2:
            with open(sys.argv[2], "w", encoding="utf-8", newline="\n") as f:
                f.write(text + "\n")
        else:
            print(text)
    else:
        sys.exit("check | write | text PAGE | stamp PAGE.. | index [OUT]")
