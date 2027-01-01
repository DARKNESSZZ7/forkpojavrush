#!/usr/bin/env python3
"""Updates a real Hyperbox to a build that is not published yet, and on from it.

    python3 packaging/update_check.py <folder> --version 0.1.86 --channel linux-x86_64 --throwaway

<folder> holds the files of the build: its full package and its feed. A release is public only when
this passes (.github/workflows/update-check.yml), because an app that cannot update stays broken: no
later release can reach it. With the installers that people have, on each system:

1. The last stable release updates to this build, and this build updates to a next version.
2. The last nightly build updates to this build. A nightly then goes back to the stable release, or
   stays when that release cannot read its data.

After each update the app starts, reports the right version, stays up and still has its data. The
next version is this build with a higher number, so it proves that this build is not a dead end.

It installs Hyperbox, replaces it and ends it: run it only on a computer that is thrown away or
that is only for tests (--throwaway), never where a person uses Hyperbox. Linux: update-check.sh in
this folder.
"""
import argparse
import ctypes
import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import zipfile
from pathlib import Path

REPO = "https://github.com/daedlock/hyperbox"
STABLE = f"{REPO}/releases/latest/download"
NIGHTLY = f"{REPO}/releases/download/nightly"
SETTINGS = """\
[updates]
channel={channel}
checkAutomatically=true
installAutomatically=true

[notifications]
closeAction=quit

[releaseCheck]
kept=yes
"""
# 0.1.84 and 0.1.85 do not say their data (crates/app/src/updater/choice.rs).
UNMARKED = "27.16.0"
# How long the new version must run.
STAYS_UP = 15


class Failed(Exception):
    pass


def say(text):
    print(f"[{time.strftime('%H:%M:%S')}] {text}", flush=True)


def run(*args, **options):
    return subprocess.run([str(a) for a in args], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, **options)


def must(*args, **options):
    done = run(*args, **options)
    if done.returncode != 0:
        raise Failed(f"{args[0]} ended with {done.returncode}: {done.stdout[-2000:]}")
    return done.stdout


def wait_for(what, seconds, test):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if result := test():
            return result
        time.sleep(0.5)
    raise Failed(f"{what}: not in {seconds} s")


def fetch(url, target):
    """Downloads a file; `None` when it does not exist."""
    for attempt in range(4):
        try:
            with urllib.request.urlopen(url, timeout=60) as answer, open(target, "wb") as out:
                shutil.copyfileobj(answer, out)
            return target
        except urllib.error.HTTPError as e:
            if e.code == 404:
                return None
            error = e
        except OSError as e:
            error = e
        time.sleep(5 * (attempt + 1))
    raise Failed(f"cannot download {url}: {error}")


def key(version):
    """The order of the versions: a nightly is older than its stable release."""
    numbers = [int(n) for n in re.findall(r"\d+", version)]
    return (*numbers[:3], 0, numbers[3]) if "-nightly." in version else (*numbers[:3], 1, 0)


def next_version(version):
    head, _, last = version.rpartition(".")
    return f"{head}.{int(last) + 1}"


def newest(feed):
    """The newest full package of a feed file."""
    assets = json.loads(Path(feed).read_text(encoding="utf-8-sig"))["Assets"]
    return max((a for a in assets if a["Type"] == "Full"), key=lambda a: key(a["Version"]))


def reads(reader, writer):
    """Whether the release `reader` can open the data of `writer` (packaging/data-format)."""
    def data(asset):
        marker = re.search(r"<!-- data: *([\d.]+) *-->", asset.get("NotesMarkdown") or "")
        return [int(n) for n in (marker[1] if marker else UNMARKED).split(".")]
    return all(a >= b for a, b in zip(data(reader), data(writer)))


def set_version(manifest, version):
    changed, count = re.subn(rb"<version>[^<]*</version>", f"<version>{version}</version>".encode(), manifest)
    if count != 1:
        raise Failed("the package's manifest does not name one version")
    return changed


