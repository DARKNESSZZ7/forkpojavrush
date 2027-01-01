#!/usr/bin/env python3
"""Free disk space from Hyperbox worktrees. Every agent may run it without asking (owner, 2026-11-20).

It deletes only what git or cargo can make again:
  1. A worktree that is idle, clean, and has all its commits in origin/main: `git worktree remove`.
     A build slot stays while a task has it, also before the first commit (tools/slot.py).
  2. The target/ of a worktree that is idle for a day (its work stays).
  3. Old test binaries and incremental data in any other target/.
  4. In a build slot and the review worktree, the programs and incremental data that newer builds
     replaced, also while a process uses it, but never while a build runs there.
It never touches the main checkout, uncommitted work or unmerged commits. In a worktree that a process
uses it does only 4.

    python3 tools/disk_clean.py          # show the plan
    python3 tools/disk_clean.py --apply  # do it
"""

import argparse
import fcntl
import os
import re
import shutil
import subprocess
import sys
import time
from collections import defaultdict
from contextlib import suppress
from itertools import groupby
from pathlib import Path

HOUR = 3600
REMOVE_IDLE = 2 * HOUR  # a fresh worktree is clean and "merged" too; give its agent time to start
TARGET_IDLE = 24 * HOUR
PRUNE_AGE = 48 * HOUR
KEEP_PROGRAMS = 2  # of each target: a build with other features makes its own copy
KEEP_INCREMENTAL = 3  # of each crate
LOW_DISK = 40e9  # with less free space only the newest program stays, and slot.py warm stops
BUILD = ("cargo", "rustc", "clippy-driver")


def git(*args, cwd=None):
    return subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True)


def worktrees(repo):
    out, path, branch = [], None, None
    for line in git("worktree", "list", "--porcelain", cwd=repo).stdout.splitlines() + [""]:
        if line.startswith("worktree "):
            path = Path(line[9:])
        elif line.startswith("branch "):
            branch = line[7:].removeprefix("refs/heads/")
        elif not line and path:
            out.append((path, branch))
            path, branch = None, None
    return out


def busy_paths(names=""):
    """Each path that a process has as its working directory or names in its command line; with
    `names`, only of the programs whose name starts with one of them."""
    if not os.path.isdir("/proc"):
        return busy_paths_ps(names)
    paths = []
    for pid in os.listdir("/proc"):
        if not pid.isdigit():
            continue
        try:
            with open(f"/proc/{pid}/cmdline", "rb") as f:
                command = f.read().decode(errors="replace").split("\0")
            if os.path.basename(command[0]).startswith(names):
                paths += [os.readlink(f"/proc/{pid}/cwd"), *command]
        except OSError:
            continue
    return paths


def busy_paths_ps(names):
    """macOS has no /proc: the working directories come from lsof, the command lines from ps."""
    lsof = subprocess.run(["lsof", "-a", "-d", "cwd", "-Fn"], capture_output=True, text=True).stdout
    cwd = dict(re.findall(r"^p(\d+)\nfcwd\nn(.*)$", lsof, re.M))
    paths = []
    for line in subprocess.run(["ps", "-axww", "-o", "pid=,command="], capture_output=True, text=True).stdout.splitlines():
        pid, *command = line.split()
        if command and os.path.basename(command[0]).startswith(names):
            paths += [cwd.get(pid, ""), *command]
    return paths


def is_busy(path, busy):
    root = str(path)
    return any(p == root or (root + "/") in p for p in busy)


def lock(repo):
    """Held from a look at the slots to the change, so two claims at once never get the same slot and the
    clean-up never removes one that a task just took."""
    f = open(repo / ".git" / "hb-slots.lock", "w")
    fcntl.flock(f, fcntl.LOCK_EX)
    return f


def is_merged(path):
    return git("merge-base", "--is-ancestor", "HEAD", "origin/main", cwd=path).returncode == 0


def is_claimed(path):
    """A build slot whose task has no commit yet. It looks merged too, also after it takes a newer main. Pull
    requests merge with a merge commit, so only a branch without a commit of its own has its tip on main's
    first-parent line."""
    branch = git("branch", "--show-current", cwd=path).stdout.strip()
    head = git("rev-parse", "HEAD", cwd=path).stdout.strip()
    on_main = head in git("rev-list", "--first-parent", "origin/main", cwd=path).stdout.split()
    return path.name.startswith("slot-") and branch != "" and on_main


