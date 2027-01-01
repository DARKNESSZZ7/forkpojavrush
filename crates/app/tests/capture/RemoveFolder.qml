import QtCore
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// A folder in Trash that is deleted for good, over the demo: the menu, the question while it waits,
// with the numbers, offline, refused and gone, then the toasts. The demo has no folder in Trash, so
// the list and the answers are made here. The out file names the theme and the size:
//   hb capture crates/app/tests/capture/RemoveFolder.qml dark-1440x900.png 1440 900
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
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    function folder(name) { return work.rows.find(r => r.label === name) }
    // The folders go to Trash, in a copy of the folder list.
    property var stored: null
    property var inTrash: []
    function show() {
        shell.nav = Object.assign({}, stored, { accounts: stored.accounts.map(a => {
            if (a.name !== "Work") return a
            const rows = a.rows.slice()
            for (const id of inTrash) {
                const from = rows.findIndex(r => r.id === id), root = rows[from]
                let to = from + 1
                while (rows[to]?.depth > root.depth) ++to
                const branch = rows.splice(from, to - from).map(r => Object.assign({}, r, { depth: r.depth - root.depth + 1, parent: r === root ? "trash" : r.parent,
                    inTrash: true, menu: [{ id: "deleteForever", folders: [r.id] }] }))
                rows.splice(rows.findIndex(r => r.key === "trash") + 1, 0, ...branch)
            }
            return Object.assign({}, a, { rows })
        }) })
    }
    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) { const hit = find(child, match); if (hit) return hit }
        return null
    }
    function row(name) { return find(shell.folderPanel ?? main.contentItem, i => i.line !== undefined && i.turn !== undefined && i.text === name && i.visible) }

    readonly property var removing: shell?.folderRemoving ?? null
    function open(name) { removing.open(work.id, folder(name), "button") }
    function answer(folders, emails, kind = "", reason = "") { MailService.folderContents(removing.ask, folders, emails, kind, reason) }
    function offline(on) { removing.sidebarState.offlineAccounts = on ? [work.id] : [] }

    // [name, what makes it, what must be true]
    readonly property var states: [
        ["menu", () => {
            removing.count = () => {}
            removing.send = () => {}
            stored = shell.nav
            inTrash = ["Invoices", "Clients"].map(name => folder(name).id)
            show()
            shell.setBranches(work.id, ["trash"], true)
            Qt.callLater(() => events.mouseClick(row("Clients"), 60, 15, Qt.RightButton, Qt.NoModifier, -1))
        }, () => true],
        ["wait", () => {
            // A press outside the menu closes it.
            events.mouseClick(main.contentItem, main.width * 0.6, main.height * 0.75, Qt.LeftButton, Qt.NoModifier, -1)
            Qt.callLater(() => open("Clients"))
        }, () => removing.dialog?.opened ?? false],
        ["ask", () => answer(3, 1204), () => true],
        ["offline", () => offline(true), () => true],
        ["refused", () => { offline(false); answer(-1, -1, "refused", "A folder inside it cannot be deleted.") }, () => true],
        ["gone", () => answer(-1, -1, "gone"), () => true],
        ["run", () => { removing.request(); answer(3, 1204); removing.dialog.confirm() }, () => shell.toast.visible],
        ["stays", () => {
            MailService.folderStays(JSON.stringify({ account: work.id, folder: folder("Clients").id, name: "Clients", provider: "Outlook", refused: true }))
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
            // A window with no place for the folders has them in a panel over the list.
            if (!test.at && !test.made && !test.shell.panelShown) {
                test.shell.focusFolders()
                test.since = Date.now()
                return
            }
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