class Linux:
    installer = "Hyperbox-{version}-{channel}.AppImage"
    processes = ("hyperbox", "UpdateNix")

    def __init__(self, work, channel):
        self.app = work / "app" / "Hyperbox.AppImage"
        self.env = {"APPIMAGE_EXTRACT_AND_RUN": "1", "QT_QPA_PLATFORM": "xcb"}
        # Up to 0.1.85, and since then.
        self.packages = [Path("/var/tmp/velopack/Hyperbox/packages"), self.app.parent / ".hyperbox-updates"]

    def install(self, installer):
        shutil.rmtree(self.app.parent, ignore_errors=True)
        self.app.parent.mkdir()
        shutil.copy(installer, self.app)
        self.app.chmod(0o755)

    def command(self):
        return [self.app]

    def manifest(self):
        with tempfile.TemporaryDirectory() as folder:
            run(self.app, "--appimage-extract", "usr/bin/sq.version", cwd=folder)
            return (Path(folder) / "squashfs-root/usr/bin/sq.version").read_bytes()

    def running(self, name):
        return run("pgrep", "-x", name).stdout.split()

    def end(self, name):
        run("pkill", "-9", "-x", name)

    def quit(self, _pid):
        """Ctrl+Q. The click gives the window the keyboard: there is no window manager."""
        x11, test = ctypes.CDLL("libX11.so.6"), ctypes.CDLL("libXtst.so.6")
        x11.XOpenDisplay.restype = ctypes.c_void_p
        x11.XStringToKeysym.restype = ctypes.c_ulong
        x11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        display = ctypes.c_void_p(x11.XOpenDisplay(None))
        test.XTestFakeMotionEvent(display, -1, 1200, 750, 0)
        for down in (1, 0):
            test.XTestFakeButtonEvent(display, 1, down, 0)
        x11.XSync(display, 0)
        time.sleep(0.3)
        codes = [x11.XKeysymToKeycode(display, x11.XStringToKeysym(k)) for k in (b"Control_L", b"q")]
        for code, down in ((codes[0], 1), (codes[1], 1), (codes[1], 0), (codes[0], 0)):
            test.XTestFakeKeyEvent(display, code, down, 0)
        x11.XSync(display, 0)
        x11.XCloseDisplay(display)

    def renumber(self, folder, version):
        """The package holds one AppImage: a runtime and a file system with the manifest in it."""
        image, root = folder / "lib/app/Hyperbox.AppImage", folder / "root"
        image.chmod(0o755)
        offset = int(must(image, "--appimage-offset"))
        must("unsquashfs", "-q", "-n", "-o", offset, "-d", root, image)
        manifest = root / "usr/bin/sq.version"
        manifest.write_bytes(set_version(manifest.read_bytes(), version))
        must("mksquashfs", root, folder / "fs", "-root-owned", "-noappend", "-quiet", "-no-progress",
             "-comp", "zstd", "-Xcompression-level", "1")
        with open(image, "rb") as old:
            runtime = old.read(offset)
        image.write_bytes(runtime + (folder / "fs").read_bytes())
        (folder / "fs").unlink()
        shutil.rmtree(root)


class Mac:
    installer = "Hyperbox-{version}-{channel}.dmg"
    processes = ("hyperbox", "UpdateMac")

    def __init__(self, _work, _channel):
        self.app = Path("/Applications/Hyperbox.app")
        self.env = {}
        self.packages = [Path.home() / "Library/Caches/velopack/Hyperbox/packages"]

    def install(self, installer):
        shutil.rmtree(self.app, ignore_errors=True)
        with tempfile.TemporaryDirectory() as mount:
            must("hdiutil", "attach", "-nobrowse", "-readonly", "-quiet", "-mountpoint", mount, installer)
            try:
                must("ditto", f"{mount}/Hyperbox.app", self.app)
            finally:
                run("hdiutil", "detach", "-quiet", "-force", mount)

    def command(self):
        return [self.app / "Contents/MacOS/hyperbox"]

    def manifest(self):
        return (self.app / "Contents/MacOS/sq.version").read_bytes()

    def pattern(self, name):
        """Only the installed app: a test Mac can also run other builds."""
        return ("-f", f"^{self.command()[0]}") if name == "hyperbox" else ("-x", name)

    def running(self, name):
        return run("pgrep", *self.pattern(name)).stdout.split()

    def end(self, name):
        run("pkill", "-9", *self.pattern(name))

    def quit(self, pid):
        """The system's own quit request."""
        must("osascript", "-l", "JavaScript", "-e",
             f'ObjC.import("AppKit"); $.NSRunningApplication.runningApplicationWithProcessIdentifier({pid}).terminate')

    def renumber(self, folder, version):
        set_version_files(folder, version)


