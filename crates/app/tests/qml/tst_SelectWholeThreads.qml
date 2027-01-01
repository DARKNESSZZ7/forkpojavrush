// env: HYPERBOX_DEMO_COPIES=8
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A person selects all mail of a list that is longer than one page and
// whose mail is all on this computer: then the offer, the bar and the reader count threads, and
// Archive takes also the threads that are not loaded, with one Undo.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property int timeout: 40000
    readonly property var shell: workspace.shell
    readonly property var threads: shell.threads
    readonly property var list: shell.listPane
    readonly property var whole: shell.wholeSelection
    property int total: 0
    property int loaded: 0
    property real out: -1

    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }
    function key(code, modifiers = Qt.NoModifier) { events.keyClick(code, modifiers, -1) }

    TestEvent { id: events }
    RailedShell { id: workspace; anchors.fill: parent }

    StepDriver {
        id: driver
        timeout: 9000
        steps: [
            { what: "the demo has every thread on this computer", until: () => test.Window.active && list.listView.count >= 50 && threads.threadCount > 100,
              then: () => {
                  list.listView.forceActiveFocus()
                  key(Qt.Key_A, Qt.ControlModifier)
              } },
            { what: "the offer with its number", until: () => whole.offered, then: () => {
                total = threads.threadCount
                loaded = list.listView.count
                check(total > loaded, "more than the loaded rows")
                is(whole.link, "Select all in Unified Inbox", "no number before the list of the server has its end")
                whole.known = total
                is(whole.link, "Select all " + total + " in Unified Inbox", "the link")
                check(shell.selectionDetail(shell.selection).endsWith("\nThe server has " + (total - loaded) + " more."), "the reader: " + shell.selectionDetail(shell.selection))
                whole.follow()
            } },
            { what: "all threads", until: () => whole.whole !== null, then: () => {
                is(threads.checkedCount, total, "the count")
                is(whole.line, "All " + total + " threads in Unified Inbox are selected.", "the line")
                check(!whole.emails, "threads, not emails")
                out = threads.threadId(3)
                threads.toggleChecked(3)
                is(threads.checkedCount, total - 1, "one less")
                key(Qt.Key_E)
            } },
            { what: "only the unchecked one is left", until: () => shell.toast.visible && threads.threadCount === 1 && threads.rowOf(out) === 0, then: () => {
                check(/^Archived \d+ emails$/.test(shell.toast.message), "the toast: " + shell.toast.message)
                list.listView.forceActiveFocus()
                key(Qt.Key_Z)
            } },
            { what: "one Undo brings all back", until: () => threads.threadCount === total, then: () => shell.toast.dismiss() },
            { what: "the toast is gone", until: () => !shell.toast.visible }
        ]
    }
}
