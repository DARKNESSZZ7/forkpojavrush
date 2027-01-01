// env: QSG_USE_SIMPLE_ANIMATION_DRIVER=1
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Undo of a move, with Z and with the toast's button: all threads
// of the action are in their old folder again, and the first one opens where the list still shows
// the place that it left. A thread that did not move stays where it is.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell
    readonly property var pane: shell.listPane
    readonly property var view: shell.listPane.listView
    readonly property var actions: shell.readerActions
    readonly property var window: shell.readerWindows[0] ?? null

    readonly property var gmail: JSON.parse(boxes.json).accounts.find(a => a.name === "Gmail")
    readonly property real travel: idOf("Label_1")
    readonly property real legal: idOf("Label_2")
    // The Inbox at the start, and its first three threads.
    property var all: []
    readonly property var three: all.slice(0, 3)
    // Travel at the start.
    property var trips: []
    // The trip that is in Legal before the others move. It is not in the Inbox, which it would leave.
    readonly property real stray: trips.find(t => !all.includes(t)) ?? -1
    readonly property var others: trips.filter(t => t !== stray)
    property real spam: -1
    // Undo comes in the same turn as the toast.
    property bool atOnce: false
    Connections {
        target: test.shell.threads
        function onThreadsMoved() {
            if (!test.atOnce) return
            test.atOnce = false
            Qt.callLater(() => test.undo())
        }
    }

    function idOf(remoteId) { return gmail?.rows.find(r => r.remoteId === remoteId)?.id ?? -1 }
    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function find(item, match) {
        if (!item || !item.visible) return null
        if (match(item)) return item
        for (const child of item.children) {
            const found = find(child, match)
            if (found) return found
        }
        return null
    }
    function click(item, button = Qt.LeftButton) {
        check(item !== null, "a control to click")
        if (item) events.mouseClick(item, item.width / 2, item.height / 2, button, Qt.NoModifier, -1)
    }
    function key(k) {
        view.forceActiveFocus()
        events.keyClick(k, Qt.NoModifier, -1)
    }
    function row(thread) { return find(view, c => c.model?.threadId === thread && c.subject !== undefined) }
    function item(id) {
        if (!actions.menu.visible) return null
        for (let i = 0; i < actions.menu.count; i++)
            if (actions.menu.itemAt(i).entry?.id === id) return actions.menu.itemAt(i)
        return null
    }
    function openFolder(id) {
        const row = gmail.rows.find(r => r.id === id)
        shell.go(gmail.id, row.key, row)
    }
    function listed() { return Array.from({ length: shell.threads.threadCount }, (_, i) => shell.threads.threadId(i)) }
    function only(threads) { return shell.threads.threadCount === threads.length && threads.every(t => shell.threads.rowOf(t) >= 0) }
    function settled(id) { return shell.folderId === id && !shell.threads.folderLoading && shell.localRead }
    function inbox() { return shell.mailbox === "inbox" && shell.folder === "" && !shell.threads.searching && shell.localRead }
    function current(thread) { return shell.currentThread === thread && shell.thread !== null }
    function choose(threads) { for (const t of threads) shell.threads.toggleChecked(shell.threads.rowOf(t)) }
    function choosing(n) { return shell.actionBar.opened && shell.threads.checkedCount === n }
    function barButton(icon) { return find(shell.actionBar.contentItem, c => c.clicked !== undefined && c.icon?.name === icon) }
    function picking() { return actions.picker.visible && actions.picker.items.length > 0 }
    function pick(name) {
        for (const c of name) events.keyClickChar(c, Qt.NoModifier, -1)
        events.keyClick(Qt.Key_Return, Qt.NoModifier, -1)
    }
    function said(text) { return !actions.picker.visible && !actions.menu.visible && shell.toast.visible && shell.toast.message === text }
    function undo() {
        check(shell.toast.action === "Undo", "the toast offers Undo: " + shell.toast.message)
        shell.toast.actionClicked()
    }
    function pressZ() {
        check(shell.toast.action === "Undo" && shell.toast.kbd !== "", "the toast offers Undo with its key: " + shell.toast.message)
        key(Qt.Key_Z)
    }

    TestEvent { id: events }
    Mailboxes { id: boxes }
    QtObject { id: fakeWindow; signal closing(var event); function close() {} }
    RailedShell {
        id: workspace
        anchors.fill: parent
        Component.onCompleted: {
            shell.sidebarExpanded = true
            shell.openAccounts = {}
            shell.compose.window = fakeWindow
        }
    }

    StepDriver {
        id: driver
        timeout: 4000
        steps: [
            { what: "the Unified Inbox with three accounts", until: () => shell.nav.accounts.length === 3 && shell.threads.threadCount === 16,
              then: () => shell.go(test.gmail.id, "inbox") },
            { what: "Gmail's Inbox", until: () => shell.scope === test.gmail.id && test.inbox() && shell.threads.threadCount >= 4 && shell.threads.threadCount < 16, then: () => {
                test.all = test.listed()
                test.choose(test.three)
            } },

            // A selection, with Z.
            { what: "three threads of the Inbox", until: () => test.choosing(3), then: () => test.click(test.barButton("move")) },
            { what: "Move for them", until: () => test.picking() && actions.picker.bulk, then: () => test.pick("legal") },
            { what: "they moved", until: () => test.said("Moved 3 threads to Legal") && test.only(test.all.slice(3)), then: () => test.pressZ() },
            { what: "Z brings all three back and opens the first", until: () => test.only(test.all) && test.current(test.three[0]), then: () => {
                key(Qt.Key_Z)
                test.openFolder(test.legal)
            } },
            { what: "Legal is empty again", until: () => test.settled(test.legal) && test.only([]), then: () => shell.go(gmail.id, "inbox") },

            // The toast's button, from the reader, in the same turn as the toast.
            { what: "the Inbox again", until: () => test.inbox() && test.only(test.all), then: () => test.click(test.row(test.three[1])) },
            { what: "a thread is open", until: () => test.current(test.three[1]), then: () => test.key(Qt.Key_V) },
            { what: "Move from the reader", until: () => test.picking(), then: () => {
                test.atOnce = true
                test.pick("legal")
            } },
            { what: "Undo at once brings it back and opens it", until: () => !test.atOnce && test.only(test.all) && test.current(test.three[1]),
              then: () => test.click(test.row(test.three[0]), Qt.RightButton) },

            // The menu of a row, and Undo from another folder: the view stays there.
            { what: "the menu of a thread", until: () => test.item("move") !== null, then: () => test.click(test.item("move")) },
            { what: "Move from the menu", until: () => test.picking(), then: () => test.pick("legal") },
            { what: "the thread moved", until: () => test.said("Moved to Legal") && test.only(test.all.slice(1)), then: () => test.openFolder(test.legal) },
            { what: "it is in Legal", until: () => test.settled(test.legal) && test.only([test.three[0]]), then: () => test.undo() },
            { what: "it leaves Legal, which stays open", until: () => test.only([]), then: () => {
                check(shell.unarchived === -1, "nothing waits to open")
                shell.go(gmail.id, "inbox")
            } },
            { what: "it is in the Inbox", until: () => test.inbox() && test.only(test.all), then: () => pane.search.text = "in:travel" },

            // A selection of which one thread is in the folder already.
            { what: "Travel by a search", until: () => shell.threads.searching && !shell.threads.folderLoading && shell.threads.threadCount === 3, then: () => {
                test.trips = test.listed()
                pane.search.text = ""
                test.openFolder(test.travel)
            } },
            { what: "Travel", until: () => test.settled(test.travel) && test.only(test.trips), then: () => test.click(test.row(test.stray), Qt.RightButton) },
            { what: "the menu in Travel", until: () => test.item("move") !== null, then: () => test.click(test.item("move")) },
            { what: "Move from Travel", until: () => test.picking(), then: () => test.pick("legal") },
            { what: "one trip is in Legal", until: () => test.said("Moved to Legal") && test.only(test.others), then: () => {
                shell.toast.dismiss()
                const moves = test.trips.map(id => ({ id, to: test.legal, from: test.travel, leaves: true }))
                shell.threads.moveThreads(JSON.stringify(moves), "Legal")
            } },
            { what: "two of three moved", until: () => test.said("Moved 2 threads to Legal") && test.only([]), then: () => test.pressZ() },
            { what: "Undo brings back the two", until: () => test.only(test.others) && test.current(test.others[0]), then: () => test.openFolder(test.legal) },
            { what: "the third one stays in Legal", until: () => test.settled(test.legal) && test.only([test.stray]), then: () => {
                shell.toast.dismiss()
                shell.threads.moveThreads(JSON.stringify([{ id: test.stray, to: test.legal, from: -1, leaves: false }]), "Legal")
            } },
            { what: "a move that changes nothing has no Undo", until: () => test.said("Already in Legal"), then: () => {
                check(shell.toast.action === "" && shell.toast.kbd === "", "no Undo")
                test.click(test.row(test.stray), Qt.RightButton)
            } },

            // Move to Inbox.
            { what: "the menu in Legal", until: () => test.item("inbox") !== null, then: () => test.click(test.item("inbox")) },
            { what: "Move to Inbox", until: () => test.said("Moved to Inbox") && test.only([]), then: () => test.pressZ() },
            { what: "it is in Legal again", until: () => test.only([test.stray]) && test.current(test.stray), then: () => shell.go(gmail.id, "inbox") },

            // Mark as spam, and Not spam.
            { what: "the Inbox for spam", until: () => test.inbox() && test.only(test.all), then: () => test.click(test.row(test.three[2]), Qt.RightButton) },
            { what: "its menu", until: () => test.item("spam") !== null, then: () => test.click(test.item("spam")) },
            { what: "Mark as spam", until: () => test.said("Moved to Spam") && shell.threads.rowOf(test.three[2]) < 0, then: () => test.pressZ() },
            { what: "it is no spam", until: () => test.only(test.all) && test.current(test.three[2]), then: () => test.click(test.row(test.three[2]), Qt.RightButton) },
            { what: "its menu again", until: () => test.item("spam") !== null, then: () => test.click(test.item("spam")) },
            { what: "Mark as spam again", until: () => test.said("Moved to Spam") && shell.threads.rowOf(test.three[2]) < 0, then: () => shell.go(gmail.id, "spam") },
            { what: "Spam has it", until: () => shell.mailbox === "spam" && shell.localRead && test.row(test.three[2]) !== null, then: () => {
                shell.toast.dismiss()
                test.click(test.row(test.three[2]), Qt.RightButton)
            } },
            { what: "the menu in Spam", until: () => test.item("notSpam") !== null, then: () => test.click(test.item("notSpam")) },
            { what: "Not spam", until: () => test.said("Moved to Inbox") && shell.threads.rowOf(test.three[2]) < 0, then: () => test.pressZ() },
            { what: "it is in Spam again", until: () => test.current(test.three[2]) && shell.threads.rowOf(test.three[2]) >= 0, then: () => shell.go(gmail.id, "inbox") },

            // From a window of its own: the toast is in the main window.
            { what: "the Inbox without it", until: () => test.inbox() && shell.threads.threadCount === test.all.length - 1, then: () => shell.openThreadWindow(test.three[0]) },
            { what: "a window for the thread", until: () => test.window !== null && test.window.shell !== undefined && shell.readerWindows.length === 1, then: () => {
                shell.threads.moveThreads(JSON.stringify([{ id: test.three[0], to: test.legal, from: -1, leaves: false }]), "Legal")
            } },
            { what: "the thread leaves the list", until: () => test.said("Moved to Legal") && shell.threads.rowOf(test.three[0]) < 0, then: () => test.undo() },
            { what: "it is back and opens", until: () => shell.threads.rowOf(test.three[0]) >= 0 && test.current(test.three[0]), then: () => {
                test.window.close()
                shell.toast.dismiss()
            } },
            { what: "the end", until: () => shell.readerWindows.length === 0 && !shell.toast.visible },
        ]
    }
}
