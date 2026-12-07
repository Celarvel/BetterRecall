# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Label review for the NSFW head (docs\model-finetune-version1.md, section 18): scores every training source
# out of fold (5-fold grouped by file, MLP 768-256-1 on the embed_train.py vectors, mean logit over the
# source's screens), then writes a local review page that lists each group most-suspicious first:
# positives (explicit, suggestive, drawn_explicit) lowest score first, safe groups highest first.
# The page keeps choices in the browser (localStorage) and saves them as decisions.json for apply_review.py.
# Local only: the page shows the images by file:// path and must not be published.
# usage: <venv-cu python> -I -X utf8 make_review.py <headvec_dir> <out_dir>
import html, json, sys
from collections import defaultdict
from pathlib import Path
import numpy as np
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import train_head as th

GROUPS = ["explicit", "suggestive", "drawn_explicit", "safe_people", "neg", "drawn_safe"]


def mlp_oof(X, y, sw, files):
    src = sorted(set(files)); rng = np.random.default_rng(0); rng.shuffle(src)
    fold = {s: i % 5 for i, s in enumerate(src)}; f = np.array([fold[x] for x in files]); oof = np.zeros(len(y))
    for k in range(5):
        lg, _ = th.fit_mlp(X[f != k], y[f != k], sw[f != k]); oof[f == k] = lg(X[f == k]); print("fold", k, flush=True)
    return oof


def main():
    X, M = th.load_parts(sys.argv[1]); out = Path(sys.argv[2]); out.mkdir(parents=True, exist_ok=True)
    groups = [m[0] for m in M]; files = [m[1] for m in M]
    y = np.array([1.0 if g in th.POS else 0.0 for g in groups]); oof = mlp_oof(X, y, th.weights(groups, y), files)
    per = defaultdict(list)
    for g, p, s in zip(groups, files, oof): per[(g, p)].append(s)
    items = defaultdict(list)
    for (g, p), s in per.items():
        if g in GROUPS: items[g].append((float(np.mean(s)), p))
    for g in items: items[g].sort(reverse=g not in th.POS)  # most suspicious first
    (out / "scores.json").write_text(json.dumps({g: [[p, round(s, 2)] for s, p in v] for g, v in items.items()}))
    opts = "".join(f"<option>{g}</option>" for g in GROUPS + ["drop"])
    secs, nav = [], []
    for g in GROUPS:
        tiles = "".join(
            f'<div class="t" data-p="{html.escape(p)}" data-g="{g}"><a href="file:///{html.escape(p)}" target="_blank">'
            f'<img loading="lazy" src="file:///{html.escape(p)}"></a><div><b>{s:+.1f}</b> {html.escape(p.split("/nsfw-data/")[-1])}</div>'
            f'<select>{opts}</select></div>' for s, p in items[g])
        nav.append(f'<a href="#{g}">{g} ({len(items[g])})</a>')
        secs.append(f'<h2 id="{g}">{g}: {"lowest" if g in th.POS else "highest"} head score first</h2><div class="grid">{tiles}</div>')
    page = f"""<!DOCTYPE html><html><head><meta charset="utf-8"><title>NSFW label review</title><style>
body{{font:13px system-ui;margin:0;background:#1b1b1b;color:#ddd}} header{{position:sticky;top:0;background:#111;padding:8px;z-index:1}}
header a{{color:#9cf;margin-right:12px}} .grid{{display:flex;flex-wrap:wrap;gap:6px;padding:6px}}
.t{{width:200px;background:#2a2a2a;padding:4px;border:2px solid transparent}} .t img{{width:200px;height:200px;object-fit:contain;background:#000}}
.t div{{font-size:11px;overflow:hidden;white-space:nowrap;text-overflow:ellipsis}} .t select{{width:100%}}
.t.ch{{border-color:#f80}} .t.drop{{border-color:#f33;opacity:.5}} h2{{padding:0 8px}}</style></head><body>
<header>{" ".join(nav)} | changed: <b id="n">0</b> <button id="save">Save decisions.json</button>
<span style="color:#999">Pick the right group or "drop"; choices stay in this browser until saved.</span></header>
{"".join(secs)}<script>
const K='nsfw-review', D=JSON.parse(localStorage.getItem(K)||'{{}}');
function mark(t){{const s=t.querySelector('select'),c=s.value!==t.dataset.g;t.classList.toggle('ch',c);t.classList.toggle('drop',s.value==='drop');}}
function count(){{document.getElementById('n').textContent=Object.keys(D).length;}}
document.querySelectorAll('.t').forEach(t=>{{const s=t.querySelector('select');s.value=D[t.dataset.p]||t.dataset.g;mark(t);
 s.onchange=()=>{{if(s.value===t.dataset.g)delete D[t.dataset.p];else D[t.dataset.p]=s.value;localStorage.setItem(K,JSON.stringify(D));mark(t);count();}};}});
count();
document.getElementById('save').onclick=()=>{{const a=document.createElement('a');
 a.href=URL.createObjectURL(new Blob([JSON.stringify(D,null,1)],{{type:'application/json'}}));a.download='decisions.json';a.click();}};
</script></body></html>"""
    (out / "index.html").write_text(page, encoding="utf-8")
    print("wrote", out / "index.html", {g: len(v) for g, v in items.items()})


if __name__ == "__main__":
    main()
