import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Two folders of one account with the same name ("2026" in Work and
// in Home, as IMAP and Outlook name them) are two folders everywhere: each shows its own mail and
// is the only selected row, the palette opens each, a move and a search use the open one, each
// keeps its own view options, and the open one follows a new name and a new id. Every folder of
// the demo has its own name, so here the sidebar shows Travel and Receipts of Gmail, and Clients of
// Work, as "2026"; the store keeps the demo's names.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell
    readonly property var pane: shell.listPane
    readonly property var view: shell.listPane.listView
    readonly property var actions: shell.readerActions
    readonly property var commandBox: shell.commandCenter.commandPalette
    readonly property var popover: shell.listOptions.popover

    // The changes to the store's sidebar rows, by "<account>/<the server's id>"; null: no row.
    property var changes: ({"Gmail/Label_1": as("2026"), "Gmail/Label_3": as("2026"), "Work/Label_2": as("2026")})
    readonly property var stored: JSON.parse(boxes.json)
    readonly property var gmail: stored.accounts.find(a => a.name === "Gmail")
    readonly property real travel: idOf("Label_1")
    readonly property real legal: idOf("Label_2")
    readonly property real receipts: idOf("Label_3")
    // The thread that the moves take from folder to folder: it is always in one more folder, which
    // comes first in the thread's folders and must keep it.
    property real moved: -1
    property var win: null

    function as(name) { return { folder: name, label: name } }
    function change(folder, row) { changes = Object.assign({}, changes, { [folder]: row }) }
    function changed(nav) {
        const own = (a, r) => changes[a.name + "/" + r.remoteId]
        return Object.assign({}, nav, { accounts: nav.accounts.map(a => Object.assign({}, a, {
            rows: a.rows.filter(r => own(a, r) !== null).map(r => Object.assign({}, r, own(a, r))) })) })
    }
    function idOf(remoteId) { return gmail?.rows.find(r => r.remoteId === remoteId)?.id ?? -1 }

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function find(item, match) {
        if (!item || !item.visible) return null
        if (match(item)) return item
        for (const child of item.children) {
            const found = find(child, match)
            if (found) return found
        }
        return null
    }
    function click(item) {
        check(item !== null, "a control to click")
        if (item) events.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
    }
    function key(k) { events.keyClick(k, Qt.NoModifier, -1) }
    function type(text) { for (const c of text) events.keyClickChar(c, Qt.NoModifier, -1) }
    function mark(name) {
        return find(workspace.rail, c => c.clicked !== undefined && c.tone !== undefined && (c.text === name || c.text.startsWith(name + " · ")))
    }
    function folder(id) { return find(shell, c => c.modelData?.id === id && c.current !== undefined) }
    function row(thread) { return find(view, c => c.model?.threadId === thread && c.subject !== undefined) }
    function named(root, name) { return find(root, c => c.objectName === name) }
    function button(root, name) { return find(root, c => c.clicked !== undefined && (c.text === name || c.Accessible.name === name)) }
    function settled(id) { return shell.folderId === id && !shell.threads.folderLoading && shell.localRead }
    // One row of the sidebar is selected: the one of this folder.
    function selected(id) {
        const current = [travel, legal, receipts].filter(f => folder(f).current)
        return current.length === 1 && current[0] === id
    }
    function current(thread) { return shell.currentThread === thread && shell.thread !== null }
    function picking(from) { return from.picker.visible && from.picker.items.length > 0 }
    // The picker has the store's names.
    function pick(name) {
        type(name)
        key(Qt.Key_Return)
    }
    function entry(id) { return find(commandBox.contentItem, c => c.modelData?.id === id && c.query !== undefined) }

    TestEvent { id: events }
    Mailboxes { id: boxes }
    RailedShell {
        id: workspace
        anchors.fill: parent
        Component.onCompleted: {
            shell.sidebarExpanded = true
            shell.openAccounts = {}
            shell.nav = Qt.binding(() => test.changed(test.stored))
        }
    }

    StepDriver {
        id: driver
        windows: shell.readerWindows
        timeout: 4000
        steps: [
            { what: "the Unified Inbox with three accounts",
              until: () => shell.nav.accounts.length === 3 && shell.threads.threadCount === 16 && test.mark("Gmail") !== null,
              then: () => test.click(test.mark("Gmail")) },
            { what: "Gmail's folders", until: () => shell.scope === test.gmail.id && test.folder(test.receipts) !== null,
              then: () => test.click(test.folder(test.travel)) },
            { what: "Travel has its mail", until: () => test.settled(test.travel) && shell.threads.threadCount === 3, then: () => {
                test.moved = shell.threads.threadId(0)
                check(shell.rowHeader(test.moved).subject === "Flight change for Friday", "the thread to move, got " + shell.rowHeader(test.moved).subject)
                check(test.selected(test.travel), "only Travel is selected")
                check(shell.windowTitle === "2026 · Gmail · Hyperbox", "the window title, got " + shell.windowTitle)
                test.click(test.folder(test.receipts))
            } },
            { what: "Receipts has none of it", until: () => test.settled(test.receipts), then: () => {
                check(shell.threads.threadCount === 0, "no thread of Travel, got " + shell.threads.threadCount)
                check(test.selected(test.receipts), "only Receipts is selected")
                check(shell.windowTitle === "2026 · Gmail · Hyperbox", "the window title, got " + shell.windowTitle)
                shell.commandCenter.open()
            } },

            // The palette.
            { what: "the palette opens", until: () => commandBox.opened, then: () => test.type("2026") },
            { what: "the palette has both folders", until: () => commandBox.query === "2026" && test.entry("folder:" + gmail.id + ":" + travel) !== null, then: () => {
                const found = commandBox.items.filter(i => i.label === "2026" && i.hint === "Gmail").map(i => i.id)
                check(found.length === 2 && found.includes("folder:" + gmail.id + ":" + receipts), "both folders, got " + found)
                test.click(test.entry("folder:" + gmail.id + ":" + travel))
            } },
            { what: "the palette opens Travel", until: () => !commandBox.visible && test.settled(test.travel) && shell.threads.threadCount === 3, then: () => {
                check(test.selected(test.travel), "only Travel is selected")
                shell.go(gmail.id, "inbox")
            } },
            { what: "Gmail's Inbox", until: () => shell.mailbox === "inbox" && shell.localRead && test.row(test.moved) !== null,
              then: () => test.click(test.row(test.moved)) },
            { what: "a thread of the Inbox and Travel", until: () => test.current(test.moved), then: () => {
                view.forceActiveFocus()
                test.key(Qt.Key_V)
            } },
            { what: "the Inbox's Move", until: () => test.picking(actions), then: () => test.pick("receipts") },
            { what: "it left the Inbox", until: () => !actions.picker.visible && !test.row(test.moved), then: () => test.click(test.folder(test.travel)) },

            // A move takes the thread from the open folder only: from the list, a window, the
            // palette and the reader's toolbar.
            { what: "the thread is in Travel", until: () => test.settled(test.travel) && test.row(test.moved) !== null, then: () => test.click(test.row(test.moved)) },
            { what: "it is open in Travel", until: () => test.current(test.moved), then: () => {
                view.forceActiveFocus()
                test.key(Qt.Key_V)
            } },
            { what: "the list's Move", until: () => test.picking(actions), then: () => test.pick("legal") },
            { what: "the thread left Travel", until: () => !actions.picker.visible && !test.row(test.moved) && shell.threads.threadCount === 2,
              then: () => test.click(test.folder(test.receipts)) },
            { what: "Receipts keeps it", until: () => test.settled(test.receipts) && test.row(test.moved) !== null, then: () => shell.openThreadWindow(test.moved) },
            { what: "a window with the thread of Receipts", until: () => {
                test.win = shell.readerWindows[0] ?? null
                return !!test.win?.pane?.thread && test.win.actions.current !== null && test.win.active
            }, then: () => shell.go(gmail.id, "", test.gmail.rows.find(r => r.id === test.travel)) },
            { what: "the main window shows Travel", until: () => test.settled(test.travel) && shell.threads.threadCount === 2, then: () => test.key(Qt.Key_V) },
            { what: "the window's Move", until: () => test.picking(test.win.actions), then: () => {
                check(test.win.actions.shell.scope === gmail.id, "the window knows the account that was on screen")
                test.pick("travel")
            } },
            { what: "the thread is back in Travel", until: () => shell.readerWindows.length === 0 && test.row(test.moved) !== null,
              then: () => test.click(test.folder(test.receipts)) },
            { what: "it left Receipts", until: () => test.settled(test.receipts) && shell.threads.threadCount === 0,
              then: () => test.click(test.folder(test.legal)) },
            { what: "Legal keeps it", until: () => test.settled(test.legal) && test.row(test.moved) !== null, then: () => test.click(test.folder(test.travel)) },
            { what: "Travel again", until: () => test.settled(test.travel) && test.row(test.moved) !== null, then: () => test.click(test.row(test.moved)) },
            { what: "the thread is open again", until: () => test.current(test.moved), then: () => shell.commandCenter.open() },
            { what: "the palette opens again", until: () => commandBox.opened, then: () => test.type("move") },
            { what: "the palette has Move", until: () => commandBox.query === "move" && test.entry("move") !== null, then: () => test.click(test.entry("move")) },
            { what: "the palette's Move", until: () => !commandBox.visible && test.picking(actions), then: () => test.pick("receipts") },
            { what: "the thread left Travel again", until: () => !actions.picker.visible && shell.threads.threadCount === 2 && !test.row(test.moved),
              then: () => test.click(test.folder(test.receipts)) },

            // A search in a folder.
            { what: "Receipts has it again", until: () => test.settled(test.receipts) && test.row(test.moved) !== null, then: () => pane.search.text = "venue" },
            { what: "a word of Travel's mail finds nothing in Receipts", until: () => shell.threads.searching && shell.threads.threadCount === 0,
              then: () => pane.search.text = "flight" },
            { what: "a word of the thread finds it", until: () => shell.threads.searching && test.row(test.moved) !== null,
              then: () => test.click(test.folder(test.travel)) },
            { what: "Travel with no search", until: () => test.settled(test.travel) && !shell.threads.searching && shell.threads.threadCount === 2,
              then: () => pane.search.text = "flight" },
            { what: "the word finds nothing in Travel", until: () => shell.threads.searching && shell.threads.threadCount === 0,
              then: () => pane.search.text = "" },

            // Each folder has its own view.
            { what: "the search ends", until: () => !shell.threads.searching && shell.threads.threadCount === 2, then: () => test.click(test.named(pane, "viewOptionsButton")) },
            { what: "the view options", until: () => popover.opened, then: () => test.click(test.named(popover.contentItem, "onlyUnread")) },
            { what: "Travel shows only unread threads", until: () => pane.viewModified, then: () => test.key(Qt.Key_Escape) },
            { what: "the view options close", until: () => !popover.visible, then: () => test.click(test.folder(test.receipts)) },
            { what: "Receipts keeps the default view", until: () => test.settled(test.receipts) && test.row(test.moved) !== null, then: () => {
                check(!pane.viewModified, "the view of Travel is not the view of Receipts")
                // An older version kept one view for the name.
                shell.listOptions.showViews(JSON.stringify({ [gmail.id + "//2026"]: { group: "date", only: [] } }))
            } },
            { what: "an old view counts in Receipts", until: () => pane.grouped, then: () => test.click(test.folder(test.travel)) },
            { what: "an old view counts in Travel", until: () => test.settled(test.travel) && pane.grouped && Date.now() - popover.closedAt > 300,
              then: () => test.click(test.named(pane, "viewOptionsButton")) },
            { what: "the view options again", until: () => popover.opened, then: () => test.click(test.named(popover.contentItem, "viewReset")) },
            { what: "Reset in Travel", until: () => !pane.viewModified && !pane.grouped, then: () => test.key(Qt.Key_Escape) },
            { what: "the view options close again", until: () => !popover.visible, then: () => test.click(test.folder(test.receipts)) },
            { what: "Receipts keeps the old view", until: () => test.settled(test.receipts) && pane.grouped, then: () => test.click(test.folder(test.travel)) },
            { what: "Travel keeps the reset", until: () => test.settled(test.travel), then: () => {
                check(!pane.viewModified && !pane.grouped, "Travel has the default view")
                test.click(test.folder(test.receipts))
            } },

            { what: "the thread of Receipts", until: () => test.settled(test.receipts) && test.row(test.moved) !== null, then: () => test.click(test.row(test.moved)) },
            { what: "the thread is in the reader", until: () => test.current(test.moved), then: () => test.click(test.button(shell.readerPane.toolbar, "Move")) },
            { what: "the toolbar's Move", until: () => test.picking(actions), then: () => test.pick("travel") },
            { what: "the thread left Receipts again", until: () => !actions.picker.visible && shell.threads.threadCount === 0,
              then: () => test.change("Gmail/Label_3", test.as("2027")) },

            // The open folder follows its row in the sidebar.
            { what: "the open folder has a new name", until: () => shell.folder === "2027", then: () => {
                check(shell.folderId === test.receipts && test.selected(test.receipts), "it is the same folder")
                check(shell.windowTitle === "2027 · Gmail · Hyperbox", "the window title, got " + shell.windowTitle)
                test.change("Gmail/Label_3", null)
            } },
            { what: "the open folder is gone", until: () => !test.folder(test.receipts), then: () => {
                check(shell.mailbox === "inbox" && !shell.folder && shell.scope === test.gmail.id, "the Inbox of its account opens, got " + shell.mailbox + shell.folder)
                test.change("Gmail/Label_3", {})
            } },
            { what: "the folder is back", until: () => test.folder(test.receipts) !== null, then: () => test.click(test.folder(test.receipts)) },
            // The server gives the open folder another id: the test gives it the id of a folder with mail.
            { what: "it is open again", until: () => test.settled(test.receipts), then: () => {
                test.changes = Object.assign({}, test.changes, { "Gmail/Label_3": null,
                    "Gmail/Label_2": Object.assign({ remoteId: "Label_3" }, test.as("2027")) })
            } },
            { what: "the folder has another id", until: () => test.settled(test.legal) && test.row(test.moved) !== null, then: () => {
                check(test.folder(test.legal).current, "it is selected")
                shell.toast.dismiss()
            } },
            // The toast would stay open past the end of the test.
            { what: "the toast is gone", until: () => !shell.toast.visible },
        ]
    }
}
