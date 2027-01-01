#!/usr/bin/env python3
"""Puts a nightly build in the one pre-release `nightly` and removes the old build's files.

    python3 packaging/publish_nightly.py <folder> --version 0.1.86-nightly.3 --sha <commit> --previous 0.1.85

The release's download folder is the update feed of the nightly builds (crates/app/src/updater.rs),
so the order matters: first the packages, then the feeds that name them. An app can read the old
feed just before: the packages of the build before this one stay until the next nightly. Only files
of an older nightly go, in this release only. Safe to run again when a run stopped part-way.
Needs `gh` with GH_TOKEN and GITHUB_REPOSITORY.
"""
import argparse
import json
import os
import re
import subprocess
import tempfile
from pathlib import Path

RELEASE = "nightly"
VERSION = re.compile(r"Hyperbox-(\d+\.\d+\.\d+-nightly\.\d+)-")
FEED = re.compile(r"(releases|assets)\..+\.json")
NOTES = """\
The newest build of `main`: new features and fixes first, and new bugs too. It passed the automatic tests; nobody tested it by hand.

- **Install:** in Hyperbox, open Settings › General › Updates and set Version to Nightly. In 0.1.85 or older, download the file for your system below. It replaces your normal Hyperbox and uses the same mail and settings.
- **Updates:** a nightly build updates itself to the next nightly build.
- **Go back:** set Version to Stable. Hyperbox installs the stable version when you quit. If your mail data is already too new for it, Hyperbox waits for the next stable version.
- **Found a bug?** [Open an issue](https://github.com/{repo}/issues/new/choose) and write the version, {version}.

[What changed since {previous}](https://github.com/{repo}/compare/v{previous}...{sha})
"""


def key(version):
    return tuple(int(n) for n in re.findall(r"\d+", version))


def outdated(names, version):
    """The files to remove: every file of an older nightly, except the update packages of the last one."""
    versions = {name: m[1] for name in names if (m := VERSION.match(name))}
    older = {v for v in versions.values() if key(v) < key(version)}
    last = max(older, key=key, default=None)
    return sorted(n for n, v in versions.items() if v in older and not (v == last and n.endswith(".nupkg")))


def gh(*args, check=True):
    return subprocess.run(["gh", *args], check=check, text=True, stdout=subprocess.PIPE)


def set_tag(repo, tag, sha):
    """Makes the tag, or moves it."""
    if gh("api", f"repos/{repo}/git/ref/tags/{tag}", check=False).returncode == 0:
        gh("api", "-X", "PATCH", f"repos/{repo}/git/refs/tags/{tag}", "-f", f"sha={sha}", "-F", "force=true")
    else:
        gh("api", f"repos/{repo}/git/refs", "-f", f"ref=refs/tags/{tag}", "-f", f"sha={sha}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("folder", type=Path)
    parser.add_argument("--version", required=True)
    parser.add_argument("--sha", required=True)
    parser.add_argument("--previous", required=True, help="the last stable version")
    args = parser.parse_args()
    repo = os.environ["GITHUB_REPOSITORY"]
    files = sorted(p for p in args.folder.iterdir() if p.is_file())
    feeds = [str(p) for p in files if FEED.fullmatch(p.name)]
    packages = [str(p) for p in files if not FEED.fullmatch(p.name)]
    if not feeds or not packages:
        raise SystemExit("::error::no feed or no package in the folder")

    set_tag(repo, RELEASE, args.sha)
    with tempfile.NamedTemporaryFile("w", suffix=".md") as notes:
        notes.write(NOTES.format(repo=repo, version=args.version, previous=args.previous, sha=args.sha))
        notes.flush()
        exists = gh("release", "view", RELEASE, "--repo", repo, "--json", "tagName", check=False).returncode == 0
        gh("release", "edit" if exists else "create", RELEASE, "--repo", repo, "--prerelease", "--verify-tag",
           "--title", f"Hyperbox nightly ({args.version})", "--notes-file", notes.name)

    gh("release", "upload", RELEASE, "--repo", repo, "--clobber", *packages)
    # The version's own tag before the feeds: once an app can see a version, no later run may use
    # its number again.
    set_tag(repo, f"v{args.version}", args.sha)
    gh("release", "upload", RELEASE, "--repo", repo, "--clobber", *feeds)

    names = [a["name"] for a in json.loads(gh("release", "view", RELEASE, "--repo", repo, "--json", "assets").stdout)["assets"]]
    for name in outdated(names, args.version):
        print(f"removing {name}")
        gh("release", "delete-asset", RELEASE, name, "--repo", repo, "--yes")


if __name__ == "__main__":
    main()
