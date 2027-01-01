// env: QSG_USE_SIMPLE_ANIMATION_DRIVER=1
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The account that the rail names is one thing, the folder on screen
// is another. From All accounts a folder of one account opens: its mail, its title and its actions
// are of that folder, and the rail, the panel and the G keys stay with All accounts. An action never
// goes to a folder of another account.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell
    readonly property var pane: shell.listPane
    readonly property var view: shell.listPane.listView
    readonly property var actions: shell.readerActions

    // Changes to the store's rows of Gmail, by the server's id; null: no row.
    property var changes: ({})
    readonly property var stored: JSON.parse(boxes.json)
    readonly property var gmail: stored.accounts.find(a => a.name === "Gmail")
    readonly property var work: stored.accounts.find(a => a.name === "Work")
    readonly property real travel: idOf("Label_1")
    readonly property real legal: idOf("Label_2")
    // Travel at the start, and the thread that a step works on.
    property var trips: []
    property real thread: -1

    function idOf(remoteId) { return gmail?.rows.find(r => r.remoteId === remoteId)?.id ?? -1 }
    function changed(nav) {
        return Object.assign({}, nav, { accounts: nav.accounts.map(a => a.id !== gmail.id ? a : Object.assign({}, a, {
            rows: a.rows.filter(r => changes[r.remoteId] !== null) })) })
    }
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
    function keys(...list) {
        view.forceActiveFocus()
        for (const k of list) events.keyClick(k, Qt.NoModifier, -1)
    }
    function mark(name) {
        return find(workspace.rail, c => c.clicked !== undefined && c.tone !== undefined && (c.text === name || c.text.startsWith(name + " · ")))
    }
    function folder(id) { return find(shell, c => c.modelData?.id === id && c.current !== undefined) }
    function mailbox(text) { return find(shell, c => c.text === text && c.current !== undefined && c.clicked !== undefined) }
    function listed() { return Array.from({ length: shell.threads.threadCount }, (_, i) => shell.threads.threadId(i)) }
    function only(threads) { return shell.threads.threadCount === threads.length && threads.every(t => shell.threads.rowOf(t) >= 0) }
    function settled(id) { return shell.folderId === id && !shell.threads.searching && !shell.threads.folderLoading && shell.localRead }
    function row(id) { return find(view, c => c.model?.threadId === id && c.subject !== undefined) }
    function current(id) { return shell.currentThread === id && shell.thread !== null }
    function picking() { return actions.picker.visible && actions.picker.items.length > 0 }
    function pick(name) {
        for (const c of name) events.keyClickChar(c, Qt.NoModifier, -1)
        events.keyClick(Qt.Key_Return, Qt.NoModifier, -1)
    }
    function said(text) { return !actions.picker.visible && shell.toast.visible && shell.toast.message === text }
    // Travel is on screen, and the rail and the panel still show all accounts.
    function inTravel(when) {
        check(shell.scope === gmail.id && shell.folderId === travel, when + ": Travel of Gmail is open, got " + shell.scope + " " + shell.folder)
        allAccounts(when)
        check(pane.title === "Travel" && shell.windowTitle === "Travel · Gmail · Hyperbox", when + ": the titles, got " + shell.windowTitle)
        check(folder(travel)?.current === true, when + ": its row is selected")
    }
    function allAccounts(when) {
        check(shell.railScope === -1 && workspace.rail.scopeIndex === -1, when + ": the rail shows all accounts")
        check(find(shell, c => c.objectName === "panelTitle")?.text === "All accounts", when + ": the panel shows all accounts")
    }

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
            { what: "the Unified Inbox with three accounts", until: () => shell.nav.accounts.length === 3 && shell.threads.threadCount === 16,
              then: () => shell.setOpen(test.gmail.id, true) },
            { what: "Gmail's group is open", until: () => test.folder(test.travel) !== null, then: () => test.click(test.folder(test.travel)) },
            { what: "Travel opens", until: () => test.settled(test.travel) && shell.threads.threadCount === 3, then: () => {
                test.trips = test.listed()
                test.inTravel("a click on a folder")
                check(pane.scopeName === "", "the list names no account over its title")
                shell.setOpen(test.gmail.id, false)
            } },
            { what: "the group closes", until: () => !shell.openAccounts[test.gmail.id], then: () => {
                check(shell.folderId === test.travel && shell.threads.threadCount === 3, "the folder stays open")
                test.allAccounts("a closed group")
                shell.setOpen(test.gmail.id, true)
            } },

            // Archive, delete, move and star take the thread from Travel, and Undo brings it back.
            { what: "a trip opens", until: () => test.folder(test.travel) !== null && test.row(test.trips[0]) !== null, then: () => test.click(test.row(test.trips[0])) },
            { what: "Delete", until: () => test.current(test.trips[0]), then: () => test.keys(Qt.Key_Delete) },
            { what: "it is in Trash", until: () => shell.toast.visible && test.only(test.trips.slice(1)), then: () => {
                test.inTravel("a delete")
                test.keys(Qt.Key_Z)
            } },
            { what: "Undo brings it back", until: () => test.only(test.trips), then: () => {
                test.inTravel("Undo of a delete")
                test.keys(Qt.Key_K)
            } },
            { what: "the trip again", until: () => test.current(test.trips[0]), then: () => test.keys(Qt.Key_V) },
            { what: "Move has only Gmail's folders", until: () => test.picking(), then: () => {
                check(test.gmail.id !== test.work.id && actions.picker.items.every(i => i.account === undefined || i.account === test.gmail.id), "no folder of another account")
                test.pick("legal")
            } },
            { what: "it moved", until: () => test.said("Moved to Legal") && test.only(test.trips.slice(1)), then: () => {
                test.inTravel("a move")
                test.keys(Qt.Key_Z)
            } },
            { what: "Undo of the move", until: () => test.only(test.trips) && test.current(test.trips[0]) && actions.current !== null, then: () => {
                test.thread = test.trips[0]
                check(!actions.current.starred, "a thread without a star")
                test.keys(Qt.Key_S)
            } },
            { what: "a star", until: () => actions.current.starred, then: () => {
                test.inTravel("a star")
                test.keys(Qt.Key_S)
            } },
            { what: "no star", until: () => !actions.current.starred, then: () => test.keys(Qt.Key_E) },
            { what: "Archive", until: () => shell.toast.visible && shell.toast.message.startsWith("Archived"), then: () => {
                check(shell.folderId === test.travel, "an archive leaves Travel open")
                test.allAccounts("an archive")
                test.keys(Qt.Key_Z)
            } },

            // A search is in the folder.
            { what: "Undo of the archive", until: () => test.only(test.trips), then: () => {
                check(pane.search.placeholderText === "Search Travel", "the search names the folder, got " + pane.search.placeholderText)
                pane.search.text = "flight"
            } },
            { what: "a word finds one trip", until: () => shell.threads.searching && !shell.threads.folderLoading && shell.threads.threadCount === 1, then: () => {
                test.allAccounts("a search")
                pane.search.text = ""
            } },

            // The G keys go to what the rail names; Archive to the one of the account of the open folder.
            { what: "the folder again", until: () => test.settled(test.travel) && test.only(test.trips), then: () => test.keys(Qt.Key_G, Qt.Key_A) },
            { what: "G A: Gmail's Archive", until: () => shell.mailbox === "archive", then: () => {
                check(shell.scope === test.gmail.id, "the Archive of the folder's account, got " + shell.scope)
                test.allAccounts("G A")
                test.keys(Qt.Key_G, Qt.Key_S)
            } },
            { what: "G S: all starred mail", until: () => shell.mailbox === "starred", then: () => {
                check(shell.scope === -1, "Starred of all accounts, got " + shell.scope)
                test.allAccounts("G S")
                test.click(test.folder(test.travel))
            } },
            { what: "Travel again", until: () => test.settled(test.travel), then: () => test.keys(Qt.Key_G, Qt.Key_I) },
            { what: "G I: the Unified Inbox", until: () => shell.scope === -1 && shell.mailbox === "inbox" && !shell.folder, then: () => test.click(test.folder(test.travel)) },

            // The palette and other places go to the folder and leave the rail.
            { what: "Travel for the rail", until: () => test.settled(test.travel), then: () => test.click(test.mark("Work")) },
            { what: "the rail names Work", until: () => shell.railScope === test.work.id && shell.scope === test.work.id, then: () => {
                check(pane.scopeName === "Work" && workspace.rail.scopeIndex === shell.nav.accounts.findIndex(a => a.id === test.work.id), "the rail and the list name Work")
                shell.go(test.gmail.id, "", test.gmail.rows.find(r => r.id === test.legal))
            } },
            { what: "a folder of another account", until: () => test.settled(test.legal), then: () => {
                check(shell.railScope === test.gmail.id, "the one-account panel goes to the folder's account")
                test.changes = { Label_2: null }
            } },

            // The open folder is deleted on another device.
            { what: "it is gone", until: () => shell.mailbox === "inbox" && !shell.folder, then: () => {
                check(shell.scope === test.gmail.id && shell.railScope === test.gmail.id, "Gmail's Inbox opens")
                shell.go(-1, "inbox")
            } },
            { what: "all accounts", until: () => shell.scope === -1 && test.folder(test.travel) !== null, then: () => test.click(test.folder(test.travel)) },
            // A thread window has the folder of its list.
            { what: "Travel for a window", until: () => test.settled(test.travel) && test.only(test.trips), then: () => shell.openThreadWindow(test.trips[1]) },
            { what: "a thread window", until: () => shell.readerWindows.length === 1, then: () => {
                const win = shell.readerWindows[0]
                check(win.scope === test.gmail.id && win.folderId === test.travel, "the window has the folder")
                win.close()
            } },
            { what: "Travel before it goes", until: () => shell.readerWindows.length === 0, then: () => test.changes = { Label_1: null } },
            { what: "Travel is gone", until: () => shell.mailbox === "inbox" && !shell.folder, then: () => {
                check(shell.scope === -1, "the Unified Inbox opens, got " + shell.scope)
                test.allAccounts("a deleted folder")
            } },
            { what: "the toast is gone", until: () => !shell.toast.visible },
        ]
    }
}
