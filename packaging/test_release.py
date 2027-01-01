#!/usr/bin/env python3
"""Tests of release_plan.py, publish_nightly.py, update_check.py, run_again.py and discord-release.py: `python3 packaging/test_release.py`.

The release workflow runs them before it makes a tag."""
import importlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from publish_nightly import outdated
from release_plan import plan
from run_again import only_machines_missed
from update_check import key, newest, next_version, reads

discord = importlib.import_module("discord-release")

HERE = Path(__file__).parent


class Plan(unittest.TestCase):
    tags = {"v0.1.9": "a", "v0.1.85": "b", "v0.1.86-nightly.9": "c", "v0.1.86-nightly.10": "d", "v0.0.1-dev": "e"}

    def plan(self, head="new", **options):
        return plan(options.pop("tags", self.tags), head, options.pop("channel", "stable"), **options)

    def test_a_nightly_counts_up_to_the_next_stable(self):
        out = self.plan(channel="nightly")
        self.assertEqual((out["version"], out["sha"], out["skip"]), ("0.1.86-nightly.11", "new", "false"))
        self.assertEqual((out["previous"], out["tested"]), ("0.1.85", "false"))

    def test_the_count_starts_again_after_a_stable_release(self):
        out = self.plan(channel="nightly", tags={**self.tags, "v0.1.86": "d"})
        self.assertEqual(out["version"], "0.1.87-nightly.1")

    def test_a_commit_gets_one_nightly(self):
        self.assertEqual(self.plan("d", channel="nightly")["skip"], "true")
        self.assertEqual(self.plan("d", channel="nightly", dry_run=True)["skip"], "false")

    def test_a_stable_release_is_the_newest_nightly(self):
        out = self.plan()
        self.assertEqual((out["version"], out["sha"], out["tested"]), ("0.1.86", "d", "true"))

    def test_a_stable_release_of_a_chosen_nightly(self):
        out = self.plan(source="0.1.86-nightly.9", bump="minor")
        self.assertEqual((out["version"], out["sha"], out["tested"]), ("0.2.0", "c", "true"))

    def test_a_stable_release_of_main(self):
        out = self.plan(source="main")
        self.assertEqual((out["sha"], out["tested"]), ("new", "false"))

    def test_a_nightly_older_than_the_last_stable_release_is_not_released(self):
        out = self.plan(tags={**self.tags, "v0.1.86": "d"})
        self.assertEqual((out["version"], out["sha"], out["tested"]), ("0.1.87", "new", "false"))

    def test_the_changes_start_at_the_last_published_release(self):
        tags = {**self.tags, "v0.1.86": "d"}  # its run stopped before it was public
        for channel, version in (("stable", "0.1.87"), ("nightly", "0.1.87-nightly.1")):
            out = self.plan(channel=channel, tags=tags, published="v0.1.85")
            self.assertEqual((out["version"], out["previous"]), (version, "0.1.85"))

    def test_a_dry_run_builds_its_own_commit(self):
        self.assertEqual(self.plan(dry_run=True)["sha"], "new")

    def test_wrong_inputs_stop(self):
        for options in ({"version": "0.1.85"}, {"version": "1.0"}, {"source": "0.1.86-nightly.99"}, {"source": "v0.1.85"}):
            with self.subTest(options), self.assertRaises(ValueError):
                self.plan(**options)


class Publish(unittest.TestCase):
    def test_only_the_last_nightlys_packages_stay(self):
        def files(version):
            return [f"Hyperbox-{version}-linux-x86_64{end}" for end in (".AppImage", "-full.nupkg", "-delta.nupkg")]

        old, last, new = (files(f"0.1.86-nightly.{n}") for n in (8, 9, 10))
        shared = ["releases.linux-x86_64.json", "SHA256SUMS", "install.sh"]
        self.assertEqual(outdated(old + last + new + shared, "0.1.86-nightly.10"), sorted(old + last[:1]))
        self.assertEqual(outdated(new + shared, "0.1.86-nightly.10"), [])

    def test_the_feeds_go_up_after_the_packages_and_the_version_tag(self):
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            files, log = root / "files", root / "log"
            files.mkdir()
            for name in ("Hyperbox-0.1.86-nightly.2-linux-x86_64-full.nupkg", "releases.linux-x86_64.json", "SHA256SUMS"):
                (files / name).touch()
            gh = root / "gh"
            gh.write_text(
                f"""#!/bin/sh
echo "$*" >> {log}
case "$*" in
  *"--json assets") echo '{{"assets": [{{"name": "Hyperbox-0.1.86-nightly.1-linux-x86_64.AppImage"}}]}}' ;;
  "api repos/o/r/git/ref/"*|*"--json tagName") exit 1 ;;
esac
"""
            )
            gh.chmod(0o755)
            subprocess.run(
                [sys.executable, HERE / "publish_nightly.py", files, "--version", "0.1.86-nightly.2", "--sha", "abc", "--previous", "0.1.85"],
                check=True, capture_output=True,
                env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}", "GITHUB_REPOSITORY": "o/r"},
            )
            lines = log.read_text().splitlines()

        def step(*parts):
            return next(i for i, line in enumerate(lines) if all(p in line for p in parts))

        steps = [
            step("release create nightly", "--prerelease"),
            step("release upload", "-full.nupkg", "SHA256SUMS"),
            step("ref=refs/tags/v0.1.86-nightly.2"),
            step("release upload", "releases.linux-x86_64.json"),
            step("release delete-asset nightly Hyperbox-0.1.86-nightly.1-linux-x86_64.AppImage"),
        ]
        self.assertEqual(steps, sorted(steps))


