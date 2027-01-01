#!/usr/bin/env python3
"""Makes the README film (docs/images/<theme>-film.webp): the first run of the demo app, from the
welcome page to the inbox, as an animated WebP that loops.

    python3 tools/readme_film.py            # dark and light
    python3 tools/readme_film.py dark       # one theme
    python3 tools/readme_film.py --frames DIR dark   # encode frames made before

The capture driver (crates/app/tests/capture/ReadmeFilm.qml) saves a frame about every 33 ms and
names each by the time since the first one. A grab can come late, so the film takes, for each of its
own frames, the last grab made at or before that time: the motion keeps the app's real timing.
The film's end fades into its first frame, so the loop has no cut. The frames are lossless: a lossy
animated WebP keeps a pixel that changed only a little, and a slow fade on the dark ground then
left the last step's card on screen. Needs ffmpeg with libwebp.
"""

import argparse
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DRIVER = ROOT / "crates/app/tests/capture/ReadmeFilm.qml"
FPS = 25
FADE = 0.5  # seconds: the end into the first frame
SIZE = (1280, 800)


def capture(theme, folder):
    env = {**os.environ, "QSG_USE_SIMPLE_ANIMATION_DRIVER": "1", "TMPDIR": str(folder / "home")}
    (folder / "home").mkdir(parents=True, exist_ok=True)
    (folder / theme).mkdir(exist_ok=True)
    cmd = [sys.executable, str(ROOT / "tools/hb.py"), "capture", str(DRIVER), str(folder / "film.png"), *map(str, SIZE), theme]
    run = subprocess.run(cmd, env=env, stderr=subprocess.PIPE, text=True)
    failed = [line for line in run.stderr.splitlines() if "FAIL" in line or "time limit" in line]
    if run.returncode != 0 or failed:
        sys.exit(f"the {theme} capture failed: " + "; ".join(failed))


def frames(folder):
    """(ms, path) of each grab, in order."""
    found = sorted((int(m.group(1)), p) for p in folder.iterdir() if (m := re.fullmatch(r"f\d+-(\d+)\.bmp", p.name)))
    if len(found) < FPS:
        sys.exit(f"{folder}: too few frames")
    return found


def encode(theme, folder, out):
    grabs = frames(folder / theme)
    length = grabs[-1][0] / 1000
    # The concat list holds each grab for as long as it was the newest one.
    with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as listing:
        for (ms, path), (after, _) in zip(grabs, grabs[1:] + [(grabs[-1][0] + 1000 // FPS, None)]):
            listing.write(f"file '{path}'\nduration {(after - ms) / 1000:.3f}\n")
        listing.write(f"file '{grabs[-1][1]}'\n")
    first = grabs[0][1]
    graph = (f"[0]fps={FPS},format=rgb24,setpts=PTS-STARTPTS[film];"
             f"[1]fps={FPS},format=rgb24[first];"
             f"[film][first]xfade=transition=fade:duration={FADE}:offset={length - FADE:.3f}")
    subprocess.run(["ffmpeg", "-loglevel", "error", "-y",
                    "-f", "concat", "-safe", "0", "-i", listing.name,
                    "-loop", "1", "-t", str(FADE + 0.1), "-i", str(first),
                    "-filter_complex", graph,
                    "-c:v", "libwebp_anim", "-lossless", "1", "-quality", "100", "-compression_level", "6",
                    "-loop", "0", str(out)], check=True)
    os.unlink(listing.name)
    print(f"{out}: {length:.1f} s, {out.stat().st_size / 1e6:.1f} MB")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("themes", nargs="*", default=["dark", "light"])
    ap.add_argument("--frames", type=Path, help="a folder with <theme>/f*.bmp from an earlier capture")
    args = ap.parse_args()
    with tempfile.TemporaryDirectory(prefix="hyperbox-film-") as scratch:
        folder = args.frames or Path(scratch)
        for theme in args.themes:
            if not args.frames:
                capture(theme, folder)
            encode(theme, folder, ROOT / "docs/images" / f"{theme}-film.webp")


if __name__ == "__main__":
    main()