class Windows:
    installer = "Hyperbox-{version}-{channel}-Setup.exe"
    processes = ("hyperbox.exe", "Update.exe")

    def __init__(self, _work, _channel):
        self.root = Path(os.environ["LOCALAPPDATA"]) / "Hyperbox"
        self.env = {}
        self.packages = [self.root / "packages"]

    def install(self, installer):
        if (self.root / "Update.exe").exists():
            run(self.root / "Update.exe", "--silent", "--uninstall")
            wait_for("the uninstall", 60, lambda: not (self.root / "current").exists())
        must(installer, "--silent")

    def command(self):
        return [self.root / "current" / "hyperbox.exe"]

    def manifest(self):
        return (self.root / "current" / "sq.version").read_bytes()

    def running(self, name):
        rows = run("tasklist", "/FO", "CSV", "/NH", "/FI", f"IMAGENAME eq {name}").stdout
        return re.findall(rf'^"{re.escape(name)}","(\d+)"', rows, re.M)

    def end(self, name):
        run("taskkill", "/F", "/IM", name)

    def quit(self, pid):
        """Closes the window; `closeAction` in the settings makes that a quit."""
        run("taskkill", "/PID", pid)

    def renumber(self, folder, version):
        set_version_files(folder, version)


def set_version_files(folder, version):
    manifests = list(folder.rglob("sq.version"))
    if not manifests:
        raise Failed("no sq.version in the package")
    for manifest in manifests:
        manifest.write_bytes(set_version(manifest.read_bytes(), version))


def make_next(system, build, asset, folder):
    """The build once more, with the next version number, and its feed. Its program still reports
    the build's own number."""
    version = next_version(asset["Version"])
    folder.mkdir()
    package = folder / asset["FileName"].replace(asset["Version"], version)
    source = build / asset["FileName"]
    with tempfile.TemporaryDirectory(dir=folder.parent) as temp, zipfile.ZipFile(source) as old:
        temp = Path(temp)
        old.extractall(temp)
        system.renumber(temp, version)
        with zipfile.ZipFile(package, "w", zipfile.ZIP_DEFLATED, compresslevel=1) as new:
            for entry in old.infolist():
                if entry.is_dir():
                    continue
                data = (temp / entry.filename).read_bytes()
                if entry.filename.endswith(".nuspec"):
                    data = set_version(data, version)
                entry.file_size = len(data)
                new.writestr(entry, data)
    data = package.read_bytes()
    asset = {**asset, "Version": version, "FileName": package.name, "Size": len(data),
             "SHA1": hashlib.sha1(data).hexdigest().upper(), "SHA256": hashlib.sha256(data).hexdigest().upper()}
    return asset, folder


