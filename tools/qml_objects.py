#!/usr/bin/env python3
"""The QML objects the window makes at start, for Settings, for a new message and for Settings ›
Booking (the method: qmlprofiler's "creating" events on a debug build). Runs the capture driver
crates/app/tests/capture/ObjectCount.qml on a private D-Bus and prints each phase's count:

    python3 tools/qml_objects.py
    python3 tools/qml_objects.py --by file [--phase start] [--top 40]    which QML files declare them
    python3 tools/qml_objects.py --by type                               what they are

`--by file` counts each object for the QML file that declares it: the parts inside one Icon count
for Icon.qml, once per Icon made. Each object costs memory for as long as it lives (itself, its
bindings, its context), so the files at the top of the start phase are where the memory at start
is. To see which parts of the window hold them, run the capture driver
crates/app/tests/capture/ItemTree.qml.
"""
import argparse
import collections
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))
import hb  # noqa: E402


PHASES = ["start", "settings", "compose", "booking"]


def count(trace):
    """The objects made before each phase marker (the driver's `mark`, in phase order): for each
    phase its name, the count so far and the (file, type) of each object made in it."""
    root = ET.parse(trace).getroot()
    creating, marks = {}, set()
    for event in root.iter("event"):
        if event.findtext("type") != "Creating":
            continue
        filename, details = event.findtext("filename") or "", event.findtext("details") or ""
        creating[event.get("index")] = (filename.rsplit("/", 1)[-1], details.rsplit("/", 1)[-1])
        if filename.endswith("ObjectCount.qml") and details.endswith("/QtObject"):
            marks.add(event.get("index"))
    ranges = sorted((int(r.get("startTime")), r.get("eventIndex")) for r in root.iter("range"))
    made, phases, objects = 0, [], []
    for _, index in ranges:
        if index in marks:
            phases.append((PHASES[len(phases)], made, objects))
            objects = []
        elif index in creating:
            made += 1
            objects.append(creating[index])
    return phases


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--by", choices=["file", "type"], help="the objects of one phase, by declaring file or by type")
    ap.add_argument("--phase", choices=PHASES, default="start")
    ap.add_argument("--top", type=int, default=40)
    args = ap.parse_args()
    meta = hb.metadata()
    capture = hb.binary("capture", meta)
    driver = ROOT / "crates/app/tests/capture/ObjectCount.qml"
    with tempfile.TemporaryDirectory(prefix="hyperbox-objects-") as tmp:
        trace = Path(tmp) / "trace.qtd"
        cmd = ["qmlprofiler", "--include", "creating,debugmessages", "-o", str(trace),
               str(capture), f"file://{driver}", str(Path(tmp) / "out.png"), "1440", "900", "dark"]
        code = hb.run_private(cmd, hb.qml_env(), stderr=subprocess.DEVNULL, timeout=120)
        if code is None or not trace.exists():
            sys.exit("qml_objects: no trace (the run did not finish)")
        phases = count(trace)
    if not phases:
        sys.exit("qml_objects: no phase lines in the trace")
    last = 0
    for name, made, objects in phases:
        print(f"{name:10} {made:7d}  (+{made - last})")
        last = made
        if args.by and name == args.phase:
            groups = collections.Counter(o[0 if args.by == "file" else 1] for o in objects)
            for key, n in groups.most_common(args.top):
                print(f"    {n:7d}  {100 * n / len(objects):5.1f}%  {key}")


if __name__ == "__main__":
    main()
