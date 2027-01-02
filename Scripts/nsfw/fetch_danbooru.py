# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Anime drawings for the CNN filter 1.1 from deepghs/danbooru2024-webp-4Mpixel (gated HF dataset, licence "other";
# the artworks carry no licence of their own: the card names the source). Rating "g" (general) -> drawn_safe,
# rating "e" (explicit) -> drawn_explicit. Not deleted or banned, still images only, sampled evenly over upload years.
# Posts with any child-like tag are dropped; for "e" also any tag suggesting a young look or a school setting
# (STRICT), so explicit drawings are of adults only.
#   pick:  reads only the needed metadata columns (range reads, no full download) -> <out>\<name>.csv
#   fetch: downloads the picked ids with cheesechaser (range reads into the tar shards) to <tmp>, saves each image
#          at most 1024 px as JPEG q90 into <out>\<group>, deletes the webp. Resumable.
# usage: <venv-cu python> -I -X utf8 fetch_danbooru.py pick <out> [--rating g|e] [--n 25000] [--seed 5] [--name pick]
#        [--exclude pick.csv,...] [--need REGEX]  (--need: only posts with a general tag that fully matches)
#        <venv-cu python> -I -X utf8 fetch_danbooru.py fetch <out> <tmp> [--pick pick] [--group drawn_safe] [--workers 12] [--chunk 1000]
import csv, random, re, shutil, sys
from collections import defaultdict
from pathlib import Path
from PIL import Image

REPO = "datasets/deepghs/danbooru2024-webp-4Mpixel/metadata.parquet"
CHILD = re.compile(r"(^|_)(loli|lolis|shota|shotas|child|children|toddler|baby|babies|kid|kids|aged_down|kindergarten\w*|"
                   r"randoseru|elementary_school\w*|younger|preschool\w*)($|_)")
STRICT = re.compile(r"(^|_)(flat_chest|petite|small_breasts|school_uniform|serafuku|sailor_collar|school_swimsuit|gym_uniform|"
                    r"buruma|bloomers|student|schoolgirl|schoolboy|middle_school\w*|high_school\w*|teen\w*|underage|young|"
                    r"short_stack|chibi|tiny|small_body|1girl_child|flat_ass|mesugaki|onee-shota|oppai_loli)($|_)")
COLS = ["id", "created_at", "rating", "tag_string_general", "tag_string_meta", "is_deleted", "is_banned", "file_ext"]


def pick(a, opt):
    import pyarrow.parquet as pq
    from huggingface_hub import HfFileSystem
    out = Path(a[1]); out.mkdir(parents=True, exist_ok=True); n, seed = int(opt("--n", 25000)), int(opt("--seed", 5))
    rating, name = opt("--rating", "g"), opt("--name", "pick")
    excl = {int(r["id"]) for e in opt("--exclude", "").split(",") if e for r in csv.DictReader(open(out / e, encoding="utf-8"))}
    need = re.compile(opt("--need", "")) if opt("--need", "") else None
    f = pq.ParquetFile(HfFileSystem().open(REPO, block_size=64 << 20)); by = defaultdict(list); seen = dropped = 0
    for rg in range(f.metadata.num_row_groups):
        t = f.read_row_group(rg, columns=COLS).to_pydict(); print("row group", rg, len(t["id"]), flush=True)
        for i in range(len(t["id"])):
            seen += 1
            if t["rating"][i] != rating or t["id"][i] in excl or t["is_deleted"][i] or t["is_banned"][i] or t["file_ext"][i] not in ("jpg", "png", "webp"): continue
            tags = (t["tag_string_general"][i] or "").split() + (t["tag_string_meta"][i] or "").split()
            if any(CHILD.search(x) or (rating != "g" and STRICT.search(x)) for x in tags): dropped += 1; continue
            if need and not any(need.fullmatch(x) for x in tags): continue
            by[str(t["created_at"][i])[:4]].append(t["id"][i])
    rng = random.Random(seed); years = sorted(by); left, chosen = n, []
    for k, y in enumerate(sorted(years, key=lambda y: len(by[y]))):  # even per year; small years give their rest to the others
        take = min(len(by[y]), left // (len(years) - k)); chosen += [(y, i) for i in rng.sample(by[y], take)]; left -= take
    with open(out / f"{name}.csv", "w", newline="", encoding="utf-8") as fh:
        w = csv.writer(fh); w.writerow(["id", "year"]); w.writerows((i, y) for y, i in sorted(chosen))
    print("rows", seen, "rating", rating, "after filters", sum(map(len, by.values())), "tag drops", dropped, "picked", len(chosen),
          {y: sum(1 for yy, _ in chosen if yy == y) for y in years})


def fetch(a, opt):
    from cheesechaser.datapool import Danbooru2024WebpDataPool
    out, tmp = Path(a[1]), Path(a[2]); dst = out / opt("--group", "drawn_safe"); dst.mkdir(parents=True, exist_ok=True); tmp.mkdir(parents=True, exist_ok=True)
    ids = [int(r["id"]) for r in csv.DictReader(open(out / (opt("--pick", "pick") + ".csv"), encoding="utf-8"))]
    have = {int(p.stem.removeprefix("db")) for p in dst.glob("db*.jpg")}; todo = [i for i in ids if i not in have]
    pool = Danbooru2024WebpDataPool(); chunk = int(opt("--chunk", 1000)); print("to fetch", len(todo), "of", len(ids), flush=True)
    for s in range(0, len(todo), chunk):
        part = todo[s:s + chunk]; d = tmp / f"c{s}"
        pool.batch_download_to_directory(resource_ids=part, dst_dir=str(d), max_workers=int(opt("--workers", 12)))
        for p in d.rglob("*"):
            if not p.is_file() or p.suffix.lower() not in (".webp", ".jpg", ".jpeg", ".png"): continue
            m = re.search(r"\d+", p.stem)
            try:
                im = Image.open(p).convert("RGB"); im.thumbnail((1024, 1024)); im.save(dst / f"db{m.group(0)}.jpg", quality=90)
            except Exception as e: print("bad", p.name, e)
        shutil.rmtree(d, ignore_errors=True); print("saved", len(list(dst.glob("db*.jpg"))), flush=True)


def main():
    a = sys.argv[1:]; opt = lambda k, d: a[a.index(k) + 1] if k in a else d
    {"pick": pick, "fetch": fetch}[a[0]](a, opt)


if __name__ == "__main__":
    main()
