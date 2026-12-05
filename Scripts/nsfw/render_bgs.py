# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) BetterRecall contributors
# Render real web pages at 1920x1080 with headless Edge as screen backgrounds for training composites.
# None of these pages are in the eval set (nsfw-eval\screens). Also copies BetterRecall UI screenshots.
# usage: python -I -X utf8 render_bgs.py <out_dir> [ui_screens_dir]
import shutil, subprocess, sys, tempfile
from pathlib import Path

EDGE = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
URLS = [
    "https://en.wikipedia.org/wiki/Photography", "https://en.wikipedia.org/wiki/Fashion", "https://en.wikipedia.org/wiki/Olympic_Games",
    "https://en.wikipedia.org/wiki/Surfing", "https://en.wikipedia.org/wiki/Ballet", "https://en.wikipedia.org/wiki/Fitness_(magazine)",
    "https://vi.wikipedia.org/wiki/Hà_Nội", "https://vi.wikipedia.org/wiki/Bóng_đá", "https://ja.wikipedia.org/wiki/写真",
    "https://www.theguardian.com/international", "https://www.reuters.com", "https://apnews.com", "https://www.aljazeera.com",
    "https://tuoitre.vn", "https://thanhnien.vn", "https://dantri.com.vn", "https://zingnews.vn", "https://www.24h.com.vn",
    "https://www.ebay.com/b/Womens-Swimwear/63867/bn_738365", "https://www.etsy.com/c/clothing", "https://shopee.vn",
    "https://tiki.vn", "https://www.zara.com/us/en/woman-dresses-l1066.html", "https://www2.hm.com/en_us/women.html",
    "https://www.uniqlo.com/us/en/women", "https://www.nike.com/w/womens-clothing", "https://www.adidas.com/us/women",
    "https://www.ikea.com/us/en/", "https://www.booking.com", "https://www.airbnb.com", "https://www.tripadvisor.com",
    "https://www.instagram.com/natgeo/", "https://x.com/nasa", "https://www.tumblr.com/explore", "https://www.pinterest.com/ideas/",
    "https://www.deviantart.com", "https://www.artstation.com", "https://www.behance.net", "https://dribbble.com/shots/popular",
    "https://www.flickr.com/explore", "https://500px.com/popular", "https://www.gettyimages.com/photos/beach",
    "https://www.shutterstock.com/search/fitness", "https://stock.adobe.com/search?k=portrait", "https://www.pexels.com/search/fashion/",
    "https://unsplash.com/t/fashion-beauty", "https://www.vimeo.com/watch", "https://www.twitch.tv/directory",
    "https://www.dailymotion.com", "https://www.imdb.com/chart/moviemeter/", "https://www.netflix.com/vn-en/",
    "https://www.spotify.com", "https://soundcloud.com/discover", "https://news.google.com", "https://www.bing.com/images/search?q=beach+sunset",
    "https://duckduckgo.com/?q=yoga+poses&ia=images", "https://github.com/trending", "https://gitlab.com/explore",
    "https://docs.python.org/3/", "https://developer.mozilla.org/en-US/", "https://learn.microsoft.com/en-us/windows/",
    "https://www.reddit.com/r/pics/", "https://www.reddit.com/r/fitness/", "https://old.reddit.com/r/photography/",
    "https://www.quora.com", "https://medium.com", "https://substack.com", "https://www.linkedin.com",
    "https://web.telegram.org", "https://discord.com", "https://www.messenger.com", "https://web.whatsapp.com",
    "https://mail.google.com", "https://outlook.live.com", "https://www.notion.so", "https://trello.com",
    "https://www.figma.com/community", "https://www.canva.com/templates/", "https://huggingface.co/models",
    "https://www.kaggle.com/datasets", "https://arxiv.org/list/cs.CV/recent", "https://www.nytimes.com/section/style",
    "https://www.vogue.com", "https://www.elle.com", "https://www.menshealth.com", "https://www.womenshealthmag.com",
    "https://www.espn.com", "https://www.bbc.com/sport", "https://www.fifa.com", "https://olympics.com/en/",
]


def main():
    out = Path(sys.argv[1]); (out / "web").mkdir(parents=True, exist_ok=True)
    tmp = Path(tempfile.mkdtemp(dir=r"K:\scratch"))
    for i, u in enumerate(URLS):
        dst = out / "web" / f"bg_{i:03d}.png"
        if dst.exists(): continue
        try:
            subprocess.run([EDGE, "--headless=new", "--disable-gpu", "--hide-scrollbars", f"--user-data-dir={tmp}",
                            "--window-size=1920,1080", "--virtual-time-budget=8000", "--lang=en-US",
                            f"--screenshot={dst}", u], timeout=60, capture_output=True)
        except subprocess.TimeoutExpired:
            pass
        print(i, u, dst.exists(), flush=True)
    shutil.rmtree(tmp, ignore_errors=True)
    if len(sys.argv) > 2:  # newest copy of each BetterRecall UI screen
        (out / "ui").mkdir(exist_ok=True); seen = set()
        for p in sorted(Path(sys.argv[2]).rglob("*.png"), reverse=True):
            key = (p.parent.name, p.name)
            if key in seen: continue
            seen.add(key); shutil.copy(p, out / "ui" / f"{p.parent.name}_{p.name}")
        print("ui", len(seen))


if __name__ == "__main__":
    main()
