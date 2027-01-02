# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
# One-time Flickr sign-in for fetch_flickr.py. Flickr only returns "restricted" photos to signed-in calls from an
# 18+ account with SafeSearch off, so the fetcher needs an OAuth token. Opens the Flickr authorisation page (read-only
# permission); paste the verifier code Flickr shows. The token is cached by flickrapi in %USERPROFILE%\.flickr and never
# printed. Needs FLICKR_API_KEY and FLICKR_API_SECRET in the environment. Run it in your own terminal (it asks for input).
# usage: python -I -X utf8 flickr_auth.py
import os, webbrowser
import flickrapi


def client():
    key, secret = os.environ.get("FLICKR_API_KEY"), os.environ.get("FLICKR_API_SECRET")
    if not key or not secret: raise SystemExit("set FLICKR_API_KEY and FLICKR_API_SECRET first")
    return flickrapi.FlickrAPI(key, secret, format="parsed-json", cache=False)


def main():
    f = client()
    if f.token_valid(perms="read"):
        print("already signed in:", f.test.login()["user"]["username"]["_content"]); return
    f.get_request_token(oauth_callback="oob")
    url = f.auth_url(perms="read"); print("authorise here:", url); webbrowser.open(url)
    f.get_access_token(input("verifier code: ").strip())
    print("signed in:", f.test.login()["user"]["username"]["_content"])


if __name__ == "__main__":
    main()
