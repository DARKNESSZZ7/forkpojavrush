// env: HYPERBOX_DEMO_STATE=old-mail-refused
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The server keeps some of the emails of an emptied Trash: they come
// back into the list, one message says how many, and its button asks again. No Undo brings back mail
// that is gone.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property int timeout: 30000
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var emptying: shell?.folderEmptying ?? null
    readonly property var list: shell?.listPane ?? null
    readonly property var dialog: emptying?.dialog ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    readonly property string provider: work?.provider ?? ""

    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }
    function all(item, match, out = []) {
        if (!item || !item.visible) return out
        if (match(item)) out.push(item)
        for (const child of item.children) all(child, match, out)
        return out
    }
    function key(code, modifiers = Qt.NoModifier) { events.keyClick(code, modifiers, -1) }
    function says(text) { return all(list, c => c.text === text).length > 0 }
    function listed(name) { return shell.mailboxTitle === name && !shell.threads.folderLoading && shell.threads.threadCount > 0 }

    TestEvent { id: events }
    Loader {
        id: workspace
        anchors.fill: parent
        sourceComponent: RailedShell { Component.onCompleted: shell.sidebarExpanded = true }
    }

    StepDriver {
        id: driver
        timeout: 9000
        steps: [
            { what: "the demo", until: () => work !== null, then: () => {
                shell.goAccount(shell.nav.accounts.indexOf(work))
                shell.go(work.id, "inbox")
            } },
            // One thread goes to the Trash, with an Undo.
            { what: "the inbox", until: () => listed("Inbox"), then: () => {
                list.listView.currentIndex = 0
                list.listView.forceActiveFocus()
                key(Qt.Key_Delete)
            } },
            { what: "a deleted thread", until: () => shell.toast.visible && shell.toast.action === "Undo", then: () => {
                check(shell.offered !== null, "its Undo")
                shell.go(work.id, "trash")
            } },
            { what: "Trash", until: () => listed("Trash"), then: () => emptying.open(work.id, shell.rowOnScreen, "button") },
            { what: "the number", until: () => dialog.opened && dialog.body.includes("forever"), then: () => key(Qt.Key_Return, Qt.ControlModifier) },
            { what: "the list is empty", until: () => says("Emptying Trash…"), then: () => {} },
            { what: "the Undo of the deleted thread is gone", until: () => shell.offered === null && !shell.toast.visible, then: () => {} },
            { what: "the refused ones are back", timeout: 15000, until: () => shell.toast.visible && shell.toast.tone === "error" && listed("Trash"), then: () => {
                check(/^.+ did not delete \d+ emails$/.test(shell.toast.message) && shell.toast.message.startsWith(provider), "the message: " + shell.toast.message)
                is(shell.toast.action, "Try again", "its button")
                check(!says("Emptying Trash…"), "the list has its rows")
                all(shell.toast.contentItem, c => c.text === "Try again")[0].clicked()
            } },
            { what: "it asks again", until: () => dialog.opened && dialog.body.includes("forever"), then: () => {
                is(dialog.title, "Empty Trash?", "the title")
                key(Qt.Key_Escape)
            } }
        ]
    }
}
