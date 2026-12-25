#!/usr/bin/env python3
"""Makes a .brarchive with a made-up history for the restore test on a second PC."""
# python Scripts/backup_gate.py OUT_FOLDER   (needs Pillow, ffmpeg for the replay, and the Rust build environment)
import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

PASSWORD = "a long backup password"
WORDS = "kumquat walrus teapot lantern pebble compass velvet harbor thistle marble".split()
RULES = """version = 1

[[rule]]
name = "Made-up rule: tell me about kumquat"
[rule.trigger]
manual = true
[[rule.step]]
notify = { text = "This rule must not run by itself" }

[[rule]]
name = "Made-up rule: send to this PC"
while_locked = true
[rule.trigger]
manual = true
[[rule.step]]
webhook = { url = "http://localhost:9/h", event = "x" }
"""


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: backup_gate.py OUT_FOLDER")
    out = Path(sys.argv[1]).resolve()
    out.mkdir(parents=True, exist_ok=True)
    for old in out.glob("*.brarchive"):
        sys.exit(f"{old} is in the way, move it first")
    rust = Path(__file__).resolve().parent.parent / "rust"
    font = ImageFont.truetype(r"C:\Windows\Fonts\segoeui.ttf", 44)
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        src = Path(tmp)
        for i in range(60):
            text = f"Made-up screen {i:02}\nThe word of this screen is {WORDS[i % len(WORDS)]}{i:02}\nOnly for the restore test"
            img = Image.new("RGB", (1280, 720), ((i * 37) % 200 + 40, (i * 71) % 200 + 40, (i * 113) % 200 + 40))
            draw = ImageDraw.Draw(img)
            draw.rectangle((60, 60, 1220, 330), fill="white")
            draw.multiline_text((90, 85), text, font=font, fill="black", spacing=16)
            img.save(src / f"{i:02}.webp", quality=80)
            (src / f"{i:02}.txt").write_text(text, encoding="utf-8")
        (src / "rules.toml").write_text(RULES, encoding="utf-8")
        if shutil.which("ffmpeg"):
            subprocess.run(
                ["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc=size=1280x720:rate=10:duration=6", "-c:v", "libx264", "-pix_fmt", "yuv420p", str(src / "clip.mp4")],
                check=True,
            )
        env = dict(os.environ, BR_GATE_IN=str(src), BR_GATE_OUT=str(out))
        cmd = ["cargo", "test", "-p", "br-core", "--test", "backup_tests", "make_a_backup_for_another_pc", "--", "--ignored", "--nocapture"]
        subprocess.run(cmd, cwd=rust, env=env, check=True)
    for f in out.glob("*.brarchive"):
        print(f, f.stat().st_size, hashlib.sha256(f.read_bytes()).hexdigest(), sep="\n")
    print(f"password: {PASSWORD}")


main()
