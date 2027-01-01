#!/usr/bin/env python3
"""Posts a published release or nightly build to the Discord releases channel.

    packaging/discord-release.py v0.1.41            # posts to $DISCORD_RELEASES_WEBHOOK
    packaging/discord-release.py v0.1.41 --dry-run  # prints the message only
    packaging/discord-release.py v0.1.42-nightly.2  # the changes since the nightly before it

The changelog is the notes that GitHub makes from the merged pull requests.
Needs `gh` (with GH_TOKEN in a workflow) and only the standard library.
"""

import argparse
import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request

from publish_nightly import RELEASE, key

REPO = os.environ.get("GITHUB_REPOSITORY", "daedlock/hyperbox")
SITE = "https://hyperbox.email"
INSTALL = f"curl -fsSL {SITE}/install.sh | sh"
# Each post names its sender, so an edit of the webhook's profile in Discord changes nothing.
AVATAR = f"https://raw.githubusercontent.com/{REPO}/main/crates/desktop/data/icons/hicolor/256x256/apps/email.hyperbox.Hyperbox.png"
# Server emoji of the Hyperbox Discord (Server Settings → Emoji). The yellow one is discord-nightly.png.
HYPERBOX = "<:hyperbox:1583200313953755298>"
HYPERBOX_NIGHTLY = "<:hyperbox_nightly:1587264966065524880>"
GITHUB = "<:github:1583202579305734275>"
MERGED = "<:pr_merged:1583201559347601600>"
# Discord limits a message to 2000 characters; keep room for the last line.
CONTENT_MAX = 1800
SUPPRESS_EMBEDS = 1 << 2

# A line of GitHub's generated notes: "* Title by @user in https://github.com/o/r/pull/N".
CHANGE = re.compile(r"^\* (?P<title>.+?) by @\S+ in (?P<url>https://\S+/pull/(?P<number>\d+))$")


def gh(*args: str) -> str:
    return subprocess.run(["gh", *args], check=True, stdout=subprocess.PIPE, text=True).stdout


def release(tag: str) -> dict:
    return json.loads(gh("release", "view", tag, "--repo", REPO, "--json", "tagName,body,url"))


def nightly_before(tag: str, tags: list[str]) -> str | None:
    return max((t for t in tags if "-nightly." in t and key(t) < key(tag)), key=key, default=None)


def nightly(tag: str) -> dict:
    """The nightly release's own notes say how to install it, so GitHub makes the list of changes."""
    tags = gh("api", "--paginate", f"repos/{REPO}/git/matching-refs/tags/v", "-q", '.[].ref | ltrimstr("refs/tags/")')
    since = nightly_before(tag, tags.split())
    options = ["-f", f"previous_tag_name={since}"] if since else []
    notes = gh("api", f"repos/{REPO}/releases/generate-notes", "-f", f"tag_name={tag}", *options)
    return {"tagName": tag, "body": json.loads(notes)["body"], "url": f"https://github.com/{REPO}/releases/tag/{RELEASE}"}


def changes(body: str) -> list[str]:
    lines = []
    for line in body.splitlines():
        m = CHANGE.match(line.strip())
        if m:
            # The area before a colon ("Release: ") is for the repo, not for people who use the app.
            title = re.sub(r"^[A-Za-z][\w /&-]{0,24}: ", "", m["title"])
            title = title[:1].upper() + title[1:]
            # The title is the PR's own text: keep Discord from reading it as markup or a mention.
            title = re.sub(r"([\\*_`~|>\[\]<#])", r"\\\1", title).replace("@", "@\u200b")
            lines.append(f"{MERGED} {title} [#{m['number']}](<{m['url']}>)")
    return lines


def message(rel: dict) -> dict:
    version = rel["tagName"].removeprefix("v")
    is_nightly = "-nightly." in version
    if is_nightly:
        head = (
            f"{HYPERBOX_NIGHTLY} **Hyperbox {version}**\n"
            f"-# [{GITHUB} Install and go back](<{rel['url']}>) · Linux, macOS and Windows · an installed nightly updates itself\n"
        )
        tail = "\n-# A nightly has the newest changes and can have new bugs. For daily work, use the stable version."
    else:
        head = (
            f"{HYPERBOX} **Hyperbox {version}**\n"
            f"-# [{GITHUB} Release notes](<{rel['url']}>) · Linux, macOS and Windows · an installed Hyperbox updates itself\n"
        )
        tail = f"\n-# Install: `{INSTALL}` · [hyperbox.email](<{SITE}>)"

    items = changes(rel.get("body") or "")
    body = ""
    for shown, item in enumerate(items):
        if len(head) + len(body) + len(item) + len(tail) > CONTENT_MAX:
            body += f"-# …and {len(items) - shown} more{'' if is_nightly else ' in the release notes'}\n"
            break
        body += item + "\n"
    return {
        "username": "Hyperbox Nightly" if is_nightly else "Hyperbox",
        "avatar_url": AVATAR,
        "content": (head + body).rstrip() + tail,
        "flags": SUPPRESS_EMBEDS,
        # The notes name GitHub users and PR titles: never ping anyone.
        "allowed_mentions": {"parse": []},
    }


def post(webhook: str, payload: dict) -> None:
    req = urllib.request.Request(
        webhook + ("&" if "?" in webhook else "?") + "wait=true",
        data=json.dumps(payload).encode(),
        headers={
            "Content-Type": "application/json",
            # Cloudflare in front of Discord refuses urllib's default user agent.
            "User-Agent": f"HyperboxRelease (https://github.com/{REPO}, 1)",
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as res:
            print(f"posted: HTTP {res.status}")
    except urllib.error.HTTPError as err:
        # The error text never holds the webhook URL (it is a secret).
        sys.exit(f"Discord refused the post: HTTP {err.code} {err.read()[:500].decode(errors='replace')}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("tag", help="the version's tag, e.g. v0.1.41 or v0.1.42-nightly.2")
    parser.add_argument("--dry-run", action="store_true", help="print the message, do not post it")
    args = parser.parse_args()

    payload = message(nightly(args.tag) if "-nightly." in args.tag else release(args.tag))
    if args.dry_run:
        print(json.dumps(payload, indent=2, ensure_ascii=False))
        return
    webhook = os.environ.get("DISCORD_RELEASES_WEBHOOK", "")
    if not webhook:
        sys.exit("DISCORD_RELEASES_WEBHOOK is not set")
    post(webhook, payload)


if __name__ == "__main__":
    main()
