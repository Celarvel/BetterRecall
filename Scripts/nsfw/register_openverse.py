# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# Register an Openverse API application (POST /v1/auth_tokens/register/) for fetch_openverse.py. Openverse sends a
# verification link to the email; the credentials work only after it is clicked. The response (client_id,
# client_secret) is written to %USERPROFILE%\.openverse\credentials.json and never printed. Refuses to run twice.
# Afterwards set OPENVERSE_CLIENT_ID and OPENVERSE_CLIENT_SECRET from that file (user environment variables).
# usage: python -I -X utf8 register_openverse.py
import json, os, urllib.error, urllib.request
from pathlib import Path

URL = "https://api.openverse.org/v1/auth_tokens/register/"
BODY = {"name": "Celarvel-AI-Training", "description": "A script to fetch image for training AI",
        "email": "contact-us@celarvel.com"}


def main():
    out = Path(os.environ["USERPROFILE"]) / ".openverse" / "credentials.json"
    if out.exists(): raise SystemExit(f"already registered: {out}")
    req = urllib.request.Request(URL, data=json.dumps(BODY).encode(), method="POST",
                                 headers={"Content-Type": "application/json", "User-Agent": "Celarvel-AI-Training/0.1"})
    try:
        with urllib.request.urlopen(req, timeout=60) as r: res = json.load(r)
    except urllib.error.HTTPError as e:
        raise SystemExit(f"HTTP {e.code}: {e.read().decode(errors='replace')[:500]}")
    if "client_id" not in res or "client_secret" not in res:
        raise SystemExit(f"unexpected response keys: {sorted(res)}")
    out.parent.mkdir(parents=True, exist_ok=True); out.write_text(json.dumps(res, indent=2), encoding="utf-8")
    print(f"registered {res.get('name', BODY['name'])}; credentials saved to {out}")
    print(f"click the verification link sent to {BODY['email']}, then set OPENVERSE_CLIENT_ID / OPENVERSE_CLIENT_SECRET")


if __name__ == "__main__":
    main()
