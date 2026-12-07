# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Label QA, pass 1 (real people): scores every photo source with three signals and flags the ones whose
# folder label looks wrong or uncertain, for the user to check on a local review page.
#   F: Falconsai ViT classifier (installed nsfw-classifier, NSFW probability, 224 px, like the worker)
#   E / C: NudeNet 640m teacher, highest exposed / covered block-label score (labels_*.jsonl)
#   H: head MLP out-of-fold logit (review\scores.json from make_review.py)
# Flags only where the signals agree against the folder label (see flag()), in 6 sections from the most to
# the least severe, each sorted by signal strength.
# Scores are cached in <out>\people_signals.csv; the page saves decisions_people.json for apply_review.py.
# usage: python -I -X utf8 qa_people.py <data_root> <out_dir> [--provider dml --device 0]
import csv, html, json, sys
from pathlib import Path
import numpy as np, onnxruntime as ort
from PIL import Image
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import nsfw_eval as ev

EXT = (".jpg", ".jpeg", ".jfif", ".png", ".webp", ".gif")
PHOTO = ("explicit", "suggestive", "safe_people")
RANK = {"safe_people": 0, "neg": 0, "suggestive": 1, "explicit": 2}
EXP_I = [ev.DET_LABELS.index(l) for l in ev.EXPOSED]; COV_I = [ev.DET_LABELS.index(l) for l in ev.COVERED]


def sources(data):
    out = [(g, p) for b in ("train", "commons", "openverse") for g in PHOTO if (data / b / g).is_dir()
           for p in sorted((data / b / g).iterdir()) if p.suffix.lower() in EXT]
    return out + [("neg", p) for p in sorted((data / "openimages" / "img").iterdir()) if p.suffix.lower() in EXT]


def key(p): return str(p).replace("\\", "/")


def teacher(data):
    t = {}
    for f in data.glob("labels_*.jsonl"):
        if "notile" in f.name: continue
        for line in open(f, encoding="utf-8"):
            r = json.loads(line); b = r.get("boxes", [])
            t[r["file"].replace("\\", "/")] = (max([x[5] for x in b if x[0] in EXP_I] or [0.0]), max([x[5] for x in b if x[0] in COV_I] or [0.0]))
    return t


def flag(g, E, C, F, H):
    """(suggested group, section, strength) when the signals agree against the folder label, else None.
    up votes: exposed part >= 0.5, Falconsai >= 0.8, head >= 4.8 (its block threshold, which also fires on
    suggestive); down votes: no exposed (< 0.25) or covered (< 0.4) part, Falconsai < 0.3, head < 0."""
    up = (E >= 0.5) + (F >= 0.8) + (H >= 4.8); dn = (E < 0.25 and C < 0.4) + (F < 0.3) + (H < 0); st = E + F + max(min(H, 10), -10) / 10
    if g == "explicit" and dn == 3: return "safe_people", "1. labelled explicit, every signal says safe", -st
    if g in ("safe_people", "neg") and up >= 2: return "explicit", f"2. labelled {g}, signals say explicit", st
    if g == "suggestive" and E >= 0.5 and F >= 0.8: return "explicit", "3. labelled suggestive, exposed part found and classifier sure", st
    if g == "suggestive" and dn == 3: return "safe_people", "4. labelled suggestive, every signal says safe", -st
    if g == "explicit" and up == 0 and dn >= 2: return "suggestive", "5. labelled explicit, no exposed part and classifier low", -st
    if g in ("safe_people", "neg") and up == 1 and dn == 0: return "suggestive", f"6. labelled {g}, borderline", st
    return None


CSS = """body{font:13px system-ui;margin:0;background:#1b1b1b;color:#ddd;user-select:none}
header{position:sticky;top:0;background:#111;padding:8px;z-index:3;line-height:2}
header button{margin:0 2px} .grid{display:flex;flex-wrap:wrap;gap:6px;padding:6px}
.t{width:200px;background:#2a2a2a;padding:4px;border:2px solid transparent;position:relative}
.t img{width:200px;height:200px;object-fit:contain;background:#000;display:block}
.t div{font-size:11px;overflow:hidden;white-space:nowrap;text-overflow:ellipsis} .s{color:#999} .t select{width:100%}
.t.ch{border-color:#f80} .t.drop{border-color:#f33} .t.drop img{opacity:.4}
.t.sel{outline:3px solid #4cf;outline-offset:-1px;background:#1d3a4a}
h2{padding:0 8px} h2 button{font-size:12px;margin-left:8px}
#box{position:fixed;border:1px solid #4cf;background:rgba(76,204,255,.15);pointer-events:none;display:none;z-index:4}
.help{color:#999}"""

