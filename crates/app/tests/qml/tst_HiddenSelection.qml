import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. In Scheduled and in Drafts the rows are not the threads of
// ThreadListModel. The checkbox, X, Shift J, Ctrl A and Ctrl click there check none of its
// threads, so the next key acts on no thread that the person does not see.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property var scheduled: JSON.parse(Composer.outboxJson).filter(m => m.scheduled)
    readonly property var view: shell.listPane.listView
    readonly property var compose: shell.compose
    readonly property var toast: compose.toast
    property var inbox: []
    property real thread: -1
    TestEvent { id: events }
    QtObject { id: fakeWindow; signal closing(var event); function close() {} }
    Component.onCompleted: compose.window = fakeWindow
    Item {
        width: 1280
        height: 800
        AppShell { id: shell; anchors.fill: parent }
    }
    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function key(k, modifiers) { events.keyClick(k, modifiers ?? Qt.NoModifier, -1) }
    function find(item, match) {
        if (!item || !item.visible) return null
        if (match(item)) return item
        for (const c of item.children) {
            const found = find(c, match)
            if (found) return found
        }
        return null
    }
    function threads() {
        const ids = []
        for (let i = 0; i < shell.threads.threadCount; i++) ids.push(shell.threads.threadId(i))
        return ids
    }
    function noThread(how) {
        check(shell.threads.checkedCount === 0, how + " checked " + shell.threads.checkedCount + " threads that nobody sees")
    }
    function onCheckbox() {
        const r = view.itemAtIndex(0), p = r.mapToItem(view, r.leftInset + 17, r.height / 2)
        events.mouseMove(view, p.x, p.y, -1, Qt.NoButton, Qt.NoModifier)
        events.mouseClick(view, p.x, p.y, Qt.LeftButton, Qt.NoModifier, -1)
    }

    StepDriver {
        id: driver
        steps: [
            { what: "the inbox", until: () => shell.threads.threadCount > 3 && shell.thread !== null && shell.messages.length > 0, then: () => {
                test.inbox = threads()
                test.thread = shell.currentThread
                Composer.send(91, JSON.stringify({
                    kind: "new", message: -1, account: shell.accounts[0].id, at: Math.floor(Date.now() / 1000) + 2 * 86400,
                    recipients: [{ name: "Lina Haddad", email: "lina@example.com", field: "to", invalid: false }],
                    subject: "The plan", text: "Later."
                }))
            } },
            { what: "the message is scheduled", until: () => test.scheduled.length === 1, then: () => shell.goHere("scheduled") },
            { what: "Scheduled lists it", until: () => shell.scheduledView && view.count === 1 && shell.outboxMessage !== null && view.itemAtIndex(0), then: () => {
                onCheckbox()
                noThread("the checkbox in Scheduled")
                view.forceActiveFocus()
                key(Qt.Key_X)
                noThread("X in Scheduled")
                key(Qt.Key_J, Qt.ShiftModifier)
                noThread("Shift J in Scheduled")
                key(Qt.Key_A, Qt.ControlModifier)
                noThread("Ctrl A in Scheduled")
                check(!shell.selecting && !shell.canSelectAll && !shell.actionBar.visible, "Scheduled has no selection")
                key(Qt.Key_E)
            } },
            // Were they checked, the bar would show here and its Delete would take the whole Inbox.
            { what: "no bar to act on them", then: () => {
                const bin = find(shell.actionBar.contentItem, c => c.clicked !== undefined && c.text === "Delete")
                if (shell.actionBar.visible && bin) events.mouseClick(bin, bin.width / 2, bin.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
            } },
            { what: "back to the Inbox", then: () => shell.go(-1, "inbox", "") },
            { what: "no thread left it", until: () => shell.threads.threadCount > 0 && shell.thread !== null, then: () => {
                const now = threads()
                check(test.inbox.every(id => now.includes(id)), "the Inbox lost threads: " + test.inbox.filter(id => !now.includes(id)))
                check(!toast.opened, "nothing was done: " + toast.message)
                check(test.scheduled.length === 1, "the message is still scheduled")
                shell.listPane.currentIndex = shell.threads.rowOf(test.thread)
            } },
            { what: "a thread to answer", until: () => shell.currentThread === test.thread && shell.messages.length > 0, then: () => compose.reply(false) },
            { what: "the reply", until: () => compose.replying && compose.replyEditor.editor.activeFocus, then: () => { for (const c of "Yes") events.keyClickChar(c, Qt.NoModifier, -1) } },
            { what: "its draft", until: () => JSON.parse(Composer.draftsJson || "[]").length === 1, then: () => key(Qt.Key_Escape) },
            { what: "to Drafts", until: () => !compose.replying, then: () => shell.go(-1, "drafts", "") },
            { what: "Drafts lists it", until: () => shell.draftsView && view.count === 1 && view.itemAtIndex(0), then: () => {
                // At once, and again when the store answered.
                onCheckbox()
                noThread("the checkbox in Drafts")
                view.forceActiveFocus()
                key(Qt.Key_X)
                noThread("X in Drafts")
                key(Qt.Key_Escape)
                const r = view.itemAtIndex(0)
                events.mouseClick(r, r.width / 2, r.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
            } },
            { what: "the draft opens in its thread", until: () => compose.replying && shell.currentThread === test.thread && shell.thread !== null, then: () => {
                compose.replyEditor.editor.forceActiveFocus()
                key(Qt.Key_Escape)
            } },
            { what: "the thread's menu", until: () => !compose.replying && compose.replyLine !== null, then: () => shell.readerActions.showOpen(test.thread, shell.readerPane.toolbar.moreButton) },
            { what: "it does not select a thread that is no row of Drafts", until: () => shell.readerActions.menu.opened, then: () => {
                const menu = shell.readerActions.menu
                for (let i = 0; i < menu.count; i++) check(menu.itemAt(i).entry?.id !== "select", "Select in the thread's menu")
                shell.readerActions.dismiss()
            } },
            { what: "the menu goes", until: () => !shell.readerActions.menu.visible },
        ]
    }
}
