#!/usr/bin/env python3
# User guide (docs/wiki): one Markdown file per page, built into the app by br-ui/build.rs and usable for a website.
#   python -I -X utf8 Scripts/wiki.py check        -> every setting, settings page and app page is covered, links work, README.md is current
#   python -I -X utf8 Scripts/wiki.py write        -> writes the contents list docs/wiki/README.md
#   python -I -X utf8 Scripts/wiki.py index [OUT]  -> page, title, group, summary, headings, settings and app pages as JSON

import json
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WIKI = os.path.join(ROOT, "docs", "wiki")
UI = os.path.join(ROOT, "rust", "crates", "br-ui", "src")
FIELDS = {"title", "group", "order", "summary", "pages", "settings", "keys", "related", "source", "draft"}
LISTS = ("pages", "settings", "keys", "related")


def read(*parts):
    with open(os.path.join(*parts), encoding="utf-8") as f:
        return f.read().replace("\r\n", "\n")


def anchor(heading):
    return re.sub(r"[^\w-]", "", heading.lower().replace(" ", "-"))


def load():
    pages, bad = [], []
    for name in sorted(os.listdir(WIKI)):
        if not name.endswith(".md") or name == "README.md":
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
    return {k: v for k, v in keys.items() if k not in hidden}, groups, nav


def readme(pages):
    out = ["# BetterRecall user guide", "",
           "The same pages are built into BetterRecall: Settings > Diagnostic & Feedback > Help. They describe this version of the source code.", "",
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


def check(pages, bad):
    keys, groups, nav = app()
    shown = [p for p in pages if not p["draft"]]
    for what, field, known, fix in (
        ("setting", "keys", keys, "describe it in a page of docs/wiki and add its key to 'keys:' there"),
        ("settings page", "settings", groups, "write a page in docs/wiki and add the id to 'settings:' there"),
        ("page of the app", "pages", nav, "write a page in docs/wiki and add the id to 'pages:' there"),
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
            if label and f"**{label}**" not in p["body"]:
                bad.append(f"{p['id']}.md: the setting {key} is named {label!r} in the app, and the page has no **{label}**")
        for link in p["links"]:
            if link.startswith("https://"):
                continue
            file, _, part = link.partition("#")
            to = ids.get(file.removesuffix(".md")) if file else p
            if to is None:
                bad.append(f"{p['id']}.md: the link {link} leads to no page")
            elif to is not p and to["id"] not in p["related"]:
                bad.append(f"{p['id']}.md: add {to['id']} to 'related:': links in the text need the mouse, 'See also' works with the keyboard")
            if to and part and part not in map(anchor, to["headings"]):
                bad.append(f"{p['id']}.md: the link {link} leads to no heading")
        bad += [f"{p['id']}.md: related page {r!r} does not exist" for r in p["related"] if r not in {q["id"] for q in pages}]
    path = os.path.join(WIKI, "README.md")
    if not os.path.exists(path) or read(path) != readme(pages):
        bad.append("docs/wiki/README.md is not current: run python Scripts/wiki.py write")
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
        with open(os.path.join(WIKI, "README.md"), "w", encoding="utf-8", newline="\n") as f:
            f.write(readme(found))
    elif cmd == "index":
        text = json.dumps(index(found), ensure_ascii=False, indent=1)
        if len(sys.argv) > 2:
            with open(sys.argv[2], "w", encoding="utf-8", newline="\n") as f:
                f.write(text + "\n")
        else:
            print(text)
    else:
        sys.exit("check | write | index [OUT]")
