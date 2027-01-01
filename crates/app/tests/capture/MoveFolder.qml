import QtCore
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// A folder that gets another place, over the demo: the picker of "Move folder", the folder in its new
// place, and the toast of a refusal. The out file names the theme and the size:
//   hb capture crates/app/tests/capture/MoveFolder.qml dark-1440x900.png 1440 900
// Each state is a picture beside it, <theme>-<size>-<state>.png: the app has a window of its own.
Item {
    id: test
    // It ends by itself.
    readonly property bool busy: true
    readonly property int timeout: 90000
    readonly property string out: Qt.application.arguments.filter(a => !a.startsWith("-qmljsdebugger="))[2].replace(/\.png$/, "")
    readonly property var parts: out.split("/").pop().split("-")
    readonly property var size: parts[1].split("x").map(Number)

    Settings { id: look; location: AppInfo.settingsFile; category: "appearance" }
    Component.onCompleted: {
        look.setValue("mode", parts[0])
        look.setValue("theme", "hyperbox")
        look.setValue("motion", "full")
        look.sync()
        mainLoader.active = true
    }
    Loader {
        id: mainLoader
        active: false
        sourceComponent: Main { width: test.size[0]; height: test.size[1] }
    }
    TestEvent { id: events }

    readonly property var main: mainLoader.item
    readonly property var shell: main ? find(main.contentItem, i => i.compose !== undefined && i.readingVisible !== undefined) : null
    readonly property var moving: shell?.folderMoving ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    function folder(name) { return work.rows.find(r => r.label === name) }
    function inside(name, parent) { return folder(name).parent === String(folder(parent).id) || folder(name).parent === folder(parent).id }

    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) { const hit = find(child, match); if (hit) return hit }
        return null
    }
    function key(code) { events.keyClick(code, Qt.NoModifier, -1) }
    function choose(name) { moving.choose(work.id, folder(name)) }
    function type(text) { events.keyClick(Qt.Key_A, Qt.ControlModifier, -1); for (const letter of text) events.keyClickChar(letter, Qt.NoModifier, -1) }

    // [name, what makes it, what must be true]
    readonly property var states: [
        ["move-folder", () => choose("Invoices"), () => moving.picker.opened],
        ["move-folder-find", () => type("no"), () => true],
        ["move-folder-done", () => { type("north"); key(Qt.Key_Return) }, () => shell.toast.visible && inside("Invoices", "North")],
        ["move-folder-inside", () => { shell.toast.dismiss(); choose("2026") }, () => moving.picker.opened],
        ["move-folder-long", () => { key(Qt.Key_Escape); moving.picker.show(work, Object.assign({}, folder("Invoices"), { label: "Invoices and receipts of all the suppliers in the north and in the south" })) }, () => moving.picker.opened],
        ["move-folder-refuse", () => {
            key(Qt.Key_Escape)
            MailService.folderMoveRefused(JSON.stringify({ account: work.id, folder: folder("Invoices").id, name: "Invoices", parent: folder("Projects").id, provider: "Outlook" }))
        }, () => shell.toast.visible]
    ]

    property int at: 0
    property real since: 0
    property bool made: false
    property bool settled: false
    Timer {
        interval: 50; repeat: true
        running: test.work !== null && test.shell.threads.threadCount > 0
        property bool started: false
        onTriggered: {
            if (!started) {
                started = true
                test.main.width = test.size[0]
                test.main.height = test.size[1]
                test.shell.goAccount(test.shell.nav.accounts.indexOf(test.work))
                test.shell.go(test.work.id, "inbox")
                test.since = Date.now()
                return
            }
            if (Date.now() - test.since < 900) return
            const [name, make, ready] = test.states[test.at]
            if (!test.made) {
                make()
                test.made = true
                test.since = Date.now()
            } else if (ready() && !test.settled) {
                // The row goes to its place.
                test.settled = true
                test.since = Date.now() - 500
            } else if (test.settled) {
                test.settled = false
                test.since = Date.now() + 1e6
                test.main.contentItem.grabToImage(r => {
                    r.saveToFile(test.out + "-" + name + ".png")
                    test.made = false
                    test.since = 0
                    if (++test.at === test.states.length) Qt.exit(0)
                })
            } else if (Date.now() - test.since > 9000) {
                console.error(name + " did not come")
                Qt.exit(1)
            }
        }
    }
}
