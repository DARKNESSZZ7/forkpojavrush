// env: HYPERBOX_DEMO_CODE=1
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A new sign-in mail shows its code in the inbox: a click on it puts
// the code on the clipboard and leaves the thread closed, the thread's menu copies it too, and the
// setting takes it out of the list and the menu.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property var threads: shell.threads
    readonly property var menu: find(shell, i => i.menusOpen !== undefined && i.pdfDialog !== undefined).menu
    property int before: -1

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    TestEvent { id: events }
    function find(item, wanted) {
        if (!item) return null
        for (const child of item.children) {
            if (wanted(child)) return child
            const hit = find(child, wanted)
            if (hit) return hit
        }
        return null
    }
    function pill() { return find(shell, i => i.objectName === "rowCode" && i.visible) }
    function row() { return find(shell, i => i.codeClicked !== undefined && i.from === "Codeyard" && i.visible) }
    function choice(text) {
        for (let i = 0; i < menu.count; i++) if (menu.itemAt(i).text === text) return menu.itemAt(i)
        return null
    }
    function click(item, button) {
        check(!!item, "a control to click at step " + driver.step)
        if (item) events.mouseClick(item, item.width / 2, item.height / 2, button ?? Qt.LeftButton, Qt.NoModifier, -1)
    }
    // Reads the clipboard back, then takes the code off it.
    TextEdit { id: pasted; visible: false }
    function takeCopied() {
        pasted.clear()
        pasted.paste()
        const text = pasted.text
        pasted.text = "nothing"
        pasted.selectAll()
        pasted.copy()
        return text
    }

    Item {
        width: 1280
        height: 800
        AppShell { id: shell; anchors.fill: parent }
    }

    StepDriver {
        id: driver
        timeout: 15000
        steps: [
            { what: "the code shows in the inbox", until: () => test.pill() !== null && shell.currentThread >= 0, then: () => {
                check(test.pill().code === "482913", "the code of the mail: " + test.pill().code)
                // Another thread is open, so an opened one would show.
                const other = test.find(shell, i => i.codeClicked !== undefined && i.code === "" && i.visible && i.index > 2)
                test.click(other)
            } },
            { what: "another thread is open", until: () => !test.row().highlighted, then: () => {
                test.before = shell.currentThread
                test.takeCopied()
                test.click(test.pill())
                const copied = test.takeCopied()
                check(copied === "482913", "a click copies the code: " + copied)
                check(shell.currentThread === test.before && !test.row().highlighted, "the thread stays closed")
                test.click(test.row(), Qt.RightButton)
            } },
            { what: "the menu opens", until: () => test.menu.opened, then: () => {
                check(test.menu.itemAt(0).text === "Copy code", "Copy code is first: " + test.menu.itemAt(0).text)
                test.click(test.choice("Copy code"))
            } },
            { what: "the menu copies", until: () => !test.menu.visible, then: () => {
                const copied = test.takeCopied()
                check(copied === "482913", "the menu copies the code: " + copied)
                check(shell.currentThread === test.before, "the thread stays closed")
                shell.signInCodes = false
            } },
            { what: "the setting takes the code out of the list", until: () => test.pill() === null, then: () => {
                check(test.row().subject === "Your Codeyard sign-in code", "the row stays")
                test.click(test.row(), Qt.RightButton)
            } },
            { what: "the menu opens again", until: () => test.menu.opened, then: () => {
                check(test.choice("Copy code") === null && test.choice("Archive") !== null, "no Copy code in the menu")
                test.menu.close()
                shell.signInCodes = true
            } },
            { what: "the setting brings it back", until: () => test.pill() !== null && !test.menu.visible },
        ]
    }
}
