import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Many drafts at once in Drafts, on the demo engine with real keys
// and clicks: the checks, the bar with Delete alone, one toast and one Undo that brings every draft
// back with its text and its file, the menus, the palette. The answered thread stays. A draft that
// is open in the composer stays, and so does one that Hyperbox could not discard.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property var view: shell.listPane.listView
    readonly property var compose: shell.compose
    readonly property var toast: compose.toast
    readonly property var bar: shell.actionBar
    readonly property var actions: shell.readerActions
    readonly property var saved: JSON.parse(Composer.draftsJson || "[]")
    readonly property url file: Qt.resolvedUrl("tst_DraftsBulkDelete.qml")
    property var toasts: []
    property var ids: []
    property var inbox: []
    property string before
    property real thread: -1
    property int messages: 0
    TestEvent { id: events }
    QtObject { id: fakeWindow; signal closing(var event); function close() {} }
    Component.onCompleted: compose.window = fakeWindow
    Item {
        width: 1280
        height: 800
        AppShell { id: shell; anchors.fill: parent; commandCenter: commands }
        CommandCenter { id: commands; sources: shell.commandSources; keysEnabled: shell.paletteKeys }
    }
    Connections {
        target: toast
        function onOpened() { test.toasts.push(toast.message) }
    }

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function key(k, modifiers) { events.keyClick(k, modifiers ?? Qt.NoModifier, -1) }
    function type(text) { for (const c of text) events.keyClickChar(c, Qt.NoModifier, -1) }
    function click(item, button, modifiers) {
        events.mouseClick(item, item.width / 2, item.height / 2, button ?? Qt.LeftButton, modifiers ?? Qt.NoModifier, -1)
    }
    function find(item, match) {
        if (!item || !item.visible) return null
        if (match(item)) return item
        for (const c of item.children) {
            const found = find(c, match)
            if (found) return found
        }
        return null
    }
    function buttons() {
        const names = []
        find(bar.contentItem, c => { if (c.clicked !== undefined && c.text) names.push(c.text); return false })
        return names.join()
    }
    function barButton(name) { return find(bar.contentItem, c => c.clicked !== undefined && c.text === name) }
    function menuItem(id) {
        for (let i = 0; actions.menu.opened && i < actions.menu.count; i++)
            if (actions.menu.itemAt(i).entry?.id === id) return actions.menu.itemAt(i)
        return null
    }
    function menuIds() {
        const ids = []
        for (let i = 0; i < actions.menu.count; i++) if (actions.menu.itemAt(i).entry?.id) ids.push(actions.menu.itemAt(i).entry.id)
        return ids.join()
    }
    function threads() {
        const ids = []
        for (let i = 0; i < shell.threads.threadCount; i++) ids.push(shell.threads.threadId(i))
        return ids
    }
    function subjects() {
        const names = []
        for (let i = 0; i < view.count; i++) names.push(shell.listPane.model.get(i).subject)
        return names.sort().join()
    }
    function row(subject) {
        for (let i = 0; i < view.count; i++) if (shell.listPane.model.get(i).subject === subject) return i
        return -1
    }
    function save(n) {
        const id = Composer.newDraftId()
        ids = ids.concat([String(id)])
        Composer.saveDraft(id, JSON.stringify({
            kind: "new", message: -1, account: shell.accounts[0].id, subject: "Plan " + n, text: "Text " + n,
            recipients: [{ name: "Lina Haddad", email: "lina@example.com", field: "to", invalid: false }],
            attachments: n === 1 ? [{ fileId: "stored:0", name: "tst_DraftsBulkDelete.qml", sourceUrl: String(test.file) }] : []
        }), 1)
    }
    function undo() {
        toast.actionClicked()
        toast.close()
    }
    function oneToast(text) {
        check(toasts.length === 1 && toasts[0] === text, "one toast, " + text + ": " + JSON.stringify(toasts))
        toasts = []
    }
    // Every draft is there again after Undo, and none is checked.
    function undone() {
        return { what: "Undo brings every draft back", until: () => view.count === 4 && !Object.keys(compose.bulks).length && !toast.visible, then: () => {
            check(subjects() === test.before, "the same drafts: " + subjects())
            check(!shell.selecting, "none is checked")
            toasts = []
            view.forceActiveFocus()
        } }
    }

    StepDriver {
        id: driver
        steps: [
            { what: "a thread to answer", until: () => shell.threads.threadCount > 3 && shell.thread !== null && shell.messages.length > 0, then: () => {
                test.thread = shell.currentThread
                test.messages = shell.allMessages.length
                test.inbox = threads()
                compose.reply(false)
            } },
            { what: "the reply", until: () => compose.replying && compose.replyEditor.editor.activeFocus, then: () => type("My answer") },
            { what: "its draft", until: () => test.saved.length === 1, then: () => key(Qt.Key_Escape) },
            { what: "three more drafts", until: () => !compose.replying, then: () => { for (const n of [1, 2, 3]) save(n) } },
            { what: "to Drafts", until: () => test.saved.length === 4, then: () => shell.go(-1, "drafts", "") },
            { what: "the four drafts", until: () => shell.draftsView && view.count === 4 && view.itemAtIndex(3), then: () => {
                test.before = subjects()
                check(!bar.visible, "no bar before a check")
                shell.listPane.currentIndex = 0
                view.forceActiveFocus()
                key(Qt.Key_X)
            } },
            { what: "X checks the draft", until: () => bar.opened && shell.checks.checkedCount === 1, then: () => {
                check(view.itemAtIndex(0).checked && view.itemAtIndex(1).multiselect && !view.itemAtIndex(1).checked, "the rows show their checkboxes")
                check(bar.contentItem.Accessible.name === "1 selected", "the bar counts one")
                check(buttons() === "Clear selection,Delete,More actions", "the bar has only Delete: " + buttons())
                check(shell.summaryPane.visible && !!find(shell.summaryPane, c => c.text === "1 draft selected"), "the summary counts one")
                key(Qt.Key_J, Qt.ShiftModifier)
                key(Qt.Key_J, Qt.ShiftModifier)
                check(shell.checks.checkedCount === 3, "Shift J checks more")
                key(Qt.Key_K, Qt.ShiftModifier)
                check(shell.checks.checkedCount === 2 && view.itemAtIndex(1).checked && !view.itemAtIndex(2).checked, "Shift K gives one back")
                for (const k of [Qt.Key_E, Qt.Key_S, Qt.Key_U, Qt.Key_V]) key(k)
                check(shell.checks.checkedCount === 2 && !toast.opened && !actions.menusOpen, "the keys of a thread do nothing")
                key(Qt.Key_Escape)
                check(!shell.selecting, "Esc clears")
                key(Qt.Key_A, Qt.ControlModifier)
            } },
            { what: "Ctrl A checks them all", until: () => bar.opened && shell.checks.checkedCount === 4, then: () => {
                check(!!find(shell, c => c.text === "All 4 drafts in view are selected."), "the line under the list")
                check(!!find(shell.summaryPane, c => c.text === "4 drafts selected"), "the summary counts four")
                check(shell.threads.checkedCount === 0, "no thread is checked")
                click(barButton("Delete"))
                check(shell.listPane.leavingRows.length === 4 && [0, 1, 2, 3].every(i => view.itemAtIndex(i).leaving), "the four rows leave together, on the click")
                shell.endRemoval()
                check(view.count === 0 && test.saved.length === 4 && toast.visible, "the list and the toast do not wait for the store")
            } },
            { what: "Delete discards the four", until: () => test.saved.length === 0 && view.count === 0 && toast.opened, then: () => {
                oneToast("4 drafts discarded")
                check(!shell.selecting && !bar.visible, "the selection is over")
                undo()
            } },
            undone(),
            { what: "open the one with a file", then: () => compose.resumeDraft(test.ids[0]) },
            { what: "it has its text and its file", until: () => compose.sheet.opened && compose.sheet.bodyEditor.content().text === "Text 1", then: () => {
                check(compose.sheetState.attachments.length === 1 && compose.sheetState.attachments[0].name === "tst_DraftsBulkDelete.qml" && compose.sheetState.attachments[0].size > 0,
                      "the file: " + JSON.stringify(compose.sheetState.attachments))
                check(compose.sheetState.recipients.length === 1 && compose.sheetState.recipients[0].email === "lina@example.com", "the recipient")
                view.forceActiveFocus()
                shell.selectAll()
                shell.discardChecked()
            } },
            { what: "the open draft stays", until: () => toast.opened && test.saved.length === 1, then: () => {
                check(test.saved[0].id === test.ids[0] && compose.sheet.opened, "it is the open one")
                oneToast("3 drafts discarded, but Hyperbox could not discard 1")
                check(shell.checks.checkedCount === 1, "it stays checked")
                undo()
                shell.checks.clearChecked()
                compose.sheet.close()
            } },
            { what: "the sheet closes", until: () => !compose.sheet.visible, then: () => { if (toast.visible) toast.close() } },
            undone(),
            // The answered thread and its messages.
            { what: "the Inbox", then: () => shell.go(-1, "inbox", "") },
            { what: "it has every thread", until: () => shell.threads.threadCount >= test.inbox.length, then: () => {
                check(test.inbox.every(id => threads().includes(id)), "no thread left the Inbox")
                shell.listPane.currentIndex = shell.threads.rowOf(test.thread)
            } },
            { what: "the answered one", until: () => shell.currentThread === test.thread && shell.thread !== null && shell.allMessages.length > 0, then: () => {
                check(shell.allMessages.filter(m => !m.draft).length === test.messages, "with its messages")
                shell.go(-1, "drafts", "")
            } },
            { what: "a right click on a row", until: () => shell.draftsView && view.count === 4 && view.itemAtIndex(row("Plan 2")), then: () => click(view.itemAtIndex(row("Plan 2")), Qt.RightButton) },
            { what: "its menu", until: () => menuItem("openDraft"), then: () => {
                check(menuIds() === "openDraft,selectDraft,discardRow", "Open, Select, Discard: " + menuIds())
                check(!compose.sheet.visible, "the right click opened no draft")
                click(menuItem("selectDraft"))
            } },
            { what: "Select checks it", until: () => !actions.menu.visible && shell.checks.checkedCount === 1, then: () => {
                check(shell.checks.checkedRows()[0].subject === "Plan 2", "that draft")
                click(view.itemAtIndex(row("Plan 3")), Qt.RightButton)
            } },
            { what: "a right click on a row that is not checked", until: () => menuItem("discardRow"), then: () => click(menuItem("discardRow")) },
            { what: "discards that draft alone", until: () => !actions.menu.visible && toast.opened && view.count === 3, then: () => {
                check(row("Plan 3") < 0 && row("Plan 2") >= 0, "Plan 3 goes")
                oneToast("Draft discarded")
                check(shell.checks.checkedCount === 1, "the selection stays")
                undo()
            } },
            { what: "Undo", until: () => view.count === 4 && test.saved.length === 4 && !toast.visible, then: () => {
                check(!compose.sheet.visible, "the draft is back in the list, not open")
                if (toast.visible) toast.close()
                click(view.itemAtIndex(row("Plan 3")), Qt.LeftButton, Qt.ControlModifier)
                check(shell.checks.checkedCount === 2, "Ctrl click adds it")
            } },
            { what: "a right click on a checked row", until: () => !toast.visible, then: () => { toasts = []; click(view.itemAtIndex(row("Plan 2")), Qt.RightButton) } },
            { what: "the menu of the selection", until: () => menuItem("discardDrafts"), then: () => {
                check(menuIds() === "clear,discardDrafts", "Clear and Discard: " + menuIds())
                click(menuItem("discardDrafts"))
            } },
            { what: "discards the two", until: () => !actions.menu.visible && toast.opened && view.count === 2, then: () => {
                check(row("Plan 1") >= 0 && row("Plan 2") < 0 && row("Plan 3") < 0, "the two that were checked")
                oneToast("2 drafts discarded")
                key(Qt.Key_Z)
            } },
            { what: "Z undoes it", until: () => view.count === 4, then: () => { if (toast.visible) toast.close() } },
            undone(),
            { what: "Shift F10 on the row", then: () => { shell.listPane.currentIndex = row("Plan 1"); key(Qt.Key_F10, Qt.ShiftModifier) } },
            { what: "the same menu", until: () => menuItem("openDraft"), then: () => {
                check(actions.menu.keyboardCurrent, "the keyboard has it")
                click(menuItem("openDraft"))
            } },
            { what: "Open opens it", until: () => compose.sheet.opened && compose.sheet.subject === "Plan 1", then: () => compose.sheet.close() },
            { what: "the palette", until: () => !compose.sheet.visible, then: () => { if (toast.visible) toast.close(); commands.open() } },
            { what: "Select all in it", until: () => commands.commandPalette.opened, then: () => {
                check(commands.commandPalette.items.every(i => i.id !== "selectUnread"), "no Select unread for drafts")
                type("select all")
                key(Qt.Key_Return)
            } },
            { what: "checks the drafts", until: () => !commands.commandPalette.visible && bar.opened && shell.checks.checkedCount === 4, then: () => { toasts = []; click(barButton("More actions")) } },
            { what: "the menu of the bar", until: () => menuItem("discardDrafts"), then: () => {
                check(menuIds() === "clear,discardDrafts", "the bar's menu: " + menuIds())
                click(menuItem("clear"))
            } },
            { what: "clears", until: () => !actions.menu.visible && !shell.selecting, then: () => { view.forceActiveFocus(); key(Qt.Key_X) } },
            { what: "leave with a check", until: () => shell.checks.checkedCount === 1, then: () => shell.go(-1, "inbox", "") },
            { what: "and come back", until: () => !shell.draftsView && shell.threads.threadCount > 0, then: () => {
                check(!shell.selecting, "nothing is checked in the Inbox")
                shell.go(-1, "drafts", "")
            } },
            { what: "the check is gone", until: () => view.count === 4 && view.itemAtIndex(3), then: () => {
                check(!shell.selecting, "the selection ends with its mailbox")
                // A draft that is not in the store: the server refused it, or another computer took it.
                const rows = shell.checks.entries.filter(r => r.subject === "Plan 1" || r.subject === "Plan 2")
                compose.discardDrafts(rows.concat([{ entryKey: "server/1/987654", draftId: "", serverMessage: 987654 }]))
            } },
            { what: "a draft that fails stops no other", until: () => toast.opened && view.count === 2 && toast.message.includes("could not"), then: () => {
                // The toast that came at once says what happened in the end.
                toasts = [toast.message]
                oneToast("2 drafts discarded, but Hyperbox could not discard 1")
                undo()
            } },
            undone(),
            { what: "only drafts that fail", then: () => compose.discardDrafts([{ entryKey: "server/1/987654", draftId: "", serverMessage: 987654 }]) },
            { what: "the person is told", until: () => toast.opened && toast.error, then: () => {
                check(!toast.message.includes("discarded") && view.count === 4, "an error, and every draft stays: " + toasts)
                toast.close()
            } },
            { what: "the toast goes", until: () => !toast.visible },
        ]
    }
}
