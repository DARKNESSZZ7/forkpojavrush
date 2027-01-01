import QtQuick
import QtQuick.Templates as T
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A person hides a folder and shows it again in the app, with the
// demo's provider: from the menu in the panel, its toast with Undo and the command center. The open
// folder stays, the folders inside go with it, the hidden ones are the same after a restart, and the
// move picker has them only for a typed name. tst_SidebarHidden.qml has the panel itself.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    function folderRow(name) { return work?.rows.find(r => r.label === name) ?? null }
    readonly property var picker: workspace.item?.shell?.readerActions.picker ?? null
    readonly property var center: workspace.item?.commandPalette ?? null

    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }
    function all(item, match, out = []) {
        if (!item || !item.visible) return out
        if (match(item)) out.push(item)
        for (const child of item.children) all(child, match, out)
        return out
    }
    // The panel over the list is in a popup, the others are in the shell.
    function tree() {
        const places = [shell, ...Window.window.contentItem.children.filter(c => c !== test)]
        for (const place of places) {
            const found = all(place, item => item.places !== undefined && item.lines !== undefined)[0]
            if (found) return found
        }
        return null
    }
    function lines() {
        return all(tree(), item => item.line !== undefined && item.turn !== undefined && item.parent.run >= 0)
            .sort((a, b) => a.parent.y - b.parent.y)
    }
    function names() { return lines().filter(item => item.modelData?.folder).map(item => (item.lead.length ? item.lead.join("/") + "/" : "") + item.text).join(" ") }
    function row(text) { return lines().find(item => item.text === text) ?? null }
    function current() { return lines().find(item => item.current)?.text ?? "" }
    function focused() { return lines().find(item => item.activeFocus)?.text ?? "" }
    function calm() { return shell !== null && tree() !== null && !tree().stale && tree().moving === null }
    // On the icon: the arrow of a narrow window is wide.
    function tap(text) { events.mouseClick(row(text), 18, 15, Qt.LeftButton, Qt.NoModifier, -1) }
    function arrow(text) {
        const hit = all(row(text), item => item.objectName === "sidebarArrow")[0]
        events.mouseClick(hit, hit.width / 2, 15, Qt.LeftButton, Qt.NoModifier, -1)
    }
    function key(code, modifiers = Qt.NoModifier) { events.keyClick(code, modifiers, -1) }
    function type(text) { for (const letter of text) events.keyClickChar(letter, Qt.NoModifier, -1) }
    function goFolders() { key(Qt.Key_G); key(Qt.Key_F) }
    function listed(text) { return shell.mailboxTitle === text && !shell.threads.folderLoading }
    function rightClick(text) { events.mouseClick(row(text), 60, 15, Qt.RightButton, Qt.NoModifier, -1) }
    function click(item) { events.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1) }
    function items() { return all(test.T.Overlay.overlay, item => item.triggered !== undefined && item.checkable !== undefined) }
    function toast(text) { return shell.toast.visible && shell.toast.message === text }
    function press(action) { click(all(shell.toast.contentItem, c => c.text === action)[0]) }
    function offered() { return picker.items.map(item => item.path.join("/") + (item.side ? " " + item.side : "")) }

    TestEvent { id: events }
    Loader {
        id: workspace
        anchors.fill: parent
        sourceComponent: RailedShell { Component.onCompleted: shell.sidebarExpanded = true }
    }

    StepDriver {
        id: driver
        windows: shell?.readerWindows ?? []
        timeout: 4000
        steps: [
            { what: "the demo", until: () => work !== null && folderRow("Signed") !== null, then: () => {
                shell.setBranches(work.id, Object.keys(shell.openFolders[work.id]), false)
                shell.openAccounts = {}
                shell.goAccount(shell.nav.accounts.indexOf(work))
            } },
            { what: "Work, with no hidden folder", until: () => calm() && names() === "Clients Invoices Projects Travel", then: () => {
                is(row("Show 2 hidden folders"), null, "no line")
                tap("Invoices")
            } },
            { what: "the open folder", until: () => listed("Invoices"), then: () => rightClick("Invoices") },
            { what: "its menu", until: () => items().length > 0, then: () => {
                is(items().map(item => item.text).join(), "Mark all as read,New folder inside…,Rename,Move folder…,Hide folder,Delete folder", "the menu")
                click(items()[4])
            } },
            { what: "it is hidden, and its mail stays on screen", until: () => toast("Invoices is hidden. Other mail apps can hide it too.") && calm() && row("Show 2 hidden folders") !== null, then: () => {
                is(names(), "Clients Projects Travel Invoices", "its own row under the line")
                is(current(), "Invoices", "the open folder")
                is(shell.mailboxTitle, "Invoices", "the list")
                is(shell.toast.action, "Undo", "the toast")
                shell.focusFolders()
                is(focused(), "Invoices", "the focus in the panel")
                key(Qt.Key_Z)
            } },
            { what: "Undo", until: () => calm() && names() === "Clients Invoices 2026 Projects Travel", then: () => {
                is(row("Show 2 hidden folders"), null, "no line")
                tap("Travel")
            } },

            // A folder with folders inside.
            { what: "Travel", until: () => listed("Travel"), then: () => rightClick("Clients") },
            { what: "the menu of Clients", until: () => items().length > 0, then: () => click(items().find(item => item.text === "Hide folder")) },
            { what: "all inside it goes too", until: () => calm() && names() === "Invoices 2026 Projects Travel" && toast("Clients is hidden. Other mail apps can hide it too."), then: () => {
                const count = work.rows.filter(r => r.hidden).length
                check(count > 3, "the folders inside are hidden")
                is(shell.toast.visible, true, "one toast")
                tap("Show " + count + " hidden folders")
            } },
            { what: "the block", until: () => calm() && row("Signed") !== null, then: () => {
                shell.toast.dismiss()
                workspace.active = false
            } },
            { what: "the app is closed", until: () => shell === null, then: () => { workspace.active = true } },
            { what: "after a restart", until: () => work !== null, then: () => shell.goAccount(shell.nav.accounts.indexOf(work)) },
            { what: "the same folders are hidden, and the block is open", until: () => calm() && names().startsWith("Invoices 2026 Projects Travel Clients"), then: () => {
                check(row("Signed") !== null, "the folders in the block")
                // The palette finds a hidden folder and opens it, and has its command.
                shell.setBranches(work.id, ["hidden"], false)
                shell.listPane.listView.forceActiveFocus()
                key(Qt.Key_K, Qt.ControlModifier)
            } },
            { what: "the palette", until: () => center.visible, then: () => type("signed") },
            { what: "finds a hidden folder", until: () => center.items.some(i => i.label.includes("Signed")), then: () => key(Qt.Key_Return) },
            { what: "and the block opens for it", until: () => calm() && listed("Signed") && current() === "Signed" && !center.visible, then: () => {
                is(shell.openFolders[work.id].hidden, true, "the block")
                key(Qt.Key_K, Qt.ControlModifier)
            } },
            { what: "the palette again", until: () => center.visible, then: () => type("show folder") },
            { what: "has the command of the open folder", until: () => center.items.some(i => i.label === "Show folder"), then: () => key(Qt.Key_Return) },
            { what: "Signed shows, and the folders around it", until: () => calm() && toast("Signed is back in the list") && current() === "Signed" && !folderRow("Clients").hidden, then: () => {
                check(names().startsWith("Clients North"), "Clients is back with its branch open: " + names())
                check(shell.openFolders[work.id][folderRow("North").id], "North is open")
                press("Undo")
            } },
            { what: "Undo hides the same ones", until: () => calm() && folderRow("Clients").hidden && folderRow("Signed").hidden, then: () => {
                is(current(), "Signed", "the open folder stays")
                tap("2026")
            } },

            // The move picker.
            { what: "a thread of Invoices/2026", until: () => listed("2026") && shell.threads.threadCount > 0, then: () => {
                shell.listPane.listView.currentIndex = 0
                shell.listPane.listView.forceActiveFocus()
                key(Qt.Key_V)
            } },
            { what: "the move picker", until: () => picker.visible && picker.view.groups.length > 0, then: () => {
                check(offered().includes("Travel"), "it has the folders: " + offered())
                check(!offered().some(name => name.startsWith("Clients")), "no hidden ones: " + offered())
                type("signed")
            } },
            { what: "a typed name", until: () => offered()[0]?.includes("Signed"), then: () => {
                check(offered()[0].endsWith("Signed Hidden"), "says that it is hidden: " + offered()[0])
                key(Qt.Key_Escape)
                key(Qt.Key_Escape)
            } },

            // The provider refuses. Its name and the folder's go in at once, so a "%1" in one is text.
            { what: "the picker is closed", until: () => !picker.visible, then: () => {
                shell.toast.dismiss()
                MailService.folderRefused(JSON.stringify({ account: work.id, folder: folderRow("Travel").id, name: "Travel", hidden: true, provider: "Fast%2mail" }))
            } },
            { what: "the toast says so", until: () => toast("Fast%2mail did not hide Travel"), then: () => {
                is(shell.toast.error, true, "an error")
                press("Try again")
            } },
            { what: "and hides it again", until: () => calm() && folderRow("Travel").hidden && !names().startsWith("Invoices 2026 Projects Travel"), then: () => {
                MailService.folderRefused(JSON.stringify({ account: work.id, folder: folderRow("Travel").id, name: "Travel", hidden: false, provider: "Gmail" }))
            } },
            { what: "a refused show", until: () => toast("Gmail did not show Travel") }
        ]
    }
}