class Check:
    def __init__(self, system, work, channel):
        self.system, self.channel = system, channel
        self.home, self.feed = work / "home", work / "feed"
        self.output = work / "output.txt"
        self.env = {**os.environ, **system.env, "HYPERBOX_HOME": str(self.home),
                    "HYPERBOX_UPDATE_FEED": str(self.feed), "HYPERBOX_NO_ANALYTICS": "1", "RUST_LOG": "info"}

    def installed(self):
        try:
            return re.search(rb"<version>(.*?)</version>", self.system.manifest())[1].decode()
        except (OSError, TypeError):  # in the middle of an install
            return None

    def app(self):
        return self.system.running(self.system.processes[0])

    def busy(self):
        return any(self.system.running(name) for name in self.system.processes)

    def end(self):
        for name in self.system.processes:
            self.system.end(name)
        wait_for("the end of the app", 20, lambda: not self.busy())

    def fresh(self, asset, installer, base=None):
        """A new install with a new home. `base`: the package that an app updated before has kept,
        so that the next update uses the delta."""
        self.end()
        for folder in [self.home, *self.system.packages]:
            shutil.rmtree(folder, ignore_errors=True)
        # Setup starts the app, which must find these.
        self.publish(asset, None)
        self.follow(asset["Version"])
        os.environ.update(self.env)
        self.system.install(installer)
        self.expect(asset["Version"])
        self.end()
        if base:
            for folder in self.system.packages:
                folder.mkdir(parents=True, exist_ok=True, mode=0o700)
                shutil.copy(base, folder)

    def follow(self, version):
        channel = "nightly" if "-nightly." in version else "stable"
        settings = self.home / "settings.conf"
        self.home.mkdir(exist_ok=True)
        if settings.exists():
            text, count = re.subn(r"(?m)^channel=.*$", f"channel={channel}", settings.read_text())
            if count != 1:
                raise Failed("the settings lost the followed version")
            settings.write_text(text)
        else:
            settings.write_text(SETTINGS.format(channel=channel))

    def publish(self, asset, folder):
        """Makes `asset` the newest version. Both feeds have it: 0.1.85 reads one feed for all."""
        shutil.rmtree(self.feed, ignore_errors=True)
        for feed in (self.feed, self.feed / "nightly"):
            feed.mkdir()
            source = folder / f"releases.{self.channel}.json" if folder else None
            if source and source.exists():
                shutil.copy(source, feed)
            else:
                (feed / f"releases.{self.channel}.json").write_text(json.dumps({"Assets": [asset]}))
            for package in folder.glob(f"Hyperbox-{asset['Version']}-{self.channel}-*.nupkg") if folder else ():
                shutil.copy(package, feed)

    def expect(self, version):
        if (found := self.installed()) != version:
            raise Failed(f"installed: {found}, not {version}")

    def logs(self):
        return "".join(p.read_text(errors="replace") for p in sorted((self.home / "logs").glob("hyperbox.log*")))

    def start(self, version, reports=None):
        """Starts the app, which must be `version`."""
        self.expect(version)
        line = f"version: Hyperbox {reports or version} ("
        starts = self.logs().count(line)
        with open(self.output, "ab") as output:
            subprocess.Popen([str(a) for a in self.system.command()], env=self.env, stdout=output, stderr=output)
        wait_for(f"the start of {version}", 60,
                 lambda: self.app() and self.logs().count(line) > starts)

    def downloaded(self, version):
        name = f"Hyperbox-{version}-{self.channel}-full.nupkg"
        return any((p / name).exists() and not list(p.glob("*.partial")) for p in self.system.packages)

    def quit(self):
        for _ in range(5):
            if not (pids := self.app()):
                return
            self.system.quit(pids[0])
            try:
                wait_for("the quit", 10, lambda: not self.app())
            except Failed:
                say("the app did not quit: again")
        if self.app():
            raise Failed("the app does not quit")

    def stays_up(self, version, reports=None):
        self.start(version, reports)
        pids = self.app()
        time.sleep(STAYS_UP)
        if self.app() != pids:
            raise Failed(f"{version} does not stay up")
        self.expect(version)
        if "kept=yes" not in (self.home / "settings.conf").read_text():
            raise Failed("the settings are lost")
        with sqlite3.connect(f"file:{(self.home / 'mail.sqlite').as_posix()}?mode=ro", uri=True) as mail:
            if mail.execute("pragma quick_check").fetchone()[0] != "ok":
                raise Failed("the mail store is damaged")
        mail.close()

    def update(self, old, new, folder, reports=None):
        """`old` finds `new`, downloads it, installs it at the quit, and `new` runs."""
        self.publish(new, folder)
        old, new = old["Version"], new["Version"]
        if old == new:
            raise Failed(f"{old} to itself is no update")
        began = time.monotonic()
        self.start(old)
        wait_for(f"the download of {new}", 120, lambda: self.downloaded(new))
        time.sleep(3)
        self.quit()
        wait_for(f"the install of {new}", 120, lambda: self.installed() == new)
        wait_for("the end of the updater", 60, lambda: not self.busy())
        self.stays_up(new, reports)
        self.quit()
        self.expect(new)
        say(f"OK {old} -> {new} ({time.monotonic() - began:.0f} s)")

    def stays(self, build, stable, folder):
        """The person chose Stable, and the stable release cannot read the data."""
        self.publish(stable, folder)
        self.stays_up(build["Version"])
        if self.downloaded(stable["Version"]):
            raise Failed(f"{stable['Version']} cannot read the data and was downloaded")
        self.quit()
        self.expect(build["Version"])
        say(f"OK {build['Version']} waits: {stable['Version']} cannot read its data")

    def report(self):
        """What the logs say, after a failure."""
        say(f"installed: {self.installed()}; running: {self.app()}")
        for folder in self.system.packages:
            say(f"{folder}: {sorted(p.name for p in folder.glob('*'))}")
        print(self.logs()[-8000:])
        if self.output.exists():
            print(self.output.read_text(errors="replace")[-4000:])