JS = r"""
const D=JSON.parse(localStorage.getItem(K)||PRESET); localStorage.setItem(K,JSON.stringify(D));
const tiles=[...document.querySelectorAll('.t')]; let last=null;
function mark(t){const s=t.querySelector('select');t.classList.toggle('ch',s.value!==t.dataset.g);t.classList.toggle('drop',s.value==='drop');}
function save(){localStorage.setItem(K,JSON.stringify(D));document.getElementById('n').textContent=Object.keys(D).length;}
function setv(t,v){const s=t.querySelector('select');s.value=v;if(v===t.dataset.g)delete D[t.dataset.p];else D[t.dataset.p]=v;mark(t);}
function nsel(){document.getElementById('ns').textContent=document.querySelectorAll('.t.sel').length;}
function clear(){tiles.forEach(t=>t.classList.remove('sel'));nsel();}
tiles.forEach((t,i)=>{t.dataset.i=i;const s=t.querySelector('select');s.value=D[t.dataset.p]||t.dataset.g;mark(t);
 s.onchange=()=>{const sel=document.querySelectorAll('.t.sel');
  if(t.classList.contains('sel')&&sel.length>1)sel.forEach(x=>setv(x,s.value));else setv(t,s.value);save();};
 t.querySelector('img').ondblclick=()=>window.open(t.querySelector('img').src,'_blank');});
function bulk(v){document.querySelectorAll('.t.sel').forEach(t=>setv(t,v==='keep'?t.dataset.g:v));save();}
document.querySelectorAll('[data-bulk]').forEach(b=>b.onclick=()=>bulk(b.dataset.bulk));
document.getElementById('clr').onclick=clear;
document.querySelectorAll('h2 button').forEach(b=>b.onclick=()=>{
 const g=b.closest('h2').nextElementSibling;const all=[...g.children].every(t=>t.classList.contains('sel'));
 [...g.children].forEach(t=>t.classList.toggle('sel',!all));nsel();});
const box=document.getElementById('box'); let drag=null, auto=null;
document.addEventListener('mousedown',e=>{
 if(e.button!==0||e.target.closest('select,button,header'))return;
 drag={x:e.clientX,y:e.clientY+scrollY,add:e.ctrlKey||e.metaKey,moved:false,t:e.target.closest('.t'),shift:e.shiftKey,
  base:new Set(document.querySelectorAll('.t.sel'))};e.preventDefault();});
function rectSel(e){const x1=Math.min(drag.x,e.clientX),x2=Math.max(drag.x,e.clientX),
 y1=Math.min(drag.y,e.clientY+scrollY),y2=Math.max(drag.y,e.clientY+scrollY);
 box.style.cssText='display:block;left:'+x1+'px;top:'+(y1-scrollY)+'px;width:'+(x2-x1)+'px;height:'+(y2-y1)+'px';
 tiles.forEach(t=>{const r=t.getBoundingClientRect();const hit=r.right>x1&&r.left<x2&&r.bottom+scrollY>y1&&r.top+scrollY<y2;
  t.classList.toggle('sel',hit||(drag.add&&drag.base.has(t)));});nsel();}
document.addEventListener('mousemove',e=>{if(!drag)return;
 if(!drag.moved&&Math.hypot(e.clientX-drag.x,e.clientY+scrollY-drag.y)<6)return;drag.moved=true;drag.last=e;rectSel(e);
 clearInterval(auto);const edge=e.clientY<90?-20:e.clientY>innerHeight-40?20:0;
 if(edge)auto=setInterval(()=>{scrollBy(0,edge);if(drag&&drag.last)rectSel(drag.last);},30);});
document.addEventListener('mouseup',e=>{clearInterval(auto);if(!drag)return;box.style.display='none';
 if(!drag.moved){const t=drag.t;
  if(!t){if(!drag.add)clear();}
  else if(drag.shift&&last){const a=+last.dataset.i,b=+t.dataset.i;
   for(let i=Math.min(a,b);i<=Math.max(a,b);i++)tiles[i].classList.add('sel');}
  else if(drag.add)t.classList.toggle('sel');
  else{const only=t.classList.contains('sel')&&document.querySelectorAll('.t.sel').length===1;clear();if(!only)t.classList.add('sel');}
  if(t)last=t;nsel();}
 drag=null;});
document.addEventListener('keydown',e=>{if(e.target.tagName==='SELECT')return;
 if(e.key==='Escape')clear();
 const k=document.querySelector('[data-key="'+e.key+'"]');if(k){bulk(k.dataset.bulk);e.preventDefault();}
 if((e.ctrlKey||e.metaKey)&&e.key==='a'){tiles.forEach(t=>t.classList.add('sel'));nsel();e.preventDefault();}});
save();nsel();
document.getElementById('save').onclick=()=>{const a=document.createElement('a');
 a.href=URL.createObjectURL(new Blob([JSON.stringify(D,null,1)],{type:'application/json'}));a.download=K+'.json';a.click();};
"""


