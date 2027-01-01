import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Delete forever in the demo, with real clicks and keys: the key,
// the reader, the bar, the menu and the results of a search, in the Trash and in Spam. It asks each
// time, Cancel and a plain Enter delete nothing, and the toast has no Undo: Z brings nothing back.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var view: shell.listPane.listView
    readonly property var actions: shell.readerActions
    readonly property var question: actions.foreverDialog
    // Threads of the Unified Inbox: four go to the Trash and three to Spam. The person sent an answer
    // in junk[1]. Gmail moves a thread whole, so the answer has the labels Sent and Spam.
    property var binned: []
    property var junk: []
    property var toSpam: []
    Connections {
        target: MailService
        function onThreadMenuReady(id, json) {
            if (test.toSpam.length < 3 && test.junk.includes(id)) {
                const menu = JSON.parse(json)
                test.toSpam.push({ id, from: menu.inboxId, to: menu.spamId, leaves: true })
            }
        }
    }

    TestEvent { id: events }
    AppShell { id: shell; anchors.fill: parent }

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
    function key(k, modifiers = Qt.NoModifier) { events.keyClick(k, modifiers, -1) }
    function mailKey(k) {
        view.forceActiveFocus()
        key(k)
    }
    function row(thread) { return find(view, c => c.model?.threadId === thread && c.subject !== undefined) }
    function button(item, icon) { return find(item, c => c.clicked !== undefined && c.icon?.name === icon) }
    function inQuestion(text) { return find(question.contentItem, c => c.clicked !== undefined && c.text === text) }
    function item(id) {
        if (!actions.menu.opened) return null
        for (let i = 0; i < actions.menu.count; i++)
            if (actions.menu.itemAt(i).entry?.id === id) return actions.menu.itemAt(i)
        return null
    }
    // The list of `mailbox` has these threads and no other.
    function lists(mailbox, threads) { return shell.mailbox === mailbox && !shell.threads.searching && shell.localRead && only(threads) }
    function only(threads) { return shell.threads.threadCount === threads.length && threads.every(t => shell.threads.rowOf(t) >= 0) }
    function choose(threads) { for (const t of threads) shell.threads.toggleChecked(shell.threads.rowOf(t)) }
    function choosing(n) { return shell.actionBar.opened && shell.threads.checkedCount === n }
    function asked(title) { return question.opened && question.title === title }
    function closed() { return !question.visible && !actions.menu.visible }
    // The toast's last text: its lifetime runs ahead of the clock here, so it can be gone already.
    function deleted(text) { return closed() && shell.toast.message === text && shell.toast.action === "" }
    StepDriver {
        id: driver
        timeout: 4000
        steps: [
            { what: "the Unified Inbox", until: () => shell.nav.accounts.length === 3 && shell.threads.threadCount === 16, then: () => {
                const ids = [0, 1, 2, 3, 4, 5, 6].map(i => shell.threads.threadId(i))
                test.binned = ids.slice(0, 4)
                test.junk = ids.slice(4)
                for (const id of test.junk) MailService.requestThreadMenu(id)
            } },
            { what: "the Spam folder of three threads", until: () => test.toSpam.length === 3, then: () => shell.threads.moveThreads(JSON.stringify(test.toSpam), "Spam") },
            { what: "three threads left the Inbox", until: () => shell.toast.message === "Moved 3 threads to Spam" && test.junk.every(t => shell.threads.rowOf(t) < 0), then: () => test.choose(test.binned) },
            { what: "four threads", until: () => test.choosing(4), then: () => {
                check(test.button(shell.actionBar.contentItem, "trash").text === "Delete", "the Inbox has Delete")
                test.click(test.button(shell.actionBar.contentItem, "trash"))
            } },
            { what: "Delete moves them to the Trash", until: () => shell.toast.message === "Moved 4 threads to Trash", then: () => {
                check(!question.visible, "a move does not ask")
                shell.go(-1, "trash")
            } },

            // The key, and the ways out of the question.
            { what: "the Trash", until: () => test.lists("trash", test.binned), then: () => test.click(test.row(test.binned[0])) },
            { what: "a thread of the Trash", until: () => shell.currentThread === test.binned[0] && shell.thread !== null && actions.current?.id === test.binned[0], then: () => test.mailKey(Qt.Key_Delete) },
            { what: "the key asks", until: () => test.asked("Delete this thread forever?"), then: () => {
                check(question.body === "It will be removed from Gmail and cannot be restored.", "the text, got " + question.body)
                check(test.inQuestion("Cancel").activeFocus, "the focus is on Cancel")
                test.key(Qt.Key_Return)
            } },
            { what: "a plain Enter cancels", until: () => test.closed(), then: () => {
                check(test.only(test.binned), "and deletes nothing")
                test.mailKey(Qt.Key_Delete)
            } },
            { what: "the question again", until: () => test.asked("Delete this thread forever?"), then: () => test.key(Qt.Key_Escape) },
            { what: "Esc cancels", until: () => test.closed(), then: () => {
                check(test.only(test.binned), "and deletes nothing")
                test.mailKey(Qt.Key_Delete)
            } },
            { what: "the question once more", until: () => test.asked("Delete this thread forever?"), then: () => test.key(Qt.Key_Return, Qt.ControlModifier) },
            { what: "Ctrl Enter deletes", until: () => test.deleted("Deleted 1 thread forever") && test.only(test.binned.slice(1)), then: () => test.mailKey(Qt.Key_Z) },

            // The reader. The next thread opened after the delete.
            { what: "the next thread is open", until: () => shell.currentThread === test.binned[1] && shell.thread !== null && actions.current?.id === test.binned[1], then: () => {
                const button = test.button(shell.readerPane, "trash")
                check(button?.text === "Delete forever" && button.enabled, "the reader has Delete forever")
                test.click(button)
            } },
            { what: "the reader asks", until: () => test.asked("Delete this thread forever?"), then: () => test.click(test.inQuestion("Delete forever")) },
            { what: "it is gone, and nothing came back", until: () => test.deleted("Deleted 1 thread forever") && test.only(test.binned.slice(2)), then: () => {
                shell.toast.dismiss()
                test.choose(test.binned.slice(2))
            } },

            // The bar.
            { what: "two threads of the Trash", until: () => test.choosing(2) && !shell.toast.visible, then: () => {
                const button = test.button(shell.actionBar.contentItem, "trash")
                check(button.text === "Delete forever" && button.enabled, "the bar has Delete forever, got " + button.text)
                test.click(button)
            } },
            { what: "the bar asks", until: () => test.asked("Delete 2 threads forever?"), then: () => {
                check(question.body === "They will be removed from Gmail and cannot be restored.", "the text of two, got " + question.body)
                test.click(test.inQuestion("Cancel"))
            } },
            { what: "Cancel keeps the selection", until: () => test.closed() && test.choosing(2), then: () => {
                check(test.only(test.binned.slice(2)), "and the threads")
                test.click(test.button(shell.actionBar.contentItem, "trash"))
            } },
            { what: "the bar asks again", until: () => test.asked("Delete 2 threads forever?"), then: () => test.click(test.inQuestion("Delete forever")) },
            { what: "the Trash is empty", until: () => test.deleted("Deleted 2 threads forever") && test.lists("trash", []), then: () => {
                check(shell.threads.checkedCount === 0, "nothing is checked")
                shell.go(-1, "spam")
            } },

            // Spam: the menu, then a search.
            { what: "Spam", until: () => test.lists("spam", test.junk), then: () => test.click(test.row(test.junk[0]), Qt.RightButton) },
            { what: "the menu in Spam", until: () => test.item("deleteForever") !== null, then: () => {
                check(test.item("delete") === null, "and no other Delete")
                test.click(test.item("deleteForever"))
            } },
            { what: "the menu asks", until: () => test.asked("Delete this thread forever?"), then: () => test.key(Qt.Key_Return, Qt.ControlModifier) },
            { what: "one thread of Spam is gone", until: () => test.deleted("Deleted 1 thread forever") && test.only(test.junk.slice(1)), then: () => {
                shell.go(-1, "inbox")
                shell.listPane.search.text = "in:spam"
            } },
            { what: "a search in Spam", until: () => shell.threads.searching && !shell.threads.folderLoading && test.only(test.junk.slice(1)), then: () => test.choose(test.junk.slice(1)) },
            { what: "one of the two has mail in Sent", until: () => test.choosing(2) && test.junk.slice(1).every(t => typeof actions.searchBins[t] === "boolean"), then: () => {
                check(test.button(shell.actionBar.contentItem, "trash").text === "Delete", "so the search has no Delete forever for them")
                test.choose([test.junk[1]])
            } },
            { what: "the other is only in Spam", until: () => test.choosing(1) && test.button(shell.actionBar.contentItem, "trash")?.text === "Delete forever",
              then: () => test.click(test.button(shell.actionBar.contentItem, "trash")) },
            { what: "the search asks", until: () => test.asked("Delete this thread forever?"), then: () => {
                check(question.body.endsWith("and cannot be restored."), "the text in a search, got " + question.body)
                test.key(Qt.Key_Return, Qt.ControlModifier)
            } },
            { what: "it left the results", until: () => shell.threads.checkedCount === 0 && test.only([test.junk[1]]) && test.closed(), then: () => {
                shell.listPane.search.text = ""
                shell.go(-1, "spam")
            } },
            { what: "Spam has the thread with the answer", until: () => test.lists("spam", [test.junk[1]]), then: () => test.click(test.row(test.junk[1]), Qt.RightButton) },
            { what: "its menu", until: () => test.item("deleteForever") !== null, then: () => test.click(test.item("deleteForever")) },
            { what: "the question for the last thread", until: () => test.asked("Delete this thread forever?"), then: () => {
                check(question.body === "It will be removed from Gmail and cannot be restored.", "all of it goes, got " + question.body)
                test.key(Qt.Key_Return, Qt.ControlModifier)
            } },
            { what: "Spam is empty", until: () => test.deleted("Deleted 1 thread forever") && test.lists("spam", []), then: () => shell.go(-1, "sent") },
            { what: "Sent", until: () => shell.mailbox === "sent" && !shell.threads.searching && shell.localRead && shell.threads.threadCount > 0, then: () => {
                check(shell.threads.rowOf(test.junk[1]) < 0, "Sent still has the answer of a deleted thread")
                shell.toast.dismiss()
                shell.go(-1, "inbox")
            } },
            { what: "the Inbox has none of them", until: () => shell.mailbox === "inbox" && !shell.threads.searching && shell.localRead && shell.threads.threadCount > 0 && !shell.toast.visible,
              then: () => check(test.binned.concat(test.junk).every(t => shell.threads.rowOf(t) < 0), "a deleted thread is in the Inbox") },
        ]
    }
}
