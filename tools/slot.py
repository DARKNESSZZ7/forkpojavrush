#!/usr/bin/env python3
"""Build slots: a fixed set of worktrees that keep their warm target/ from task to task.

A new worktree compiles every crate and all cxx-qt C++ again (minutes). A slot keeps its path, so
cargo and sccache reuse almost everything and a new task builds in about the time of a rebuild.

    python3 tools/slot.py claim <task-branch>   # print the path of a free slot, on a new branch from origin/main
    python3 tools/slot.py join <task-branch>    # print the slot that holds this branch (review, fix rounds)
    python3 tools/slot.py warm                  # build origin/main in every free slot, lowest priority
    python3 tools/slot.py list

A slot is free when no process uses it, it has no uncommitted work, and its branch has commits of
its own that are all in origin/main, or it has no branch. To give back a slot without commits, run
`git switch --detach` in it. Nothing is deleted: `git switch` refuses if work is left.

`claim` takes the free slot that built the app last, as it is the warmest. When no free slot has a build
of the app, it takes the first one: it is cold, and its first build takes minutes and tens of GB.
"""

import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

SLOTS = 4  # at most 2 cargo-heavy agents run at once; reviewers take the other slots
FETCH_LIMIT = 60  # seconds

sys.path.insert(0, str(Path(__file__).parent))
from disk_clean import LOW_DISK, busy_paths, gb, git, is_busy, is_claimed, is_merged, lock  # noqa: E402
from hb import match_qt  # noqa: E402


def repo_root():
    return Path(git("rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip()).parent


def slot_paths(repo):
    return [repo / ".claude" / "worktrees" / f"slot-{n}" for n in range(1, SLOTS + 1)]


def fetch(repo):
    """Never call it in the lock: a fetch that hangs would hold every other claim. When two fetches get the
    same new commit, one of them fails, as the other writes the ref: a failure gets two more tries."""
    end = time.monotonic() + FETCH_LIMIT
    for _ in range(3):
        # Its own session: the limit also ends the program that talks to origin, and no password prompt waits.
        with subprocess.Popen(["git", "fetch", "-q", "origin"], cwd=repo, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True, start_new_session=True) as p:
            try:
                error = p.communicate(timeout=end - time.monotonic())[0].strip()
            except subprocess.TimeoutExpired:
                os.killpg(p.pid, signal.SIGTERM)  # git removes its lock files
                error = f"it did not end in {FETCH_LIMIT} s"
                break
        if p.returncode == 0:
            return
        time.sleep(1)
    sys.exit(f"git fetch failed; cannot tell which slots are free: {error}\n"
             "Run `git fetch` to find the cause, then run this command again.")


def claim_file(path):
    return Path(git("rev-parse", "--path-format=absolute", "--git-dir", cwd=path).stdout.strip()) / "hb-slot-claim"


def state(path, busy):
    if not path.exists():
        return "free (new)"
    if is_busy(path, busy):
        return "in use"
    if git("status", "--porcelain", cwd=path).stdout:
        return "uncommitted work"
    if not is_merged(path):
        return "work not merged"
    return "claimed, no commits" if is_claimed(path) else "free"


def last_build(path):
    """When this slot last built the app; 0 without one, as some crates in target/ do not make it warm."""
    programs = [path / "target" / "debug" / name for name in ("hyperbox", "hyperbox-capture")]
    return max((p.stat().st_mtime for p in programs if p.exists()), default=0)


def main():
    repo = repo_root()
    fetch(repo)
    if sys.argv[1:2] == ["warm"]:
        warm(repo)
        return
    with lock(repo):
        busy = busy_paths()
        if sys.argv[1:2] == ["list"]:
            for p in slot_paths(repo):
                branch = git("branch", "--show-current", cwd=p).stdout.strip() if p.exists() else ""
                print(f"{p.name}  {state(p, busy):18} {branch}")
            return
        if len(sys.argv) != 3 or sys.argv[1] not in ("claim", "join"):
            sys.exit(__doc__)
        branch = sys.argv[2]
        if sys.argv[1] == "join":
            for p in slot_paths(repo):
                if p.exists() and git("branch", "--show-current", cwd=p).stdout.strip() == branch:
                    print(p)
                    return
            sys.exit(f"no slot holds {branch}")
        free = [p for p in slot_paths(repo) if state(p, busy).startswith("free")]
        if not free:
            sys.exit("no free slot; use a normal worktree (it builds cold) or wait")
        p = max(free, key=last_build)  # the first one when all are cold
        if p.exists():
            r = git("switch", "-c", branch, "origin/main", cwd=p)
        else:
            r = git("worktree", "add", "-b", branch, str(p), "origin/main", cwd=repo)
        if r.returncode != 0:
            sys.exit(r.stderr.strip())
        copy_env(repo, p)
        # Copies of this tool on branches of an older main still look for it.
        claim_file(p).write_text(f"{branch} {git('rev-parse', 'HEAD', cwd=p).stdout.strip()}\n")
        print(p)


def copy_env(repo, slot):
    env = repo / ".env"  # local keys (gitignored); a checkout without it builds a different app
    copy = slot / ".env"
    # Again when the project's .env changed (a new key): an old copy builds without it.
    if env.exists() and (not copy.exists() or copy.stat().st_mtime < env.stat().st_mtime):
        shutil.copy2(env, copy)


def low_disk(repo):
    free = shutil.disk_usage(repo).free
    if free < LOW_DISK:
        print(f"stopped: {gb(free)} free, less than {gb(LOW_DISK)}; run python3 tools/disk_clean.py --apply")
    return free < LOW_DISK


def warm(repo):
    """After a merge: each free slot moves to origin/main and builds the app and capture tool, so
    the next agent starts warm. A slot that is building counts as in use, so claim skips it. It stops
    before it fills the disk."""
    for p in slot_paths(repo):
        if low_disk(repo):
            return
        with lock(repo):
            s = state(p, busy_paths())
            if s == "free (new)":
                r = git("worktree", "add", "--detach", str(p), "origin/main", cwd=repo)
            elif s.startswith("free"):
                r = git("switch", "--detach", "origin/main", cwd=p)
            else:
                print(f"{p.name}: {s}, not warmed")
                continue
        if r.returncode != 0:
            print(f"{p.name}: {r.stderr.strip()}")
            continue
        copy_env(repo, p)
        match_qt(p, p / "target")
        # `check` compiles every dependency again in its own form (about 7 min cold), so warm both.
        env = {**os.environ, "CARGO_BUILD_JOBS": "2"}
        for args in (["build", "--bin", "hyperbox", "--bin", "hyperbox-capture"], ["check", "--tests"]):
            code = subprocess.run(["nice", "-n", "19", "cargo", *args, "-p", "hyperbox"], cwd=p, env=env).returncode
            print(f"{p.name}: warm {args[0]} {'done' if code == 0 else 'failed'}")
    # The PR review worktree (tools/pr.py) too, so the next PR that changes only QML needs no build.
    if not low_disk(repo):
        subprocess.run([sys.executable, Path(__file__).with_name("pr.py"), "warm"])


if __name__ == "__main__":
    main()
