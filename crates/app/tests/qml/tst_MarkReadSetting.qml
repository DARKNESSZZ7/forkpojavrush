import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Settings › General › Mark as read. Manually: a thread stays
// unread after a click, a reply and in a window of its own, until U marks it as read. A delay: the
// thread is read only after it has shown for that long. When opened, the default: a thread passed
// with J or K before 0.3 s stays unread, and one that stays open is read.
Item {
    id: test
    readonly property bool busy: driver.busy
    // The read delays pass: longer than the 15 s the host gives a test.
    readonly property int timeout: 30000
    readonly property var view: shell.listPane.listView
    readonly property var windows: shell.readerWindows
    width: 1280
    height: 800
    property real first: -1
    property real second: -1
    property real clickedAt: 0
    property real shownAt: 0
    property real readAt: 0
    property var win: null

    TestEvent { id: input }
    AppShell { id: shell; anchors.fill: parent; markRead: "manual" }
    // The moments themselves: a step sees them only once the layout settles.
    Connections {
        target: shell
        function onThreadShownChanged() { if (shell.threadShown === test.second) test.shownAt = Date.now() }
    }
    Connections {
        target: shell.threads
        function onUnreadCountChanged() { test.readAt = Date.now() }
    }

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function row(thread) { return view.itemAtIndex(shell.threads.rowOf(thread)) }
    function click(item) { input.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1) }
    function key(value) { input.keyClick(value, Qt.NoModifier, -1) }
    function unread(thread) { return row(thread)?.unread }
    function shows(thread) { return shell.currentThread === thread && shell.threadShown === thread && shell.thread !== null }

    StepDriver {
        id: driver
        windows: test.windows
        timeout: 4000
        steps: [
            { what: "the newest thread opens", until: () => shell.thread !== null && view.count > 3, then: () => {
                first = shell.threads.threadId(0)
                second = shell.threads.threadId(1)
                MailService.setUnread(first, true)
                MailService.setUnread(second, true)
            } },
            { what: "two unread threads", until: () => unread(first) === true && unread(second) === true, then: () => click(row(second)) },
            { what: "the clicked thread shows", until: () => shows(second) },
            { what: "it shows for a while", until: () => driver.waited > 1000, then: () => {
                check(unread(second) === true, "manually: a click leaves the thread unread")
                view.forceActiveFocus()
                key(Qt.Key_R)
            } },
            { what: "a reply is open", until: () => shell.compose.replying },
            { what: "it stays open for a while", until: () => driver.waited > 1000, then: () => {
                check(unread(second) === true, "manually: a reply leaves the thread unread")
                shell.compose.closeReply()
            } },
            { what: "the reply closes", until: () => !shell.compose.replying, then: () => shell.openThreadWindow(second) },
            { what: "its window shows it", until: () => (win = test.windows[0] ?? null)?.pane?.thread && win.visible },
            { what: "the window stays open for a while", until: () => driver.waited > 1000, then: () => {
                check(unread(second) === true, "manually: a window leaves the thread unread")
                win.close()
            } },
            { what: "the window closes", until: () => test.windows.length === 0, then: () => test.Window.window.requestActivate() },
            { what: "the main window is active", until: () => test.Window.active, then: () => {
                view.forceActiveFocus()
                key(Qt.Key_U)
            } },
            { what: "U marks it as read", until: () => unread(second) === false, then: () => {
                shell.markRead = "2"
                clickedAt = Date.now()
                click(row(first))
            } },
            { what: "the other thread shows", until: () => shows(first) },
            { what: "a part of the delay passes", until: () => Date.now() - clickedAt > 1200, then: () =>
                check(unread(first) === true, "after 2 seconds: the thread is unread before that") },
            { what: "it is read after the delay", until: () => unread(first) === false, then: () => {
                check(Date.now() - clickedAt >= 1950, "read after 2 seconds, got " + (Date.now() - clickedAt) + " ms")
                shell.markRead = "open"
                MailService.setUnread(first, true)
                MailService.setUnread(second, true)
            } },
            { what: "both threads are unread again", until: () => unread(first) === true && unread(second) === true, then: () => {
                view.forceActiveFocus()
                // Three presses in one go: K passes the first thread.
                key(Qt.Key_J)
                key(Qt.Key_K)
                key(Qt.Key_J)
            } },
            { what: "J opens the other thread", until: () => shows(second) },
            { what: "it is read soon after it opens", until: () => unread(second) === false, then: () => {
                // Qt's timers can fire 5% early, and the thread can show a little after its timer starts.
                check(test.readAt - test.shownAt >= 250, "when opened: read after 0.3 s, got " + (test.readAt - test.shownAt) + " ms")
                check(unread(first) === true, "when opened: a thread passed with the keys stays unread")
            } }
        ]
    }
}
