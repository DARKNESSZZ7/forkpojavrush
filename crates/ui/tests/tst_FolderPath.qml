import QtQuick
import Hyperbox.Ui
import "support"

// Run by crates/app/tests/qml.rs. The path of a folder: quiet parents, the middle goes first when
// it is too wide, a marked part goes last, and a name is never markup.
Item {
    id: test
    width: 900
    height: 400
    readonly property bool busy: driver.busy

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function labels(item, out = []) {
        for (const c of item.children) {
            if (!c.visible) continue
            // Each slice of a part has a label with the whole name.
            if (c.objectName === "folderPathPart") { out.push(labels(c, [])[0]); continue }
            if (c.elide !== undefined && c.text !== undefined) out.push(c)
            else labels(c, out)
        }
        return out
    }
    function find(item, name, out = []) {
        for (const c of item.children) {
            if (c.visible && c.objectName === name) out.push(c)
            find(c, name, out)
        }
        return out
    }
    function shown(path) { return labels(path).map(l => l.text).join(" ") }
    function rightEnd(path) {
        const all = find(path, "folderPathPart"), end = all[all.length - 1]
        return end.mapToItem(path, end.width, 0).x
    }

    Column {
        FolderPath { id: path; parts: ["Clients", "Acme", "Projects", "2026"] }
        FolderPath { id: marked; parts: ["Clients", "Acme", "Projects", "2026"]; marks: [[], [[0, 4]], [], [[0, 2], [3, 4]]] }
        FolderPath { id: two; parts: ["A long name of a parent", "A long name of a folder"] }
        FolderPath { id: one; parts: ["Invoices of the last ten years"] }
        FolderPath { id: hostile; parts: ["<b>bold</b>", "a/b & 100% %1", "  ", "line\nbreak"] }
        FolderPath { id: arabic; parts: ["العملاء", "فواتير"]; marks: [[], [[0, 2]]] }
        FolderPath { id: none }
    }

    StepDriver {
        id: driver
        steps: [
            { what: "the paths show", until: () => path.width > 100, then: () => {
                test.check(test.shown(path) === "Clients › Acme › Projects › 2026", "the whole path shows: " + test.shown(path))
                const all = test.labels(path)
                test.check(all.slice(0, -1).every(l => Qt.colorEqual(l.color, Theme.fgSubtle)), "the parents are quiet")
                test.check(Qt.colorEqual(all[all.length - 1].color, Theme.fg), "the folder itself has the text color")
                test.check(all.every(l => !l.truncated), "nothing is cut")
                test.check(!path.cut, "a path that fits is not cut")
                test.check(path.text === "Clients › Acme › Projects › 2026", "its text has all of it")

                test.check(test.shown(hostile) === "<b>bold</b> › a/b & 100% %1 ›    › line break", "names are plain: " + test.shown(hostile))
                test.check(test.labels(hostile).every(l => l.textFormat === Text.PlainText && l.lineCount === 1), "and one line of plain text")
                test.check(none.implicitWidth === 0, "no parts take no room")

                const marks = test.find(marked, "folderPathMark")
                test.check(marks.length === 3, "three marks: " + marks.length)
                const parent = test.labels(test.find(marked, "folderPathPart")[1])[0]
                test.check(Qt.colorEqual(parent.color, Theme.fg), "the marked letters of a parent have the text color")
                const own = test.find(marked, "folderPathPart")[3]
                test.check(test.labels(own).length === 3, "a slice for each change of mark")
                const word = test.find(arabic, "folderPathMark")[0]
                test.check(word.mapToItem(arabic, word.width / 2, 0).x > (arabic.width + test.find(arabic, "folderPathPart")[0].width) / 2, "the start of an Arabic name is at its right")

                path.width = path.implicitWidth - 1
                marked.width = marked.implicitWidth - 1
            }},
            { what: "the middle goes", until: () => test.shown(path).includes("…"), then: () => {
                test.check(test.shown(path) === "Clients › … › Projects › 2026", "one middle part goes first: " + test.shown(path))
                test.check(test.shown(marked) === "Clients › Acme › … › 2026", "a marked part stays longer: " + test.shown(marked))
                test.check(path.cut, "the path says that it is cut")
                for (let width = Math.floor(path.implicitWidth); width > 90; width--) {
                    path.width = marked.width = width
                    test.check(test.shown(path).startsWith("Cl") && test.shown(path).endsWith("2026"), "the ends stay at " + width + ": " + test.shown(path))
                    test.check(test.rightEnd(path) <= width + 1, "the path is inside at " + width)
                    test.check(test.shown(marked).startsWith("Cl") && test.rightEnd(marked) <= width + 1, "the marked one too at " + width)
                }
                test.check(test.shown(path) === "Clients › … › 2026", "one ellipsis for the whole middle: " + test.shown(path))

                two.width = two.implicitWidth - 40
                test.check(test.labels(two)[0].truncated && !test.labels(two)[2].truncated, "the first part is cut before the last")
                two.width = 110
                test.check(test.labels(two)[0].width >= 2 * Theme.text.control.font.pixelSize && test.labels(two)[2].truncated, "then the last, and the first keeps two letters")
                one.width = 60
                test.check(test.labels(one)[0].truncated && test.labels(one)[0].width === 60, "a folder at the top is cut at its end")
            }},
        ]
    }
}
