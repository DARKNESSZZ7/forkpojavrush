import QtCore
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Folders that are deleted, over the demo: the menu, the folder in Trash, two of them, the open one,
// a label, the question of a server without folders in Trash, and the toast of a refusal. The demo has only labels, so the answers about Trash are made
// here. The out file names the theme and the size:
//   hb capture crates/app/tests/capture/DeleteFolder.qml dark-1440x900.png 1440 900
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
    readonly property var deleting: shell?.folderDeleting ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    function folder(name) { return work.rows.find(r => r.label === name) }
    // The folders go to Trash, in a copy of the folder list.
    property var stored: null
    property var inTrash: []
    function throwAway(...names) {
        const ids = names.map(name => folder(name).id)
        deleting.send = (ask, account, id) => Qt.callLater(() => {
            const row = folder(rowName(id))
            inTrash = inTrash.concat(id)
            deleting.answer(ask, { folder: id, name: row.label, parent: null, labels: null }, "")
            show()
        })
        for (const id of ids) deleting.start(work.id, id)
    }
    function rowName(id) { return work.rows.find(r => r.id === id).label }
    function show() {
        shell.nav = Object.assign({}, stored, { accounts: stored.accounts.map(a => {
            if (a.name !== "Work") return a
            const rows = a.rows.slice()
            for (const id of inTrash) {
                const from = rows.findIndex(r => r.id === id), root = rows[from]
                let to = from + 1
                while (rows[to]?.depth > root.depth) ++to
                const branch = rows.splice(from, to - from).map(r => Object.assign({}, r, { depth: r.depth - root.depth + 1, parent: r === root ? "trash" : r.parent }))
                rows.splice(rows.findIndex(r => r.key === "trash") + 1, 0, ...branch)
            }
            return Object.assign({}, a, { labels: false, rows })
        }) })
    }
    function reset() {
        shell.toast.dismiss()
        // The next delete has a toast of its own.
        deleting.group = null
        inTrash = []
        show()
        shell.go(work.id, "inbox")
    }

    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) { const hit = find(child, match); if (hit) return hit }
        return null
    }
    function row(name) { return find(shell.folderPanel ?? main.contentItem, i => i.line !== undefined && i.turn !== undefined && i.text === name && i.visible) }

    // [name, what makes it, what must be true]
    readonly property var states: [
        ["delete-menu", () => events.mouseClick(row("Invoices"), 60, 15, Qt.RightButton, Qt.NoModifier, -1), () => true],
        ["delete-gmail", () => { events.keyClick(Qt.Key_Escape, Qt.NoModifier, -1); deleting.start(work.id, folder("Invoices").id) }, () => shell.toast.visible],
        ["delete-gmail-two", () => deleting.start(work.id, folder("Projects").id), () => shell.toast.visible],
        ["delete", () => {
            shell.toast.dismiss()
            stored = shell.nav
            reset()
            throwAway("Clients")
        }, () => shell.toast.visible],
        ["delete-two", () => { reset(); throwAway("Clients", "Travel") }, () => shell.toast.visible && inTrash.length === 2],
        ["delete-open", () => {
            reset()
            shell.go(work.id, "", folder("North"))
            throwAway("Clients")
        }, () => shell.toast.visible && shell.mailbox === "inbox"],
        ["delete-ask", () => {
            reset()
            shell.nav = Object.assign({}, shell.nav, { accounts: shell.nav.accounts.map(a => a.name !== "Work" ? a
                : Object.assign({}, a, { rows: a.rows.map(r => r.label === "Clients" ? Object.assign({}, r, { deleteWay: "groups" }) : r) })) })
            deleting.start(work.id, folder("Clients").id)
        }, () => deleting.dialog.opened],
        ["delete-refuse", () => {
            deleting.dialog.close()
            reset()
            MailService.folderDeleteRefused(JSON.stringify({ account: work.id, folder: folder("Travel").id, name: "Travel", provider: "Outlook" }))
        }, () => shell.toast.visible],
        ["delete-stays", () => {
            reset()
            MailService.folderStaysInTrash(JSON.stringify({ account: work.id, folder: 1, name: "Invoices and receipts of all the suppliers in the north", parent: null, taken: true, provider: "Outlook" }))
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