def published(url, channel, folder, system):
    """The newest published version of a feed, its installer and its package; `None` without one."""
    folder.mkdir()
    feed = fetch(f"{url}/releases.{channel}.json", folder / f"releases.{channel}.json")
    if not feed:
        return None
    asset = newest(feed)
    # The last release has an own address: a newer one can come out while this runs.
    base = f"{REPO}/releases/download/v{asset['Version']}" if url == STABLE else url
    files = [asset["FileName"], system.installer.format(version=asset["Version"], channel=channel)]
    package, installer = (fetch(f"{base}/{name}", folder / name) for name in files)
    if not package or not installer:
        raise Failed(f"{asset['Version']} has no {' or no '.join(files)}")
    return asset, folder, installer


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("folder", type=Path)
    parser.add_argument("--version", required=True)
    parser.add_argument("--channel", required=True, help="for example linux-x86_64")
    parser.add_argument("--stable", default=STABLE, help="the folder of the published stable feed")
    parser.add_argument("--nightly", default=NIGHTLY, help="the folder of the published nightly feed")
    parser.add_argument("--throwaway", action="store_true", help="this computer has no Hyperbox to lose")
    args = parser.parse_args()
    if not args.throwaway:
        parser.error("it replaces the Hyperbox of this computer: run it on a throwaway one, with --throwaway")

    build = newest(args.folder / f"releases.{args.channel}.json")
    if build["Version"] != args.version:
        raise SystemExit(f"::error::the feed's newest version is {build['Version']}, not {args.version}")
    # A short path: Windows limits their length.
    work = Path(tempfile.mkdtemp(prefix="hbu")).resolve()
    system = {"linux": Linux, "darwin": Mac, "win32": Windows}[sys.platform](work, args.channel)
    check = Check(system, work, args.channel)
    try:
        stable = published(args.stable, args.channel, work / "stable", system)
        if not stable:
            raise Failed("the last stable release has no feed of this system")
        say(f"the last stable release: {stable[0]['Version']}")
        nightly = published(args.nightly, args.channel, work / "nightly", system)
        following = make_next(system, args.folder, build, work / "next")

        check.fresh(stable[0], stable[2], base=stable[1] / stable[0]["FileName"])
        # A stable release takes a nightly only when the person chose Nightly.
        check.follow(args.version)
        if stable[0]["Version"] == args.version:
            say("this build is that release: no update to it")
        else:
            check.update(stable[0], build, args.folder)
        check.update(build, *following, reports=args.version)

        if nightly and key(nightly[0]["Version"]) < key(args.version):
            say(f"the last nightly build: {nightly[0]['Version']}")
            check.fresh(nightly[0], nightly[2])
            check.update(nightly[0], build, args.folder)
        if "-nightly." in args.version:
            check.follow(stable[0]["Version"])
            if reads(stable[0], build):
                check.update(build, stable[0], stable[1])
            else:
                check.stays(build, stable[0], stable[1])
    except Failed as e:
        check.report()
        print(f"::error::{args.channel}: {e}. Hyperbox {args.version} must not be published: "
              "its updates can leave people without a working app")
        raise SystemExit(1)
    finally:
        check.end()
        shutil.rmtree(work, ignore_errors=True)
    say(f"Hyperbox {args.version} updates on {args.channel}")


if __name__ == "__main__":
    main()
