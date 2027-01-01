// env: QSG_USE_SIMPLE_ANIMATION_DRIVER=1
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. One more folder for a thread and for a selection, the folders in
// the head of the reader, and Undo. A thread that leaves the folder on screen stays in the reader.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell
    readonly property var view: shell.listPane.listView
    readonly property var actions: shell.readerActions

    readonly property var accounts: JSON.parse(boxes.json).accounts
    readonly property var gmail: accounts.find(a => a.name === "Gmail")
    readonly property var work: accounts.find(a => a.name === "Work")
    readonly property real travel: idOf(gmail, "Label_1")
    readonly property real legal: idOf(gmail, "Label_2")
    // The Inbox of Gmail at the start.
    property var all: []
    // A thread in the Inbox and in no other folder.
    readonly property real plain: all[1] ?? -1
    property var trips: []
    property var filed: []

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
    // With the keys: a second click at one place is not for the folder that moved there.
    function press(button) {
        check(!!button, "a button to press")
        button?.forceActiveFocus(Qt.TabFocusReason)
        events.keyClick(Qt.Key_Space, Qt.NoModifier, -1)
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
    function ids() { return Array.from({ length: actions.menu.count }, (_, i) => actions.menu.itemAt(i).entry?.id).filter(id => id) }
    function openFolder(account, id) {
        const row = account.rows.find(r => r.id === id)
        shell.go(account.id, row.key, row)
    }
    function listed() { return Array.from({ length: shell.threads.threadCount }, (_, i) => shell.threads.threadId(i)) }
    function only(threads) { return shell.threads.threadCount === threads.length && threads.every(t => shell.threads.rowOf(t) >= 0) }
    function settled(id) { return shell.folderId === id && !shell.threads.folderLoading && shell.localRead }
    function inbox(account) { return shell.scope === account.id && shell.mailbox === "inbox" && shell.folder === "" && shell.localRead && shell.threads.threadCount > 0 && shell.threads.threadCount < 16 }
    function current(thread) { return shell.currentThread === thread && shell.threadShown === thread && shell.thread !== null }
    function named(name) { return every(shell, c => c.objectName === name) }
    // The folders in the head of the reader.
    function chips() { return named("folderChip").map(c => c.record?.path.join(" › ")) }
    function has(list) { return JSON.stringify(chips()) === JSON.stringify(list) }
    function remover(name) { return named("removeFolder").find(b => b.folder.name === name) ?? null }
    function picking() { return actions.picker.visible && actions.picker.adding && actions.picker.items.length > 0 }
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
            { what: "the Unified Inbox with three accounts", until: () => shell.nav.accounts.length === 3 && shell.threads.threadCount === 16, then: () => {
                // The first thread of two accounts.
                const other = test.listed().find(t => test.row(t).account !== test.row(test.listed()[0]).account)
                shell.threads.toggleChecked(0)
                shell.threads.toggleChecked(shell.threads.rowOf(other))
            } },
            { what: "threads of two accounts", until: () => shell.threads.checkedCount === 2, then: () => test.click(test.row(test.listed()[0]), Qt.RightButton) },
            { what: "their menu", until: () => test.item("move") !== null, then: () => {
                check(test.item("add") === null, "no folder can take threads of two accounts")
                events.keyClick(Qt.Key_Escape, Qt.NoModifier, -1)
            } },
            { what: "the menu closed", until: () => !actions.menu.visible, then: () => { shell.threads.clearChecked(); shell.go(test.gmail.id, "inbox") } },

            // One thread, from its menu.
            { what: "Gmail's Inbox", until: () => test.inbox(test.gmail), then: () => {
                test.all = test.listed()
                test.click(test.row(test.plain), Qt.RightButton)
            } },
            { what: "the menu of a thread", until: () => test.item("add") !== null, then: () => {
                const list = test.ids()
                check(list.indexOf("add") === list.indexOf("move") + 1, "it is after Move: " + list)
                test.click(test.item("add"))
            } },
            { what: "Add to", until: () => test.picking(), then: () => {
                const items = actions.picker.items
                same(items.map(i => i.label), ["Inbox", "Legal", "Receipts", "Travel", "2026"], "the folders")
                same(items.filter(i => i.current).map(i => i.label), ["Inbox"], "the ones that have it")
                test.pick("legal")
            } },
            { what: "it is in Legal too", until: () => test.said("Added 1 thread to Legal"), then: () => {
                check(test.only(test.all), "it is still in the Inbox")
                same(shell.recentFolders.of(test.gmail.id)[0], test.legal, "Legal is on top of the recent folders")
                test.click(test.row(test.plain))
            } },
            { what: "the reader shows both folders", until: () => test.current(test.plain) && test.has(["Inbox", "Legal"]), then: () => test.pressZ() },
            { what: "Undo takes Legal off", until: () => test.has(["Inbox"]), then: () => {
                check(test.only(test.all), "the Inbox did not change")
                test.click(test.named("addFolder")[0])
            } },

            // The button of the reader, and a selection of which one thread is in the folder already.
            { what: "+ opens the picker", until: () => test.picking(), then: () => test.pick("legal") },
            { what: "Legal is in the reader", until: () => test.said("Added 1 thread to Legal") && test.has(["Inbox", "Legal"]), then: () => {
                shell.toast.dismiss()
                for (const t of test.all.slice(0, 3)) shell.threads.toggleChecked(shell.threads.rowOf(t))
            } },
            { what: "three threads", until: () => shell.threads.checkedCount === 3, then: () => test.click(test.row(test.all[0]), Qt.RightButton) },
            { what: "the menu of a selection", until: () => test.item("add") !== null, then: () => test.click(test.item("add")) },
            { what: "Add to for three", until: () => test.picking(), then: () => {
                same(actions.picker.items.filter(i => i.current).map(i => i.label), ["Inbox"], "only the folder that has all three")
                test.pick("legal")
            } },
            { what: "two of three changed", until: () => test.said("Added 2 threads to Legal"), then: () => {
                check(shell.threads.checkedCount === 3, "the selection stays")
                test.pressZ()
            } },
            { what: "Undo", until: () => !shell.toast.visible, then: () => { shell.threads.clearChecked(); test.openFolder(test.gmail, test.legal) } },
            { what: "the one that was there before stays", until: () => test.settled(test.legal) && test.only([test.plain]), then: () => {
                shell.toast.dismiss()
                test.click(test.row(test.plain))
            } },

            // Out of the open folder, with the button on its chip.
            { what: "it is open in Legal", until: () => test.current(test.plain) && test.has(["Inbox", "Legal"]), then: () => test.click(test.remover("Legal")) },
            { what: "the row leaves and the reader stays", until: () => test.said("Removed 1 thread from Legal") && test.only([]) && test.has(["Inbox"]), then: () => {
                check(test.current(test.plain), "the thread is still open")
                test.pressZ()
            } },
            { what: "Undo brings the row back", until: () => test.only([test.plain]) && test.has(["Inbox", "Legal"]) && shell.listPane.currentIndex === 0, then: () => {
                check(test.current(test.plain), "it is the current one")
                test.openFolder(test.gmail, test.travel)
            } },

            // The next thread after one that left.
            { what: "Travel", until: () => test.settled(test.travel) && shell.threads.threadCount === 3, then: () => {
                test.trips = test.listed()
                test.click(test.row(test.trips[1]))
            } },
            { what: "the second trip", until: () => test.current(test.trips[1]) && test.remover("Travel") !== null, then: () => test.press(test.remover("Travel")) },
            { what: "it left", until: () => test.said("Removed 1 thread from Travel") && shell.threads.threadCount === 2, then: () => {
                check(test.current(test.trips[1]), "and is open")
                shell.next()
            } },
            { what: "the next one is the one after it", until: () => test.current(test.trips[2]), then: () => test.pressZ() },
            { what: "Undo", until: () => test.only(test.trips), then: () => shell.go(test.gmail.id, "inbox") },

            // The Inbox: as an archive.
            { what: "the Inbox", until: () => test.inbox(test.gmail) && test.only(test.all) && test.current(shell.threads.threadId(shell.listPane.currentIndex)), then: () => {
                // Not a click: it would be a double click, at the place of the last one.
                shell.listPane.currentIndex = shell.threads.rowOf(test.plain)
            } },
            { what: "a thread of the Inbox", until: () => test.current(test.plain) && test.has(["Inbox", "Legal"]), then: () => test.press(test.remover("Inbox")) },
            { what: "it left the Inbox", until: () => test.said("Removed 1 thread from Inbox") && shell.threads.rowOf(test.plain) < 0 && test.has(["Legal"]), then: () => {
                check(test.current(test.plain), "and is open")
                check(test.remover("Legal").activeFocus, "the next button has the focus")
                events.keyClick(Qt.Key_Space, Qt.NoModifier, -1)
            } },
            { what: "and Legal", until: () => test.said("Removed 1 thread from Inbox and Legal") && test.has([]), then: () => {
                check(test.named("addFolder").length === 1, "+ stays")
                test.pressZ()
            } },
            { what: "one Undo brings both back", until: () => test.only(test.all) && test.has(["Inbox", "Legal"]), then: () => {
                shell.toast.dismiss()
                shell.openCommandPalette("sidebar")
            } },

            // The command palette, and a server that refuses.
            { what: "the palette", until: () => shell.commandCenter.commandPalette.opened, then: () => test.pick("add to folder") },
            { what: "it opens the picker", until: () => test.picking(), then: () => test.pick("receipts") },
            { what: "it is in Receipts", until: () => !shell.commandCenter.commandPalette.visible && test.said("Added 1 thread to Receipts") && test.has(["Inbox", "Legal", "Receipts"]), then: () => test.pressZ() },
            { what: "Undo", until: () => test.has(["Inbox", "Legal"]), then: () => {
                shell.toast.dismiss()
                MailService.filingRefused(JSON.stringify({ threads: [test.plain], account: test.gmail.id,
                    folder: test.idOf(test.gmail, "Label_3"), name: "Receipts", added: true, provider: "Gmail" }))
            } },
            { what: "it says who refused", until: () => test.said("Gmail did not add 1 thread to Receipts"), then: () => {
                check(shell.toast.action === "Try again" && shell.toast.error, "an error, with the next step: " + shell.toast.action)
                test.click(test.every(shell.toast.contentItem, c => c.text === "Try again")[0])
            } },
            { what: "Try again", until: () => test.said("Added 1 thread to Receipts"), then: () => test.pressZ() },
            { what: "and Undo", until: () => test.has(["Inbox", "Legal"]), then: () => shell.go(test.work.id, "inbox") },

            // A thread in nested folders, and the list of +N.
            { what: "Work's Inbox", until: () => test.inbox(test.work), then: () => {
                const list = test.listed()
                test.filed = [list.find(t => test.row(t).subject === "Re: Hyperbox name")]
                test.click(test.row(test.filed[0]))
            } },
            { what: "its folders", until: () => test.current(test.filed[0]) && test.named("folderChip").length > 0, then: () => {
                const names = [...test.chips(), ...shell.thread.folders.slice(test.chips().length).map(f => f.path.join(" › "))]
                same(names, ["Inbox", "Clients › North", "Clients › North › 2026", "Invoices › 2026"], "in the order of the panel")
                shell.go(test.gmail.id, "inbox")
            } },

            // No folder can come to mail in the Trash.
            { what: "Gmail again", until: () => test.inbox(test.gmail), then: () => test.click(test.row(test.plain), Qt.RightButton) },
            { what: "its menu", until: () => test.item("delete") !== null, then: () => test.click(test.item("delete")) },
            { what: "it is in the Trash", until: () => shell.threads.rowOf(test.plain) < 0, then: () => shell.go(test.gmail.id, "trash") },
            { what: "the Trash", until: () => shell.mailbox === "trash" && test.row(test.plain) !== null, then: () => test.click(test.row(test.plain), Qt.RightButton) },
            { what: "the menu in the Trash", until: () => test.item("move") !== null && test.current(test.plain), then: () => {
                check(test.item("add") === null, "no Add to folder in the Trash")
                same(test.named("addFolder").length + test.named("removeFolder").length, 0, "no controls in the reader")
                events.keyClick(Qt.Key_Escape, Qt.NoModifier, -1)
            } },
        ]
    }
}
