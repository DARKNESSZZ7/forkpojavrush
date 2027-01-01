#!/usr/bin/env python3
"""Runs the failed jobs of a workflow run again, when GitHub had no machine for each of them.

    python3 packaging/run_again.py <run id>

A job that ran and failed is a real failure: then nothing runs again. Needs `gh` with GH_TOKEN and
GITHUB_REPOSITORY."""
import json
import os
import subprocess
import sys

NO_MACHINE = "was not acquired by Runner"


def only_machines_missed(jobs, messages):
    """`messages(job id)`: what GitHub wrote on the job."""
    failed = [j for j in jobs if j["conclusion"] not in ("success", "skipped", "neutral")]
    return bool(failed) and all(any(NO_MACHINE in m for m in messages(j["id"])) for j in failed)


def main():
    repo, run = os.environ["GITHUB_REPOSITORY"], sys.argv[1]

    def api(path, items):
        out = subprocess.run(["gh", "api", "--paginate", f"repos/{repo}/{path}", "-q", f"{items}[] | @json"],
                             check=True, text=True, stdout=subprocess.PIPE).stdout
        return [json.loads(line) for line in out.splitlines()]

    jobs = api(f"actions/runs/{run}/jobs", ".jobs")
    if only_machines_missed(jobs, lambda job: [a["message"] or "" for a in api(f"check-runs/{job}/annotations", ".")]):
        subprocess.run(["gh", "run", "rerun", run, "--failed", "--repo", repo], check=True)
        print("GitHub had no machine for a job: it runs again")
    else:
        print("a job ran and failed: nothing runs again")


if __name__ == "__main__":
    main()
