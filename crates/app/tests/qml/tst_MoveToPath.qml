import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Work has two folders "2026": "Clients › North › 2026" and
// "Invoices › 2026". A move by typed words goes to the right one, and the toast has its path. The
// folders used last are on top, for a thread, a selection, a search and a reader window; an Undo
// does not take them away. The second thread of Work is in both folders from the start:
// a folder with a part of the threads takes the rest.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell
    readonly property var pane: shell.listPane
    readonly property var view: shell.listPane.listView
    readonly property var actions: shell.readerActions
    readonly property var picker: actions.picker

    readonly property var stored: JSON.parse(boxes.json)
    readonly property var work: stored.accounts.find(a => a.name === "Work")
    readonly property real north: idOf("Label_11")
    readonly property real invoices: idOf("Label_12")
    readonly property real clients: idOf("Label_2")
    property var moved: []
    // In the subject of the first one.
    property string word: ""
    property real clicked: 0
    property var win: null

    function idOf(remoteId) { return work?.rows.find(r => r.remoteId === remoteId)?.id ?? -1 }
    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function same(got, wanted, what) { check(JSON.stringify(got) === JSON.stringify(wanted), `${what}: ${JSON.stringify(got)}, not ${JSON.stringify(wanted)}`) }
    function find(item, match) {
        if (!item || !item.visible) return null
        if (match(item)) return item
        for (const child of item.children) { const hit = find(child, match); if (hit) return hit }
        return null
    }
    function click(item) {
        check(item !== null, "a control to click")
        if (item) events.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
    }
    function key(k) { events.keyClick(k, Qt.NoModifier, -1) }
    function row(thread) { return find(view, c => c.model?.threadId === thread && c.subject !== undefined) }
    function current(thread) { return shell.currentThread === thread && shell.thread !== null && !picker.visible }
    function pick(name) { for (const c of name) events.keyClickChar(c, Qt.NoModifier, -1); key(Qt.Key_Return) }
    function recent(from) {
        const group = from.groups.find(g => g.title === "Recent")
        return group ? group.items.map(i => i.path.join("/")) : []
    }
    function said(text) { return !picker.visible && shell.toast.message === text }
    function holds(folder, threads) {
        return shell.folderId === folder && !shell.threads.folderLoading && shell.localRead
            && shell.threads.threadCount === threads.length && threads.every(t => shell.threads.rowOf(t) >= 0)
    }
    function open(folder) { const r = work.rows.find(r => r.id === folder); shell.go(work.id, r.key, r) }
    function inInbox(count) { return shell.mailbox === "inbox" && !shell.threads.searching && !shell.threads.folderLoading && shell.localRead && shell.threads.threadCount === count }

    TestEvent { id: events }
    Mailboxes { id: boxes }
    RailedShell { id: workspace; anchors.fill: parent }

    StepDriver {
        id: driver
        windows: shell.readerWindows
        timeout: 4000
        steps: [
            { what: "three accounts", until: () => shell.nav.accounts.length === 3 && shell.threads.threadCount === 16 && test.north >= 0,
              then: () => shell.go(test.work.id, "inbox") },
            { what: "the Inbox of Work", until: () => shell.scope === test.work.id && shell.mailbox === "inbox" && !shell.threads.folderLoading && shell.localRead && shell.threads.threadCount === 3, then: () => {
                test.moved = [0, 1, 2].map(i => shell.threads.threadId(i))
                test.word = shell.rowHeader(test.moved[0]).subject.split(" ")[0]
                test.click(test.row(test.moved[0]))
                test.clicked = Date.now()
            } },
            { what: "a thread is open", until: () => test.current(test.moved[0]), then: () => { view.forceActiveFocus(); test.key(Qt.Key_V) } },
            { what: "Move", until: () => picker.opened, then: () => {
                same(recent(picker), [], "nothing was used")
                pick("north 2026")
            } },
            { what: "the toast has the path", until: () => test.said("Moved to Clients › North › 2026"), then: () => test.open(test.north) },
            { what: "the thread is in the right folder", until: () => test.holds(test.north, [test.moved[0], test.moved[1]]), then: () => test.open(test.invoices) },
            { what: "the other folder did not get it", until: () => test.holds(test.invoices, [test.moved[1]]), then: () => shell.go(test.work.id, "inbox") },

            // A selection.
            { what: "the Inbox again", until: () => test.inInbox(2), then: () => {
                for (const t of [test.moved[1], test.moved[2]]) shell.threads.toggleChecked(shell.threads.rowOf(t))
            } },
            { what: "two threads", until: () => shell.actionBar.opened && shell.threads.checkedCount === 2,
              then: () => test.click(test.find(shell.actionBar.contentItem, c => c.clicked !== undefined && c.icon?.name === "move")) },
            { what: "Move for two", until: () => picker.opened && picker.bulk, then: () => {
                same(recent(picker), ["Clients/North/2026"], "the folder used last")
                pick("inv 2026")
            } },
            { what: "two threads moved", until: () => test.said("Moved 2 threads to Invoices › 2026"), then: () => test.open(test.invoices) },
            { what: "both are in Invoices", until: () => test.holds(test.invoices, [test.moved[1], test.moved[2]]),
              then: () => { shell.go(test.work.id, "inbox"); pane.search.text = test.word } },

            // From a search.
            // The same thread clicked again at once is a double click.
            { what: "a search", until: () => Date.now() - test.clicked > Application.styleHints.mouseDoubleClickInterval && shell.threads.searching && !shell.threads.folderLoading && test.row(test.moved[0]) !== null, then: () => test.click(test.row(test.moved[0])) },
            { what: "a thread of the search", until: () => test.current(test.moved[0]), then: () => { view.forceActiveFocus(); test.key(Qt.Key_V) } },
            { what: "Move in a search", until: () => picker.opened, then: () => {
                same(recent(picker), ["Invoices/2026"], "the present folder is not in Recent")
                pick("clients")
            } },
            { what: "it moved to Clients", until: () => test.said("Moved to Clients"), then: () => {
                check(shell.toast.action === "Undo", "a toast with Undo")
                shell.toast.actionClicked()
            } },
            { what: "Clients opens", until: () => test.shell.threads.searching, then: () => { pane.search.text = ""; test.open(test.clients) } },
            { what: "Undo took it out of Clients", until: () => test.holds(test.clients, []), then: () => shell.go(test.work.id, "inbox") },

            // A reader window has the same list.
            { what: "the Inbox", until: () => test.inInbox(0), then: () => {
                shell.openThreadWindow(test.moved[0])
            } },
            { what: "a reader window", until: () => {
                test.win = shell.readerWindows[0] ?? null
                return !!test.win?.pane?.thread && test.win.actions.current !== null && test.win.active
            }, then: () => test.key(Qt.Key_V) },
            { what: "its Move", until: () => test.win.actions.picker.opened, then: () => {
                same(recent(test.win.actions.picker), ["Clients", "Invoices/2026"], "Undo keeps the folders used last")
                pick("clients")
            } },
            { what: "the window's thread moved", until: () => test.said("Moved to Clients"), then: () => {
                if (test.win) test.win.close()
                test.open(test.clients)
            } },
            { what: "it is in Clients", until: () => test.holds(test.clients, [test.moved[0]]), then: () => {
                shell.toast.dismiss()
            } }
        ]
    }
}