class UpdateCheck(unittest.TestCase):
    def test_a_nightly_is_older_than_its_stable_release(self):
        versions = ["0.1.86", "0.1.86-nightly.10", "0.1.85", "0.1.86-nightly.9", "0.2.0"]
        self.assertEqual(sorted(versions, key=key),
                         ["0.1.85", "0.1.86-nightly.9", "0.1.86-nightly.10", "0.1.86", "0.2.0"])

    def test_the_next_version_is_newer(self):
        self.assertEqual(next_version("0.1.99"), "0.1.100")
        self.assertEqual(next_version("0.1.86-nightly.9"), "0.1.86-nightly.10")

    def test_the_newest_full_package_of_a_feed(self):
        assets = [("0.1.9", "Full"), ("0.1.86", "Full"), ("0.1.87", "Delta")]
        with tempfile.TemporaryDirectory() as folder:
            feed = Path(folder, "releases.linux-x86_64.json")
            # vpk writes a byte order mark.
            feed.write_text(json.dumps({"Assets": [{"Version": v, "Type": t} for v, t in assets]}), "utf-8-sig")
            self.assertEqual(newest(feed)["Version"], "0.1.86")

    def test_a_release_reads_the_data_of_the_same_or_an_older_format(self):
        def data(marker):
            return {"NotesMarkdown": f"- A change\n\n<!-- data: {marker} -->\n"}
        self.assertTrue(reads(data("28.16.0"), data("27.16.0")))
        self.assertFalse(reads(data("28.16.0"), data("28.17.0")))
        # 0.1.85 has no marker.
        self.assertTrue(reads({}, data("27.16.0")))
        self.assertFalse(reads({"NotesMarkdown": None}, data("28.16.0")))


class Discord(unittest.TestCase):
    NOTES = "* Composer: Keep the text by @a in https://github.com/o/r/pull/7\n* @everyone **hi** by @b in https://github.com/o/r/pull/8"

    def post(self, tag, notes=NOTES):
        return discord.message({"tagName": tag, "body": notes, "url": "https://example.com/notes"})

    def test_a_nightly_has_its_own_name_and_emoji(self):
        stable, nightly = self.post("v0.1.86"), self.post("v0.1.87-nightly.2")
        self.assertEqual((stable["username"], stable["avatar_url"]), ("Hyperbox", discord.AVATAR))
        self.assertEqual((nightly["username"], nightly["avatar_url"]), ("Hyperbox Nightly", discord.AVATAR))
        self.assertTrue(stable["content"].startswith(f"{discord.HYPERBOX} **Hyperbox 0.1.86**"))
        self.assertTrue(nightly["content"].startswith(f"{discord.HYPERBOX_NIGHTLY} **Hyperbox 0.1.87-nightly.2**"))
        for post in (stable, nightly):
            self.assertIn(" Keep the text [#7](<https://github.com/o/r/pull/7>)", post["content"])
            self.assertNotIn("@everyone", post["content"])
        self.assertIn("install.sh", stable["content"])
        self.assertNotIn("install.sh", nightly["content"])

    def test_a_long_night_fits_in_one_post(self):
        notes = "\n".join(f"* {'x' * 80} by @a in https://github.com/o/r/pull/{n}" for n in range(90))
        content = self.post("v0.1.87-nightly.2", notes)["content"]
        self.assertLessEqual(len(content), 2000)
        self.assertRegex(content, r"…and \d+ more\n")

    def test_the_changes_start_at_the_nightly_before(self):
        tags = ["v0.1.85", "v0.1.85-nightly.2", "v0.1.87-nightly.9", "v0.1.87-nightly.10", "v0.1.87-nightly.11", "v0.1.86"]
        self.assertEqual(discord.nightly_before("v0.1.87-nightly.11", tags), "v0.1.87-nightly.10")
        self.assertEqual(discord.nightly_before("v0.1.87-nightly.9", tags), "v0.1.85-nightly.2")
        self.assertIsNone(discord.nightly_before("v0.1.85-nightly.2", tags))


class RunAgain(unittest.TestCase):
    messages = {1: ["The job was not acquired by Runner of type hosted even after multiple attempts"],
                2: ["Process completed with exit code 1."], 3: []}

    def again(self, *jobs):
        return only_machines_missed([{"id": i, "conclusion": c} for i, c in jobs], self.messages.get)

    def test_a_job_without_a_machine_runs_again(self):
        self.assertTrue(self.again((1, "cancelled"), (3, "success"), (3, "skipped")))

    def test_a_job_that_failed_does_not_run_again(self):
        self.assertFalse(self.again((2, "failure")))
        self.assertFalse(self.again((1, "cancelled"), (2, "failure")))
        self.assertFalse(self.again((3, "cancelled")))
        self.assertFalse(self.again((3, "success")))


if __name__ == "__main__":
    unittest.main()
