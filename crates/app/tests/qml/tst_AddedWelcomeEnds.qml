import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. After an account is added, the reader says "… is ready"
// until a thread opens (artboard ImapDone). Once a thread has opened, no thread later (Inbox
// Zero, a thread archived) shows the normal empty reader, not the welcome again.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property var shell: main.contentItem.children[0].children.find(c => c.item?.compose)?.item ?? null

    Main { id: main }

    function check(ok, message) {
        if (!ok) console.error("FAIL: " + message)
    }

    StepDriver {
        id: driver
        windows: [main]
        timeout: 3000
        steps: [
            { what: "the demo inbox shows", until: () => main.visible && shell && shell.threads.threadCount > 0,
              then: () => {
                  Theme.motionScale = 0
                  main.added = "Gmail"
                  shell.listPane.currentIndex = -1
              } },
            { what: "the welcome shows with no thread", until: () => shell.thread === null && shell.pickPane.visible,
              then: () => {
                  check(shell.showAdded, "the welcome is the added account's")
                  shell.listPane.currentIndex = 0
              } },
            { what: "a thread opens", until: () => shell.thread !== null,
              then: () => {
                  check(main.added === "", "the welcome ends when a thread opens")
                  shell.listPane.currentIndex = -1
              } },
            { what: "no thread again", until: () => shell.thread === null,
              then: () => {
                  check(!shell.showAdded, "no \"Gmail is ready\" after a thread was read")
                  check(!shell.pickPane.visible, "the reader is the normal empty one")
                  shell.compose.toast.close()
              } }
        ]
    }
}
