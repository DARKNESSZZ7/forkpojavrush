// env: HYPERBOX_DEMO_COPIES=8
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Archive and Delete of every loaded thread of three accounts, with
// the keys and with no thread open: the list shows older mail at once and never "Inbox clear", one
// toast has one Undo, and an old error does not stay over it.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell
    readonly property var threads: shell.threads
    readonly property var pane: shell.listPane
    readonly property var view: pane.listView
    property int total: 0
    property var loaded: []

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function key(k, modifiers = Qt.NoModifier) {
        view.forceActiveFocus()
        events.keyClick(k, modifiers, -1)
    }
    function listed() { return Array.from({ length: view.count }, (_, i) => threads.threadId(i)) }
    function gone(ids) { const rows = new Set(listed()); return ids.every(id => !rows.has(id)) }
    function said(text) { return shell.toast.visible && shell.toast.message === text }
    // Every loaded thread is checked, and none is open.
    function choose() {
        test.loaded = listed()
        shell.checks.checkAll()
        view.currentIndex = -1
    }
    function chosen() { return threads.checkedCount === test.loaded.length && shell.currentThread < 0 }

    TestEvent { id: events }
    RailedShell {
        id: workspace
        anchors.fill: parent
    }
    Connections {
        target: test.view
        function onCountChanged() {
            if (test.view.count === 0) test.check(test.pane.emptyState === null, "the Inbox looks empty with " + test.threads.threadCount + " threads")
        }
    }

    StepDriver {
        id: driver
        timeout: 8000
        steps: [
            { what: "a long Inbox", until: () => shell.nav.accounts.length === 3 && threads.threadCount > 100 && view.count >= 50 && shell.localRead && shell.thread !== null, then: () => {
                test.total = threads.threadCount
                choose()
            } },
            { what: "all loaded threads of three accounts, and none is open", until: () => chosen() && shell.actionBar.opened, then: () => {
                check(shell.actionBar.moveBlocked === "Pick threads from one account to move them.", "Move is off: " + shell.actionBar.moveBlocked)
                shell.compose.notify("Hyperbox could not do an older action.")
                key(Qt.Key_E)
            } },
            { what: "E archives them, and older mail takes their place",
              until: () => said(`Archived ${test.loaded.length} threads`) && gone(test.loaded) && view.count >= 50, then: () => {
                check(threads.threadCount === test.total - test.loaded.length, `${test.total} - ${test.loaded.length} is not ${threads.threadCount}`)
                check(threads.checkedCount === 0 && !shell.selecting, "the selection ends")
                check(shell.toast.action === "Undo" && shell.compose.waitingToast === null, "one toast with Undo")
                key(Qt.Key_Z)
            } },
            { what: "one Undo brings all back", until: () => threads.threadCount === test.total && !gone([test.loaded[0]]) && threads.rowOf(test.loaded[test.loaded.length - 1]) >= 0, then: () => {
                key(Qt.Key_Z)
                choose()
            } },
            { what: "chosen again", until: () => chosen(), then: () => key(Qt.Key_Delete) },
            { what: "Delete", until: () => said(`Moved ${test.loaded.length} threads to Trash`) && gone(test.loaded) && view.count >= 50, then: () => {
                check(threads.threadCount === test.total - test.loaded.length, "a second Z did nothing")
                // The threads left the list before the selection's action runs.
                shell.removeTogether(test.loaded.map(id => ({ id })), "delete")
                check(shell.removal === null && threads.checkedCount === 0, "an action on rows that are gone ends at once")
                shell.toast.actionClicked()
            } },
            { what: "Undo of the delete", until: () => threads.threadCount === test.total && threads.rowOf(test.loaded[0]) >= 0, then: () => {
                test.loaded = [threads.threadId(0), threads.threadId(1)]
                for (const i of [0, 1]) threads.toggleChecked(i)
                view.currentIndex = -1
            } },
            { what: "two threads", until: () => chosen(), then: () => key(Qt.Key_S) },
            { what: "S stars them", until: () => said("Starred 2 threads") || said("Unstarred 2 threads"), then: () => {
                check(chosen(), "the selection stays")
                key(Qt.Key_U)
            } },
            { what: "U marks them", until: () => said("Marked 2 threads as unread") || said("Marked 2 threads as read"), then: () => key(Qt.Key_V) },
            { what: "V opens Move, or says why it is off", until: () => shell.readerActions.picker.visible || shell.actionBar.moveReasonShown, then: () => {
                shell.readerActions.dismiss()
                threads.clearChecked()
                shell.toast.dismiss()
            } },
            { what: "the end", until: () => !shell.toast.visible && threads.checkedCount === 0 },
        ]
    }
}
