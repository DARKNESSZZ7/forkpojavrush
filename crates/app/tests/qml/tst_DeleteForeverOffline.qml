// env: HYPERBOX_DEMO_STATE=body-offline
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Delete forever while the account is offline: the reader's button,
// the menu, the key and the bar give the reason, and no question opens.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var view: shell.listPane.listView
    readonly property var actions: shell.readerActions
    readonly property string reason: "Connect to the internet to delete forever."
    property var ids: []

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
    function row(thread) { return find(view, c => c.model?.threadId === thread && c.subject !== undefined) }
    function button(item) { return find(item, c => c.clicked !== undefined && c.icon?.name === "trash") }
    function blocked(item) { return item?.text === "Delete forever" && !item.enabled && item.tooltip === reason }
    function entry() {
        if (!actions.menu.opened) return null
        for (let i = 0; i < actions.menu.count; i++)
            if (actions.menu.itemAt(i).entry?.id === "deleteForever") return actions.menu.itemAt(i)
        return null
    }

    StepDriver {
        id: driver
        timeout: 12000
        steps: [
            { what: "the Inbox", until: () => shell.threads.threadCount > 2, then: () => {
                test.ids = [0, 1].map(i => shell.threads.threadId(i))
                for (const id of test.ids) shell.threads.toggleChecked(shell.threads.rowOf(id))
            } },
            { what: "two threads", until: () => shell.actionBar.opened && shell.threads.checkedCount === 2, then: () => click(test.button(shell.actionBar.contentItem)) },
            { what: "they are in the Trash", until: () => shell.toast.message === "Moved 2 threads to Trash", then: () => {
                shell.toast.dismiss()
                shell.go(-1, "trash")
            } },
            { what: "the Trash", until: () => shell.mailbox === "trash" && shell.localRead && test.ids.every(t => test.row(t) !== null) && !shell.toast.visible, then: () => click(test.row(test.ids[0])) },
            { what: "the reader's button is off", until: () => shell.currentThread === test.ids[0] && test.blocked(test.button(shell.readerPane)), then: () => {
                click(test.button(shell.readerPane))
                view.forceActiveFocus()
                events.keyClick(Qt.Key_Delete, Qt.NoModifier, -1)
            } },
            { what: "the key gives the reason", until: () => shell.toast.message === test.reason, then: () => {
                check(!actions.foreverDialog.visible, "and asks nothing")
                shell.toast.dismiss()
                click(test.row(test.ids[1]), Qt.RightButton)
            } },
            { what: "the menu", until: () => test.entry() !== null, then: () => {
                check(!test.entry().enabled && test.entry().entry.reason === test.reason, "the entry is off, with the reason")
                click(test.entry())
                check(!actions.foreverDialog.visible, "a click on it asks nothing")
                actions.dismiss()
                for (const id of test.ids) shell.threads.toggleChecked(shell.threads.rowOf(id))
            } },
            { what: "the bar's button is off", until: () => shell.threads.checkedCount === 2 && !actions.menu.visible && test.blocked(test.button(shell.actionBar.contentItem)), then: () => {
                click(test.button(shell.actionBar.contentItem))
                check(!actions.foreverDialog.visible, "and asks nothing")
                check(shell.threads.threadCount === 2, "the threads stay")
            } },
            { what: "the toast is gone", until: () => !shell.toast.visible },
        ]
    }
}
