#!/usr/bin/env python3
"""What a release run builds: its channel, version and commit, from the tags of this repo.

    python3 packaging/release_plan.py --channel nightly
    python3 packaging/release_plan.py --channel stable [--from main|0.1.86-nightly.3] [--bump minor]

It prints `name=value` lines, the outputs of the release workflow's `prepare` job
(.github/workflows/release.yml, docs/release.md):

  version   the version to build
  sha       the commit to build
  previous  the last stable version that people got (--published): the changes start there. A run
            that stopped leaves the tag of a version that nobody got.
  tested    true when the commit is a published nightly: it passed the full checks
  skip      true when there is nothing to do: the commit already has a nightly

A nightly is `<next stable>-nightly.N`, so a nightly is newer than the last stable release and
older than the next one. A stable release builds the commit of the newest nightly.
"""
import argparse
import re
import subprocess
import sys

STABLE = re.compile(r"v(\d+)\.(\d+)\.(\d+)")
NIGHTLY = re.compile(r"v(\d+)\.(\d+)\.(\d+)-nightly\.(\d+)")


def newest(tags, pattern):
    """The highest version of the tags that match, as numbers, or None."""
    return max((tuple(map(int, m.groups())) for t in tags if (m := pattern.fullmatch(t))), default=None)


def text(version):
    x, y, z, *n = version
    return f"{x}.{y}.{z}" + (f"-nightly.{n[0]}" if n else "")


def bumped(version, part):
    x, y, z = version
    return {"major": (x + 1, 0, 0), "minor": (x, y + 1, 0), "patch": (x, y, z + 1)}[part]


def plan(tags, head, channel, source="", bump="patch", version="", published="", dry_run=False):
    """`tags`: tag name → commit; `head`: the commit of this run."""
    last = newest(tags, STABLE) or (0, 0, 0)
    out = {"sha": head, "previous": published.removeprefix("v") or text(last), "tested": "false", "skip": "false"}
    if channel == "nightly":
        base = bumped(last, "patch")
        numbers = [n[3] for t in tags if (m := NIGHTLY.fullmatch(t)) and (n := tuple(map(int, m.groups())))[:3] == base]
        out["version"] = text((*base, max(numbers, default=0) + 1))
        if not dry_run and any(NIGHTLY.fullmatch(t) and sha == head for t, sha in tags.items()):
            out["skip"] = "true"
        return out

    if not version:
        version = text(bumped(last, bump))
    if not STABLE.fullmatch(f"v{version}"):
        raise ValueError(f"version {version} is not X.Y.Z")
    if f"v{version}" in tags:
        raise ValueError(f"tag v{version} exists already")
    out["version"] = version
    nightly = newest(tags, NIGHTLY)
    if source and source != "main":
        tag = "v" + source.removeprefix("v")
        if not NIGHTLY.fullmatch(tag) or tag not in tags:
            raise ValueError(f"{source} is not a published nightly")
    # A nightly from before the last stable release is older than it. A dry run tests its own branch.
    elif not source and not dry_run and nightly and nightly[:3] > last:
        tag = "v" + text(nightly)
    else:
        return out
    out.update(sha=tags[tag], tested="true")
    return out


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout.strip()


def repo_tags():
    # An annotated tag has the commit in *objectname, a plain tag in objectname.
    lines = git("for-each-ref", "refs/tags/v*", "--format=%(refname:strip=2) %(objectname) %(*objectname)").splitlines()
    return {fields[0]: fields[-1] for fields in map(str.split, lines)}


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--channel", choices=("stable", "nightly"), required=True)
    parser.add_argument("--from", dest="source", default="", help="stable: the nightly to release, or main")
    parser.add_argument("--bump", choices=("patch", "minor", "major"), default="patch")
    parser.add_argument("--version", default="", help="stable: the exact version")
    parser.add_argument("--published", default="", help="the last published stable release")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    try:
        out = plan(repo_tags(), git("rev-parse", "HEAD"), args.channel, args.source, args.bump, args.version, args.published, args.dry_run)
    except ValueError as e:
        sys.exit(f"::error::{e}")
    for name, value in out.items():
        print(f"{name}={value}")


if __name__ == "__main__":
    main()
