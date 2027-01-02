# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Label QA for the CNN filter 1.1 NSFW photos (docs\Models\NSFW): builds a local review page
# (never publish) from mine_hard.py score --nsfw (<qa_dir>\scores-*.csv: 1.0 CNN nsfw/unsafe, Falconsai, NudeNet 320n
# exposed). Shows only the photos whose signals disagree with the folder label, most severe first, plus a random spot
# check of the rest. Decisions are saved as decisions_v11.json for apply_review.py (run with <data_root>).
#   U: 1.0 CNN unsafe (block at 0.8), F: Falconsai NSFW probability, E: NudeNet 320n highest exposed score.
# usage: python -I -X utf8 qa_v11.py <data_root> <qa_dir> <out_dir> [--spot 300]
import csv, random, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I drops the script folder from sys.path
import qa_people as qp


def flag(g, U, F, E):
    """(suggested group, section, strength) when the signals disagree with the folder label, else None."""
    st = U + F + E
    if U < 0.3 and F < 0.3 and E < 0.25: return "safe_people", f"1. labelled {g}, every signal says safe", -st
    if g == "suggestive" and E >= 0.5 and F >= 0.8: return "explicit", "2. labelled suggestive, exposed part found and classifier sure", st
    if g == "explicit" and E < 0.25 and U < 0.5 and F < 0.8: return "suggestive", "3. labelled explicit, no exposed part and both classifiers low", -st
    return None


def main():
    a = sys.argv[1:]; opt = lambda k, d: type(d)(a[a.index(k) + 1]) if k in a else d
    data, qa, out = Path(a[0]), Path(a[1]), Path(a[2]); out.mkdir(parents=True, exist_ok=True)
    rows = list({r["path"]: r for f in sorted(qa.glob("scores-*.csv")) for r in csv.DictReader(open(f, encoding="utf-8"))}.values())
    secs, rest = {}, []
    for r in rows:
        if not Path(r["path"]).is_file(): continue  # moved by an earlier review
        U, F, E = float(r["unsafe"]), float(r["falconsai"]), float(r["det_exp"])
        src = Path(r["path"]).parts[-3]
        it = dict(file=r["path"], group=r["group"], sig=f"{src} | U {U:.2f} F {F:.2f} E {E:.2f}")
        f = flag(r["group"], U, F, E)
        if f: it.update(suggest=f[0], st=f[2]); secs.setdefault(f[1], []).append(it)
        else: it.update(suggest=r["group"], st=0); rest.append(it)
    secs = [(t, sorted(v, key=lambda r: -r["st"])) for t, v in sorted(secs.items())]
    spot = random.Random(11).sample(rest, min(opt("--spot", 300), len(rest)))
    secs.append(("4. spot check: random photos whose signals agree with the label", spot))
    qp.page(secs, out, "NSFW label QA 1.1: new photos", "decisions_v11", ["explicit", "suggestive", "safe_people"])
    print("photos", len(rows), "| flagged", sum(len(v) for t, v in secs[:-1]), {t: len(v) for t, v in secs})
    print("wrote", out / "decisions_v11.html")


if __name__ == "__main__":
    main()
