// env: HYPERBOX_DEMO_STATE=proton
// env: QSG_USE_SIMPLE_ANIMATION_DRIVER=1
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. An account whose mail is in one folder and can have labels: a label
// comes and goes with Undo, the folder has no remove button, a move offers no label, and Archive and
// Delete in the list of a label change the folder of the mail.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell
    readonly property var view: shell.listPane.listView
    readonly property var actions: shell.readerActions

    readonly property var accounts: JSON.parse(boxes.json).accounts
    readonly property var proton: accounts.find(a => a.name === "Proton")
    readonly property real legal: idOf(proton, "Labels/Legal")
    // A thread in the Inbox with three labels.
    property real mail: -1

    function idOf(account, remoteId) { return account?.rows.find(r => r.remoteId === remoteId)?.id ?? -1 }
    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function same(got, wanted, what) { check(JSON.stringify(got) === JSON.stringify(wanted), `${what}: ${JSON.stringify(got)}, not ${JSON.stringify(wanted)}`) }
    function every(item, match, acc = []) {
        if (!item || !item.visible || !item.enabled) return acc
        if (match(item)) acc.push(item)
        for (const child of item.children) every(child, match, acc)
        return acc
    }
    function click(item, button = Qt.LeftButton) {
        check(!!item, "a control to click")
        if (item) events.mouseClick(item, item.width / 2, item.height / 2, button, Qt.NoModifier, -1)
    }
    function key(k) {
        view.forceActiveFocus()
        events.keyClick(k, Qt.NoModifier, -1)
    }
    function row(thread) { return every(view, c => c.model?.threadId === thread && c.subject !== undefined)[0] ?? null }
    function item(id) {
        if (!actions.menu.visible) return null
        for (let i = 0; i < actions.menu.count; i++)
            if (actions.menu.itemAt(i).entry?.id === id) return actions.menu.itemAt(i)
        return null
    }
    function openFolder(account, id) {
        const row = account.rows.find(r => r.id === id)
        shell.go(account.id, row.key, row)
    }
    function listed() { return Array.from({ length: shell.threads.threadCount }, (_, i) => shell.threads.threadId(i)) }
    function settled(id) { return shell.folderId === id && !shell.threads.folderLoading && shell.localRead }
    function current(thread) { return shell.currentThread === thread && shell.threadShown === thread && shell.thread !== null }
    function named(name) { return every(shell, c => c.objectName === name) }
    function places() { return shell.thread?.folders.map(f => f.path.join("/")) ?? [] }
    function has(...list) { return JSON.stringify(places()) === JSON.stringify(list) }
    function remover(name) { return named("removeFolder").find(b => b.folder.name === name) ?? null }
    function picking(adding) { return actions.picker.visible && actions.picker.adding === adding && actions.picker.items.length > 0 }
    function offers() { return actions.picker.items.map(i => i.label) }
    function pick(name) {
        for (const c of name) events.keyClickChar(c, Qt.NoModifier, -1)
        events.keyClick(Qt.Key_Return, Qt.NoModifier, -1)
    }
    function said(text) { return !actions.picker.visible && !actions.menu.visible && shell.toast.visible && shell.toast.message === text }
    function pressZ() {
        check(shell.toast.action === "Undo" && shell.toast.kbd !== "", "the toast offers Undo with its key: " + shell.toast.message)
        key(Qt.Key_Z)
    }

    TestEvent { id: events }
    Mailboxes { id: boxes }
    QtObject { id: fakeWindow; signal closing(var event); function close() {} }
    RailedShell {
        id: workspace
        anchors.fill: parent
        Component.onCompleted: {
            shell.sidebarExpanded = true
            shell.openAccounts = {}
            shell.compose.window = fakeWindow
        }
    }

    StepDriver {
        id: driver
        timeout: 4000
        steps: [
            { what: "three accounts", until: () => test.proton !== undefined && shell.threads.threadCount > 0, then: () => shell.go(test.proton.id, "inbox") },
            { what: "the Inbox", until: () => shell.scope === test.proton.id && shell.localRead && test.listed().some(t => test.row(t)?.subject === "Re: Hyperbox name"), then: () => {
                test.mail = test.listed().find(t => test.row(t)?.subject === "Re: Hyperbox name")
                test.click(test.row(test.mail))
            } },

            // The chips: only a label can go.
            { what: "its folder and its labels", until: () => test.current(test.mail) && test.has("Inbox", "Labels/Launch", "Labels/Legal", "Labels/Team") && test.remover("Legal") !== null, then: () => {
                check(test.named("folderChip").some(c => c.record.name === "Inbox") && test.remover("Inbox") === null, "the folder has no remove button")
                test.click(test.remover("Legal"))
            } },
            { what: "the label is off", until: () => test.said("Removed 1 thread from Legal") && test.has("Inbox", "Labels/Launch", "Labels/Team"), then: () => {
                check(shell.threads.rowOf(test.mail) >= 0, "the mail is still in the Inbox")
                test.pressZ()
            } },
            { what: "Undo", until: () => test.has("Inbox", "Labels/Launch", "Labels/Legal", "Labels/Team"), then: () => test.click(test.row(test.mail), Qt.RightButton) },

            // One more label.
            { what: "the menu", until: () => test.item("add") !== null, then: () => test.click(test.item("add")) },
            { what: "Add to", until: () => test.picking(true), then: () => {
                same(test.offers(), ["Invoices", "Launch", "Legal", "Team", "Travel"], "only labels")
                same(actions.picker.items.filter(i => i.current).map(i => i.label), ["Launch", "Legal", "Team"], "the ones that it has")
                test.pick("invoices")
            } },
            { what: "it has the label", until: () => test.said("Added 1 thread to Invoices") && test.has("Inbox", "Labels/Invoices", "Labels/Launch", "Labels/Legal", "Labels/Team"), then: () => {
                check(shell.threads.rowOf(test.mail) >= 0, "the mail is still in the Inbox")
                test.pressZ()
            } },
            { what: "Undo takes only that one off", until: () => test.has("Inbox", "Labels/Launch", "Labels/Legal", "Labels/Team"), then: () => test.click(test.row(test.mail), Qt.RightButton) },

            // A move: no label, and the labels stay.
            { what: "the menu again", until: () => test.item("move") !== null, then: () => test.click(test.item("move")) },
            { what: "Move to", until: () => test.picking(false), then: () => {
                same(test.offers().filter(l => ["Invoices", "Launch", "Legal", "Team", "Travel", "Labels"].includes(l)), [], "no label")
                check(test.offers().includes("Clients"), "the folders: " + test.offers())
                test.pick("receipts")
            } },
            { what: "it is in Receipts", until: () => test.said("Moved to Receipts") && shell.threads.rowOf(test.mail) < 0, then: () => test.pressZ() },
            { what: "Undo of the move", until: () => shell.threads.rowOf(test.mail) >= 0, then: () => { shell.toast.dismiss(); test.openFolder(test.proton, test.legal) } },

            // The list of a label.
            { what: "the list of Legal", until: () => test.settled(test.legal) && test.row(test.mail) !== null, then: () => test.click(test.row(test.mail), Qt.RightButton) },
            { what: "its menu", until: () => test.item("archive") !== null, then: () => test.click(test.item("archive")) },
            { what: "it is in the Archive, with its labels", until: () => shell.threads.rowOf(test.mail) >= 0 && test.current(test.mail) && test.has("Archive", "Labels/Launch", "Labels/Legal", "Labels/Team"), then: () => test.pressZ() },
            { what: "Undo of the archive", until: () => test.has("Inbox", "Labels/Launch", "Labels/Legal", "Labels/Team"), then: () => test.click(test.row(test.mail), Qt.RightButton) },
            { what: "the menu in Legal", until: () => test.item("delete") !== null, then: () => test.click(test.item("delete")) },
            { what: "it left the list", until: () => shell.toast.visible && shell.threads.rowOf(test.mail) < 0, then: () => test.pressZ() },
            { what: "Undo of the delete", until: () => shell.threads.rowOf(test.mail) >= 0, then: () => test.click(test.row(test.mail)) },
            { what: "all its labels are back", until: () => test.current(test.mail) && test.has("Inbox", "Labels/Launch", "Labels/Legal", "Labels/Team") }
        ]
    }
}
