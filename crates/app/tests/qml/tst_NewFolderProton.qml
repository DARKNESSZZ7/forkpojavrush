// env: HYPERBOX_DEMO_STATE=proton
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. An account that takes new folders only in its folder "Folders", and
// whose mail can get labels: a new folder goes there from the dialog and from "Move to folder…", and
// "Add to folder…", which gives labels, creates none. "Move folder" offers only the places in it.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell
    readonly property var creation: shell.folderCreation
    readonly property var dialog: creation.dialog
    readonly property var picker: shell.readerActions.picker
    readonly property var places: shell.folderMoving.picker
    readonly property var proton: shell.nav.accounts.find(a => a.name === "Proton") ?? null
    property int from: 0

    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }
    function row(name) { return proton?.rows.find(r => r.label === name) ?? null }
    function inFolders(name) { return row(name)?.parent === String(row("Folders").id) }
    function all(item, match, out = []) {
        if (!item || !item.visible) return out
        if (match(item)) out.push(item)
        for (const child of item.children) all(child, match, out)
        return out
    }
    function field() { return all(dialog.contentItem, c => c.objectName === "newFolderName")[0] }
    function key(code) { events.keyClick(code, Qt.NoModifier, -1) }
    function type(text) { for (const letter of text) events.keyClickChar(letter, Qt.NoModifier, -1) }

    TestEvent { id: events }
    RailedShell {
        id: workspace
        anchors.fill: parent
        Component.onCompleted: shell.sidebarExpanded = true
    }

    StepDriver {
        id: driver
        timeout: 5000
        steps: [
            { what: "the demo", until: () => proton !== null && row("Receipts") !== null, then: () => shell.go(proton.id, "inbox") },
            { what: "the Inbox", until: () => shell.scope === proton.id && shell.threads.threadCount > 2 && !shell.threads.folderLoading, then: () => {
                for (const name of ["Labels", "Legal", "Inbox"]) check(!creation.takes(row(name)), "no new folder in " + name)
                for (const name of ["Folders", "Receipts"]) check(creation.takes(row(name)), "a new folder in " + name)
                creation.open(proton.id)
            } },
            { what: "the dialog of the account", until: () => dialog?.opened && field().input.activeFocus, then: () => {
                type("receipts")
                is(field().error, "“Receipts” exists already. Choose another name.", "a name in Folders")
                field().input.selectAll()
                type("Taxes")
                key(Qt.Key_Return)
            } },
            { what: "the new folder", until: () => !dialog.visible && row("Taxes") !== null, then: () => {
                check(inFolders("Taxes"), "it is in Folders")
                shell.listPane.currentIndex = 0
                shell.listPane.forceActiveFocus()
                from = shell.threads.threadCount
                shell.readerActions.runCurrent("add")
            } },
            { what: "Add to folder…", until: () => picker.opened && picker.items.length > 0, then: () => {
                check(picker.adding, "it adds")
                type("Zeta")
                is(picker.items.length, 0, "no row that creates a folder")
                key(Qt.Key_Escape)
            } },
            { what: "closed", until: () => !picker.visible, then: () => shell.readerActions.runCurrent("move") },
            { what: "Move to folder…", until: () => picker.opened && !picker.adding && picker.items.length > 0, then: () => {
                type("Zeta")
                is(picker.items.map(item => item.label).join(), "Create “Zeta”", "the only row")
                key(Qt.Key_Return)
            } },
            { what: "the move", until: () => !picker.visible && shell.threads.threadCount === from - 1 && row("Zeta") !== null, then: () => {
                check(inFolders("Zeta"), "it is in Folders")
                const can = name => row(name).menu.some(c => c.id === "move")
                check(can("Receipts"), "a folder moves")
                check(!can("Legal"), "a label does not")
                check(!can("Folders"), "nor the folder of the server")
                shell.folderMoving.choose(proton.id, row("Receipts"))
            } },
            { what: "Move folder…", until: () => places?.opened && places.items.length > 0, then: () => {
                const offered = places.items.map(item => item.label)
                is(offered[0], "Folders", "its top level")
                is(offered.filter(label => label.startsWith("Top level")).length, 0, "no other top level")
                check(places.items[0].current, "the folder is there")
                check(offered.includes("Clients"), "a folder")
                check(!offered.includes("Legal"), "no label")
                type("clients")
                key(Qt.Key_Return)
            } },
            { what: "the new place", until: () => !places.visible && row("Receipts")?.parent === String(row("Clients").id), then: () => {} }
        ]
    }
}
