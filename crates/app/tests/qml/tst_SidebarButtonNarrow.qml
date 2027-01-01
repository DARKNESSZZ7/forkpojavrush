import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. In a narrow window the sidebar is the first page. The rail's sidebar
// button says "Collapse sidebar" there, and a click on it goes back to the list.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function control(item, text) {
        for (const c of item.children) {
            if (!c.visible) continue
            const found = c.text === text && c.clicked !== undefined ? c : control(c, text)
            if (found) return found
        }
        return null
    }
    TestEvent { id: events }
    RailedShell { id: workspace; width: 800; height: 800 }

    StepDriver {
        id: driver
        steps: [
            { what: "the list of a narrow window", until: () => shell.compact && shell.threads.threadCount > 3, then: () => {
                shell.showPage(1)
                check(!shell.panelShown, "the sidebar does not show beside the list")
                shell.toggleSidebar()
            } },
            { what: "the sidebar page", until: () => shell.page === 0 && workspace.rail.visible, then: () => {
                check(control(workspace.rail, "Expand sidebar") === null, "no button says Expand sidebar while the sidebar is open")
                const button = control(workspace.rail, "Collapse sidebar")
                check(button !== null, "the button says Collapse sidebar")
                if (button) events.mouseClick(button, button.width / 2, button.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
                else shell.toggleSidebar()
            } },
            { what: "the list again", until: () => shell.page === 1, then: () => check(!shell.panelShown, "the sidebar is closed") }
        ]
    }
}