def last_activity(path, gitdir):
    """Newest of: git index, HEAD log, target/ build dirs. Read before any `git status` touches the index."""
    candidates = [gitdir / "index", gitdir / "logs" / "HEAD", gitdir / "HEAD"]
    target = path / "target"
    if target.is_dir():
        candidates += [d for d in target.iterdir() if d.is_dir()]
    return max((c.stat().st_mtime for c in candidates if c.exists()), default=0)


def size(path):
    total = 0
    for root, _, files in os.walk(path):
        for f in files:
            try:
                total += os.lstat(os.path.join(root, f)).st_size
            except OSError:
                pass
    return total


def entries(folder):
    """Each entry of the folder with its data, without the ones that a build removes meanwhile."""
    for p in folder.glob("*"):
        with suppress(FileNotFoundError):
            yield p, p.lstat()


def unit_programs(profile):
    """Each program in build/<package>/<hash>/out/, where cargo 1.100 puts it, with its data and its target.
    Not a build script or a library: without it, cargo builds each crate that uses it again."""
    for record in profile.glob("build/*/*/fingerprint/*.json"):
        if record.stem.startswith(("bin-", "example-", "test-", "bench-")):
            unit = record.parents[1]
            for f, st in entries(unit / "out"):
                if f.is_file() and not f.suffix:
                    yield f, st, (unit.parent.name, record.stem)


def profile_of(path):
    """The target/<profile> of a file that prune_target or replaced_copies found."""
    return path.parents[4] if path.parent.name == "out" else path.parents[1]


def prune_target(target, now):
    """Old programs and old incremental sessions; cargo builds them again if needed."""
    victims = []
    for profile in (d for d in target.iterdir() if d.is_dir()):
        deps = profile / "deps"
        if deps.is_dir():
            for f in deps.iterdir():
                st = f.lstat()
                is_exe = f.is_file() and os.access(f, os.X_OK) and f.suffix not in (".so", ".rlib", ".rmeta", ".d")
                if is_exe and now - st.st_mtime > PRUNE_AGE:
                    victims.append((f, st.st_size))
        for f, st, _ in unit_programs(profile):
            if now - st.st_mtime > PRUNE_AGE and st.st_nlink == 1:  # as in replaced_copies
                victims.append((f, st.st_size))
        inc = profile / "incremental"
        if inc.is_dir():
            for d in inc.iterdir():
                if now - d.stat().st_mtime > PRUNE_AGE:
                    victims.append((d, size(d)))
    return victims


def replaced_copies(target, now, keep):
    """The programs and the incremental folders that newer builds replaced: all but the newest `keep` of
    each target and the newest KEEP_INCREMENTAL of each crate. One target/ can have both layouts of cargo."""
    victims = []
    for profile in (d for d in target.iterdir() if d.is_dir()):
        # cargo's record of each build (before 1.100): .fingerprint/<package>-<hash>/<kind and name of the target>.json
        built = {r.parent.name[-16:]: (r.parent.name[:-17], r.stem) for r in profile.glob(".fingerprint/*/*.json")}
        copies = defaultdict(list)
        for f, st in (*entries(profile / "deps"), *entries(profile / "examples")):
            if f.name[-16:] in built:  # not a library: its name goes on behind the hash
                copies[built[f.name[-16:]], keep].append((st.st_mtime, f, st))
        for f, st, built_target in unit_programs(profile):
            copies[built_target, keep].append((st.st_mtime, f, st))
        for d, st in entries(profile / "incremental"):
            copies[d.name.rpartition("-")[0], KEEP_INCREMENTAL].append((st.st_mtime, d, st))
        for (_, newest), found in copies.items():
            for mtime, p, st in sorted(found, reverse=True)[newest:]:
                # A second link is the finished program in target/<profile>: deleting this one frees nothing.
                if now - mtime > HOUR and (p.is_dir() or st.st_nlink == 1):
                    victims.append((p, size(p) if p.is_dir() else st.st_size))
    return victims