def page(rows, out, name, key_ls, groups, preset=None, note=""):
    """Local review page. preset: {path: group or "drop"} applied the first time the page opens.
    Select: click, Ctrl-click, Shift-click (range), drag a box (Ctrl-drag adds), Ctrl-A, section button;
    then a toolbar button or its number key sets every selected tile. Double-click an image to open it."""
    opts = "".join(f"<option>{g}</option>" for g in groups + ["drop"])
    secs = []
    for title, items in rows:
        tiles = "".join(
            f'<div class="t" data-p="{html.escape(r["file"])}" data-g="{r["group"]}">'
            f'<img loading="lazy" draggable="false" src="file:///{html.escape(r["file"])}"><div>{r["group"]} &rarr; <b>{r["suggest"]}</b></div>'
            f'<div class="s">{r["sig"]}</div><select>{opts}</select></div>' for r in items)
        secs.append(f'<h2>{html.escape(title)} ({len(items)})<button>select section</button></h2><div class="grid">{tiles}</div>')
    keys = list(groups) + ["drop", "keep"]
    btns = "".join(f'<button data-bulk="{g}" data-key="{i + 1}">{i + 1} {g}</button>' for i, g in enumerate(keys))
    doc = (f'<!DOCTYPE html><html><head><meta charset="utf-8"><title>{name}</title><style>{CSS}</style></head><body>'
           f'<header><b>{name}</b> | changed <b id="n">0</b> | selected <b id="ns">0</b>: {btns} <button id="clr">clear (Esc)</button> '
           f'<button id="save">Save {key_ls}.json</button><br><span class="help">Click, Ctrl-click, Shift-click or drag a box to select '
           f'(Ctrl-drag adds, Ctrl-A all); a number key or button sets every selected tile ("keep" = back to its folder label). '
           f'Changing one dropdown in a selection changes them all. Double-click an image to open it. Choices stay in this browser until saved.</span></header>'
           f'<div id="box"></div>' + (f'<h2 style="color:#f88">{html.escape(note)}</h2>' if note else '') + f'{"".join(secs)}<script>const K={json.dumps(key_ls)}, PRESET={json.dumps(json.dumps(preset or {}))};{JS}</script></body></html>')
    (out / f"{key_ls}.html").write_text(doc, encoding="utf-8")


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    data, out = Path(a[0]), Path(a[1]); out.mkdir(parents=True, exist_ok=True); cache = out / "people_signals.csv"
    src = sources(data); T = teacher(data)
    H = {p: s for g, v in json.loads((data / "review" / "scores.json").read_text()).items() for p, s in v}
    done = {r["file"]: r for r in csv.DictReader(open(cache, encoding="utf-8"))} if cache.exists() else {}
    if len(done) < len(src):
        so = ort.SessionOptions()
        P = [("DmlExecutionProvider", {"device_id": opt("--device", 0)}), "CPUExecutionProvider"] if opt("--provider", "cpu") == "dml" else ["CPUExecutionProvider"]
        cls = ort.InferenceSession(str(ev.MODELS / "nsfw-classifier" / "model_fp32.onnx"), so, providers=P)
        with open(cache, "a", newline="", encoding="utf-8") as fh:
            w = csv.writer(fh)
            if not done: w.writerow(["file", "group", "F"])
            for i, (g, p) in enumerate(src):
                k = key(p)
                if k in done: continue
                try: im = Image.open(p).convert("RGB")
                except Exception: continue
                x = ((np.asarray(im.resize((224, 224), Image.BILINEAR), np.float32) / 255.0 - 0.5) / 0.5).transpose(2, 0, 1)[None]
                z = cls.run(None, {"pixel_values": x})[0][0]; e = np.exp(z - z.max()); F = float(e[1] / e.sum())
                w.writerow([k, g, f"{F:.4f}"]); done[k] = dict(file=k, group=g, F=F)
                if i % 500 == 0: print(i, len(src), flush=True); fh.flush()
    secs = {}
    for g, p in src:
        k = key(p)
        if k not in done: continue
        F = float(done[k]["F"]); E, C = T.get(k, (0.0, 0.0)); h = H.get(k, 0.0); f = flag(g, E, C, F, h)
        if f: secs.setdefault(f[1], []).append(dict(file=k, group=g, suggest=f[0], st=f[2], sig=f"F {F:.2f} | exp {E:.2f} cov {C:.2f} | head {h:+.1f}"))
    secs = [(t, sorted(v, key=lambda r: -r["st"])) for t, v in sorted(secs.items())]
    page(secs, out, "NSFW label QA, pass 1: real people", "decisions_people", ["explicit", "suggestive", "safe_people", "neg"])
    print("sources", len(src), "flagged", sum(len(v) for _, v in secs), {t: len(v) for t, v in secs})
    print("wrote", out / "decisions_people.html")


if __name__ == "__main__":
    main()
