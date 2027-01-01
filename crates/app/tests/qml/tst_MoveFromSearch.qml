import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A move from search results gives no folder, so the thread leaves
// the Inbox and keeps its other folders (the demo's accounts are Gmail's). It still matches, so its
// row stays; only Spam and Trash take it out of the results. The toast speaks of the threads that
// changed. A search in an open folder shows only that folder, so a move leaves it, and so does a
// move after which the person opens another folder at once.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell
    readonly property var pane: shell.listPane
    readonly property var view: shell.listPane.listView
    readonly property var actions: shell.readerActions

    readonly property var stored: JSON.parse(boxes.json)
    readonly property var gmail: stored.accounts.find(a => a.name === "Gmail")
    readonly property real travel: idOf("Label_1")
    readonly property real legal: idOf("Label_2")
    readonly property real receipts: idOf("Label_3")
    // What the search finds, by where it is at the start.
    property real inInbox: -1
    property real inInboxAndTravel: -1
    property var inTravel: []
    readonly property var checkedThree: [inInbox, inInboxAndTravel, inTravel[1]]
    readonly property var archived: [inInboxAndTravel, inTravel[1]]

    // How many rows left together last.
    property int faded: 0
    // While it is true, no row may leave the list, also when it comes back.
    property bool rowsStay: false
    Connections {
        target: test.pane
        function onLeavingRowsChanged() {
            if (!test.pane.leavingRows.length) return
            test.faded = test.pane.leavingRows.length
            if (test.rowsStay) test.check(false, "a row fades out of the results")
        }
    }
    Connections {
        target: test.shell.threads
        function onRowsRemoved() { if (test.rowsStay) test.check(false, "a row leaves the results") }
        function onModelReset() { if (test.rowsStay) test.check(false, "the results are made again") }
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
    function folder(id) { return find(shell, c => c.modelData?.id === id && c.current !== undefined) }
    function row(thread) { return find(view, c => c.model?.threadId === thread && c.subject !== undefined) }
    function item(id) {
        if (!actions.menu.visible) return null
        for (let i = 0; i < actions.menu.count; i++)
            if (actions.menu.itemAt(i).entry?.id === id) return actions.menu.itemAt(i)
        return null
    }
    function settled(id) { return shell.folderId === id && !shell.threads.folderLoading && shell.localRead }
    function inbox() { return shell.mailbox === "inbox" && !shell.threads.searching && shell.localRead && shell.threads.threadCount > 0 }
    function searched(n) { return shell.threads.searching && !shell.threads.folderLoading && shell.threads.threadCount === n }
    function current(thread) { return shell.currentThread === thread && shell.thread !== null }
    // The list has these threads and no other.
    function only(threads) { return shell.threads.threadCount === threads.length && threads.every(t => shell.threads.rowOf(t) >= 0) }
    function choose(threads) { for (const t of threads) shell.threads.toggleChecked(shell.threads.rowOf(t)) }
    // The bar of the selection: the mail keys act only on a thread that is open.
    function choosing(n) { return shell.actionBar.opened && shell.threads.checkedCount === n }
    function barButton(icon) { return find(shell.actionBar.contentItem, c => c.clicked !== undefined && c.icon?.name === icon) }
    function picking() { return actions.picker.visible && actions.picker.items.length > 0 }
    function pick(name) {
        for (const c of name) events.keyClickChar(c, Qt.NoModifier, -1)
        events.keyClick(Qt.Key_Return, Qt.NoModifier, -1)
    }
    // The toast's last text: its lifetime runs ahead of the clock here, so it can be gone already.
    function said(text) { return !actions.picker.visible && !actions.menu.visible && shell.toast.message === text }

    TestEvent { id: events }
    Mailboxes { id: boxes }
    RailedShell {
        id: workspace
        anchors.fill: parent
        Component.onCompleted: {
            shell.sidebarExpanded = true
            shell.openAccounts = {}
        }
    }

    StepDriver {
        id: driver
        timeout: 4000
        steps: [
            { what: "the Unified Inbox with three accounts", until: () => shell.nav.accounts.length === 3 && shell.threads.threadCount === 16,
              then: () => shell.goAccount(shell.nav.accounts.findIndex(a => a.id === test.gmail.id)) },
            { what: "Gmail's Inbox", until: () => shell.scope === test.gmail.id && test.inbox() && test.folder(test.travel) !== null,
              then: () => pane.search.text = "the" },
            { what: "a word of four threads", until: () => test.searched(4), then: () => {
                const found = [0, 1, 2, 3].map(i => shell.threads.threadId(i))
                const named = text => found.filter(t => shell.rowHeader(t).subject.startsWith(text))[0]
                test.inInbox = named("Contract draft")
                test.inInboxAndTravel = named("Flight change")
                test.inTravel = [named("Venue photos"), named("Q4 offsite")]
                test.rowsStay = true
                test.click(test.row(test.inTravel[0]), Qt.RightButton)
            } },

            // The menu.
            { what: "the menu of a thread that is not in the Inbox", until: () => test.item("inbox") !== null, then: () => {
                check(actions.move(actions.targets[0], test.legal).from === -1, "a search gives no folder")
                test.click(test.item("inbox"))
            } },
            { what: "Move to Inbox", until: () => test.said("Moved to Inbox"), then: () => test.click(test.row(test.inInbox)) },

            // The picker, with one thread. It refuses a folder that has the thread, so the thread
            // goes there while the picker is open.
            { what: "a thread of the Inbox", until: () => test.current(test.inInbox), then: () => test.key(Qt.Key_V) },
            { what: "Move", until: () => test.picking(),
              then: () => shell.threads.moveThreads(JSON.stringify([actions.move(actions.targets[0], test.legal)]), "Legal") },
            { what: "it moves while the picker is open", until: () => shell.toast.message === "Moved to Legal", then: () => {
                check(test.picking(), "the picker is open")
                test.pick("legal")
            } },
            { what: "it was in Legal", until: () => test.said("Already in Legal"), then: () => test.choose(test.checkedThree) },

            // The picker, with a selection.
            { what: "three threads of the results", until: () => test.choosing(3), then: () => test.click(test.barButton("move")) },
            { what: "Move for three threads", until: () => test.picking() && actions.picker.bulk, then: () => {
                test.pick("legal")
                check(shell.removal === null, "no row leaves, so the move does not wait")
            } },
            { what: "one of them was in Legal", until: () => test.said("Moved 2 threads to Legal"), then: () => {
                check(shell.threads.checkedCount === 0, "nothing is checked")
                check(test.only([...test.checkedThree, test.inTravel[0]]), "the results are the same")
                test.rowsStay = false
                pane.search.text = ""
            } },
            { what: "the Inbox has the menu's thread and not the three", until: () => test.inbox() && shell.threads.rowOf(test.inTravel[0]) >= 0 && test.checkedThree.every(t => shell.threads.rowOf(t) < 0),
              then: () => test.click(test.folder(test.legal)) },
            { what: "Legal has the three threads", until: () => test.settled(test.legal) && test.only(test.checkedThree),
              then: () => test.click(test.folder(test.travel)) },
            { what: "Travel keeps its threads", until: () => test.settled(test.travel) && test.only([test.inInboxAndTravel, ...test.inTravel]),
              then: () => test.choose(test.archived) },

            // The folder at the choice counts, not the one on screen when the rows are gone.
            { what: "two threads of Travel", until: () => test.choosing(2), then: () => test.click(test.barButton("move")) },
            { what: "Move for them", until: () => test.picking() && actions.picker.bulk, then: () => {
                test.pick("receipts")
                check(pane.leavingRows.length === 2, "the two rows leave Travel together")
                const row = gmail.rows.find(r => r.id === test.legal)
                shell.go(gmail.id, row.key, row)
                check(pane.leavingRows.length === 0, "the rows of the next folder do not leave")
            } },
            { what: "Legal opens during the move", until: () => test.said("Moved 2 threads to Receipts") && test.settled(test.legal) && test.only(test.checkedThree),
              then: () => test.click(test.folder(test.travel)) },
            { what: "the two threads left Travel", until: () => test.settled(test.travel) && test.only([test.inTravel[0]]),
              then: () => test.click(test.folder(test.legal)) },

            // A search in a folder.
            { what: "Legal again", until: () => test.settled(test.legal) && test.only(test.checkedThree), then: () => pane.search.text = "flight" },
            { what: "a word finds one thread of Legal", until: () => test.searched(1) && test.row(test.inInboxAndTravel) !== null,
              then: () => test.click(test.row(test.inInboxAndTravel)) },
            { what: "it is open", until: () => test.current(test.inInboxAndTravel), then: () => test.key(Qt.Key_V) },
            { what: "Move in the search of Legal", until: () => test.picking(), then: () => test.pick("travel") },
            { what: "the thread left the results", until: () => test.said("Moved to Travel") && shell.threads.threadCount === 0, then: () => pane.search.text = "" },
            { what: "the thread left Legal", until: () => !shell.threads.searching && test.settled(test.legal) && test.only([test.inInbox, test.inTravel[1]]),
              then: () => {
                  shell.go(gmail.id, "inbox")
                  pane.search.text = "contract"
              } },

            // Spam: the results have no mail of it, and "Not spam" takes the thread out of it.
            { what: "a thread that is only in Legal", until: () => shell.mailbox === "inbox" && test.searched(2) && test.row(test.inInbox) !== null,
              then: () => test.click(test.row(test.inInbox), Qt.RightButton) },
            { what: "its menu", until: () => test.item("spam") !== null, then: () => test.click(test.item("spam")) },
            { what: "Mark as spam", until: () => test.said("Moved to Spam") && test.only([test.inTravel[1]]), then: () => pane.search.text = "in:spam contract" },
            { what: "a search in Spam", until: () => test.searched(1) && test.row(test.inInbox) !== null, then: () => test.click(test.row(test.inInbox), Qt.RightButton) },
            { what: "the menu of a thread in Spam", until: () => test.item("notSpam") !== null, then: () => test.click(test.item("notSpam")) },
            { what: "Not spam", until: () => test.said("Moved to Inbox") && shell.threads.threadCount === 0, then: () => pane.search.text = "" },
            { what: "it is in the Inbox", until: () => test.inbox() && shell.threads.rowOf(test.inInbox) >= 0, then: () => shell.go(gmail.id, "archive") },

            // Gmail has no Archive folder: the Archive lists the mail outside the Inbox.
            { what: "the Archive", until: () => shell.mailbox === "archive" && shell.localRead && test.archived.every(t => shell.threads.rowOf(t) >= 0),
              then: () => test.choose(test.archived) },
            { what: "two threads of the Archive", until: () => test.choosing(2), then: () => {
                test.faded = 0
                test.click(test.barButton("inbox"))
            } },
            { what: "Move to Inbox for them", until: () => test.said("Moved 2 threads to Inbox") && test.archived.every(t => shell.threads.rowOf(t) < 0), then: () => {
                check(test.faded === 2, "the two rows leave the Archive together")
                shell.go(gmail.id, "inbox")
            } },
            { what: "they are in the Inbox", until: () => test.inbox() && test.archived.every(t => shell.threads.rowOf(t) >= 0), then: () => shell.toast.dismiss() },
            // The toast would stay open past the end of the test.
            { what: "the toast is gone", until: () => !shell.toast.visible },
        ]
    }
}
