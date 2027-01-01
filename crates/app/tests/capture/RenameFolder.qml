import QtCore
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// A folder whose name is open for a change, over the demo: each state of the field in its row and the
// toast after a press in another place. The out file names the theme and the size:
//   hb capture crates/app/tests/capture/RenameFolder.qml dark-1440x900.png 1440 900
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
    readonly property var renaming: shell?.folderRenaming ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    function folder(name) { return work.rows.find(r => r.label === name) }
    property int asked: -1

    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) { const hit = find(child, match); if (hit) return hit }
        return null
    }
    function key(code) { events.keyClick(code, Qt.NoModifier, -1) }
    function open(name) { renaming.start(work.id, folder(name)) }
    function type(text) { events.keyClick(Qt.Key_A, Qt.ControlModifier, -1); for (const letter of text) events.keyClickChar(letter, Qt.NoModifier, -1) }
    function save() { key(Qt.Key_Return) }

    // [name, what makes it, what must be true]
    readonly property var states: [
        ["rename", () => open("Invoices"), () => true],
        ["rename-exists", () => type("Travel"), () => renaming.field.bad],
        ["rename-wait", () => { renaming.send = ask => asked = ask; type("Bookings"); save() }, () => renaming.field.spins],
        ["rename-slow", () => {}, () => renaming.field.note !== ""],
        ["rename-refuse", () => renaming.answer(asked, -1, "refused", "Too many changes."), () => renaming.field.bad],
        ["rename-left", () => { save(); key(Qt.Key_Escape) }, () => renaming.field === null],
        ["rename-toast", () => { renaming.answer(asked, -1, "later", ""); open("Invoices"); type("Travel"); renaming.save(true) }, () => shell.toast.visible],
        ["rename-offline", () => { shell.toast.dismiss(); open("Invoices"); type("Bills"); renaming.sidebarState.offlineAccounts = [work.id]; save() }, () => renaming.field.note !== ""],
        ["rename-done", () => { renaming.sidebarState.offlineAccounts = []; renaming.send = real; type("Bills"); save() }, () => renaming.field === null],
        ["rename-gone", () => {
            open("Clients")
            type("Customers")
            shell.nav = Object.assign({}, shell.nav, { accounts: shell.nav.accounts.map(a => a.id === work.id ? Object.assign({}, a, { rows: a.rows.filter(r => r.label !== "Clients") }) : a) })
        }, () => renaming.field.bad]
    ]
    property var real: null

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
                test.real = test.renaming.send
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
                // The fade of the note.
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