def delete_build_files(profile, files):
    """False, and nothing deleted, while a build runs. It holds cargo's own lock, so a build that starts
    now waits and then makes again what it needs. Cargo 1.100 has a .cargo-build-lock too, but each build
    also takes a shared lock on this file."""
    with open(profile / ".cargo-lock", "a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return False
        if is_busy(profile.parents[1], busy_paths(BUILD)):  # cargo holds no lock while it runs the tests
            return False
        for p in files:
            if not p.exists() or time.time() - p.lstat().st_mtime < HOUR:
                continue  # a build made it again since the plan
            if p.is_dir():
                shutil.rmtree(p, ignore_errors=True)
            else:
                p.unlink()
    return True


def gb(n):
    return f"{n / 1e9:.1f} GB"


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--apply", action="store_true", help="delete; without it, only show the plan")
    args = ap.parse_args()

    repo = Path(git("rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip()).parent
    if git("fetch", "-q", "origin", "main", cwd=repo).returncode != 0:
        sys.exit("git fetch failed: without a current origin/main no worktree counts as merged. Nothing done.")

    now, busy = time.time(), busy_paths()
    keep = 1 if shutil.disk_usage(repo).free < LOW_DISK else KEEP_PROGRAMS
    plan = []  # (action, path, bytes)
    for path, branch in worktrees(repo):
        if path == repo or not path.exists():
            continue
        in_use, target = is_busy(path, busy), path / "target"
        # tools/slot.py and tools/pr.py: their warm target/ is the point
        slot = path.name.startswith("slot-") or path == repo / ".claude" / "worktrees" / "review"
        if slot and target.is_dir():
            if is_busy(path, busy_paths(BUILD)):
                print(f"keep   {path}  (a build runs)")
                continue
            old = dict(replaced_copies(target, now, keep))
            if not in_use:
                old |= prune_target(target, now)
            plan += [("prune", p, n) for p, n in old.items()]
            continue
        if in_use:
            print(f"keep   {path}  (in use)")
            continue
        if is_claimed(path):
            print(f"keep   {path}  (claimed, no commits)")
            continue
        gitdir = Path(git("rev-parse", "--path-format=absolute", "--git-dir", cwd=path).stdout.strip())
        idle = now - last_activity(path, gitdir)
        clean = git("status", "--porcelain", cwd=path).stdout == ""
        merged = is_merged(path)
        if clean and merged and branch != "main" and idle > REMOVE_IDLE:
            plan.append(("remove worktree", path, size(path)))
        elif target.is_dir() and idle > TARGET_IDLE:
            plan.append(("delete target", target, size(target)))
        elif target.is_dir():
            plan += [("prune", p, n) for p, n in prune_target(target, now)]
        else:
            print(f"keep   {path}  (idle {idle / HOUR:.0f} h, clean={clean}, merged={merged})")

    for action in ("remove worktree", "delete target"):
        for _, p, n in (x for x in plan if x[0] == action):
            print(f"{action:16} {gb(n):>8}  {p}")
    pruned = [(p, n) for action, p, n in plan if action == "prune"]
    for target, files in groupby(pruned, key=lambda x: profile_of(x[0]).parent):
        sizes = [n for _, n in files]
        print(f"{'prune':16} {gb(sum(sizes)):>8}  {target}  ({len(sizes)} old programs and incremental dirs)")
    print(f"total {gb(sum(n for *_, n in plan))}, free now {gb(shutil.disk_usage(repo).free)}")

    if not args.apply:
        print("plan only; run with --apply to delete")
        return
    for action, p, _ in plan:
        if action == "remove worktree":
            with lock(repo):
                if is_claimed(p) or not is_merged(p):
                    print(f"skipped {p}: a task took it after the plan")
                    continue
                r = git("worktree", "remove", str(p), cwd=repo)  # never --force: git refuses if work is left
            if r.returncode != 0:
                print(f"skipped {p}: {r.stderr.strip()}")
        elif action == "delete target":
            shutil.rmtree(p, ignore_errors=True)
    for profile, files in groupby((p for p, _ in pruned), key=profile_of):
        if not delete_build_files(profile, files):
            print(f"skipped {profile}: a build runs")
    git("worktree", "prune", cwd=repo)
    print(f"done, free now {gb(shutil.disk_usage(repo).free)}")


if __name__ == "__main__":
    main()
