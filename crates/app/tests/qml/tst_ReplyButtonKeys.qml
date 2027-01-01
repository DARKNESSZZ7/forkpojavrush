import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. In a forward, Tab goes from To to a button of the reply (Cc).
// The letters typed there are no keys of the mail: E archived the thread and R answered it. macOS can
// leave buttons out of the Tab order, so the test gives the button the focus itself.
Item {
    id: test
    width: 1400
    height: 900
    readonly property bool busy: driver.busy
    readonly property var compose: shell.compose
    readonly property var reply: compose.replyEditor
    property real thread: -1
    property int count: 0

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    TestEvent { id: events }
    function key(k) { events.keyClick(k, Qt.NoModifier, -1) }
    function type(text) { for (const c of text) events.keyClickChar(c, Qt.NoModifier, -1) }

    function find(item, match) {
        if (match(item)) return item
        for (const child of item.children) {
            const hit = find(child, match)
            if (hit) return hit
        }
        return null
    }

    AppShell { id: shell; anchors.fill: parent }

    StepDriver {
        id: driver
        timeout: 5000
        steps: [
            { what: "a thread is open", until: () => shell.thread !== null && compose.message >= 0, then: () => {
                  test.thread = shell.currentThread
                  test.count = shell.listPane.listView.count
                  key(Qt.Key_F)
              } },
            { what: "F opens a forward with the cursor in To", until: () => compose.replying && reply.mode === "forward" && reply.recipientEditor.toInput.activeFocus,
              then: () => {
                  type("nour@example.net")
                  key(Qt.Key_Return)
                  find(reply.recipientEditor, i => i.objectName === "addCc").forceActiveFocus(Qt.TabFocusReason)
              } },
            { what: "the button has the focus", until: () => compose.replyFocused && !reply.recipientEditor.toInput.activeFocus && !reply.editor.activeFocus,
              then: () => { key(Qt.Key_E); key(Qt.Key_R) } },
            { what: "the letters had their time", until: () => driver.waited > 500, then: () => {
                  check(shell.currentThread === test.thread && shell.listPane.listView.count === test.count, "E on a button of the reply leaves the thread in the Inbox")
                  check(compose.replying && reply.mode === "forward", "R there leaves the forward, got " + reply.mode)
              } }
        ]
    }
}
