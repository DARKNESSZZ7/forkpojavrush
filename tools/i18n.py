#!/usr/bin/env python3
"""Translations: one Qt `.ts` file for each language in crates/app/i18n (crates/app/src/i18n.rs).

    i18n.py update [name ...]   bring each file (or those named) up to date with the texts in the
                                QML; a name with no file yet starts one: fr, pt_BR, zh_Hant
    i18n.py stats               how much of each language is done
    i18n.py check               each translation keeps the placeholders (%1) and tags of its text

A text with no translation, or one still marked unfinished, shows in English. The files keep no
line numbers, so a change elsewhere in the QML does not change them.
"""

import os
import re
import shutil
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FOLDER = ROOT / "crates/app/i18n"
QML = [ROOT / "crates/app/qml", ROOT / "crates/ui/qml"]
# A language, its script when it has more than one (Chinese), its region when it matters.
NAME = re.compile(r"[a-z]{2,3}(_[A-Z][a-z]{3})?(_[A-Z]{2}|_[0-9]{3})?")
MARKS = re.compile(r"%(?:L?\d+|n)|</?[a-z][^>]*>")


def lupdate():
    """Qt 6's lupdate: Qt 5's marks texts as gone that are still in the QML."""
    qmake = os.environ.get("QMAKE") or shutil.which("qmake6") or "qmake"
    try:
        query = subprocess.run([qmake, "-query", "QT_HOST_BINS"], capture_output=True, text=True, check=True)
        beside = Path(query.stdout.strip()) / "lupdate"
    except (OSError, subprocess.CalledProcessError):
        beside = Path("lupdate")
    return shutil.which(beside) or shutil.which("lupdate6") or sys.exit(
        "lupdate not found: install Qt's Linguist tools (qt6-tools on Arch Linux)")


def files():
    return sorted(FOLDER.glob("*.ts"))


def language(file):
    return file.stem.removeprefix("hyperbox_")


def update(names):
    for name in names:
        if not NAME.fullmatch(name):
            sys.exit(f"{name}: name a language as fr, pt_BR or zh_Hant")
    tool = lupdate()
    for file in [FOLDER / f"hyperbox_{name}.ts" for name in names] or files():
        subprocess.run(
            [tool, "-silent", "-locations", "none", "-no-obsolete", "-extensions", "qml,js",
             "-source-language", "en", "-target-language", language(file), *map(str, QML), "-ts", str(file)],
            check=True,
        )
        print(f"{language(file)}: {summary(file)}")


def translations(file):
    """Each finished translation of a file: its text in English and its forms (one, or one for
    each plural)."""
    for message in ET.parse(file).getroot().iter("message"):
        translation = message.find("translation")
        if translation.get("type") is None:
            forms = [form.text or "" for form in translation.iter("numerusform")]
            yield message.findtext("source"), forms or [translation.text or ""]


def summary(file):
    total = sum(1 for _ in ET.parse(file).getroot().iter("message"))
    done = sum(1 for _ in translations(file))
    return f"{done} of {total} texts done ({100 * done // max(total, 1)}%)"


def stats():
    for file in files():
        print(f"{language(file)}: {summary(file)}")


def marks(text):
    # A plural form can leave the number out ("one message").
    return sorted(mark for mark in MARKS.findall(text) if mark != "%n")


def check():
    wrong = [f"{file.name}: not hyperbox_<language>.ts" for file in files()
             if not NAME.fullmatch(language(file)) or not file.stem.startswith("hyperbox_")]
    for file in files():
        for source, forms in translations(file):
            wrong += [f"{file.name}: {source!r} is {form!r}" for form in forms
                      if not form.strip() or marks(form) != marks(source)]
    if wrong:
        sys.exit("\n".join(["A translation is empty, or loses a placeholder or a tag:", *wrong]))


def main():
    match sys.argv[1:]:
        case ["update", *names]:
            update(names)
        case ["stats"]:
            stats()
        case ["check"]:
            check()
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main()
