import QtQuick
import QtQuick.Templates as T
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A person creates folders in the app, with the demo's provider: the
// dialog from the menu of a folder, from the key and from "New folder in", what it says about a name,
// a slow server, a refusal, offline, and the move picker that creates the folder of the move.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var creation: shell?.folderCreation ?? null
    readonly property var dialog: creation?.dialog ?? null
    readonly property var place: creation?.place ?? null
    readonly property var picker: shell?.readerActions.picker ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    function folderRow(name) { return work?.rows.find(r => r.label === name) ?? null }
    function inside(name) { const up = folderRow(name); return work.rows.filter(r => r.parent === String(up.id)) }
    // The requests that a server of the test holds.
    property var sent: []
    property var real: null
    function hold() { real = creation.send; creation.send = (ask, account, parent, name) => { sent = sent.concat({ ask, account, parent, name }) } }
    property int from: 0
    property string before: ""

    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }
    function all(item, match, out = []) {
        if (!item || !item.visible) return out
        if (match(item)) out.push(item)
        for (const child of item.children) all(child, match, out)
        return out
    }
    function tree() { return all(shell, item => item.places !== undefined && item.lines !== undefined)[0] ?? null }
    function lines() {
        return all(tree(), item => item.line !== undefined && item.turn !== undefined && item.parent.run >= 0)
            .sort((a, b) => a.parent.y - b.parent.y)
    }
    function row(text) { return lines().find(item => item.text === text) ?? null }
    function focused() { return lines().find(item => item.activeFocus)?.text ?? "" }
    function calm() { return shell !== null && tree() !== null && !tree().stale && tree().moving === null }
    function tap(text) { events.mouseClick(row(text), 18, 15, Qt.LeftButton, Qt.NoModifier, -1) }
    function rightClick(text) { events.mouseClick(row(text), 60, 15, Qt.RightButton, Qt.NoModifier, -1) }
    function click(item) { events.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1) }
    function key(code, modifiers = Qt.NoModifier) { events.keyClick(code, modifiers, -1) }
    function type(text) { for (const letter of text) events.keyClickChar(letter, Qt.NoModifier, -1) }
    function clear() { key(Qt.Key_A, Qt.ControlModifier); key(Qt.Key_Backspace) }
    function create() { key(Qt.Key_N, Qt.ControlModifier | Qt.ShiftModifier) }
    function items() { return all(test.T.Overlay.overlay, item => item.triggered !== undefined && item.checkable !== undefined) }
    function toast(text) { return shell.toast.visible && shell.toast.message === text }
    function press(action) { click(all(shell.toast.contentItem, c => c.text === action)[0]) }
    function named(name) { return all(dialog.contentItem, c => c.objectName === name)[0] }
    function field() { return named("newFolderName") }
    function button(text) { return all(dialog.contentItem, c => c.text === text && c.clicked !== undefined)[0] }
    function actions() { return all(tree(), c => c.objectName === "folderActions")[0] ?? null }
    function path() { return named("newFolderPath").parts.join("/") }
    function ready() { return dialog?.opened && field().input.activeFocus }
    function closed() { return !dialog.visible }
    function says(text, wanted) {
        clear()
        type(text)
        is(field().error, wanted, "for \"" + text + "\"")
    }

    TestEvent { id: events }
    Mailboxes { id: boxes }
    Loader {
        id: workspace
        anchors.fill: parent
        sourceComponent: RailedShell { Component.onCompleted: shell.sidebarExpanded = true }
    }

    StepDriver {
        id: driver
        windows: shell?.readerWindows ?? []
        timeout: 5000
        steps: [
            { what: "the demo", until: () => work !== null && folderRow("Signed") !== null, then: () => {
                shell.setBranches(work.id, Object.keys(shell.openFolders[work.id]), false)
                shell.openAccounts = {}
                shell.goAccount(shell.nav.accounts.indexOf(work))
            } },
            { what: "Work", until: () => calm() && row("Clients") !== null, then: () => tap("Travel") },
            { what: "Travel", until: () => shell.mailboxTitle === "Travel" && !shell.threads.folderLoading, then: () => shell.focusFolders() },
            { what: "the keys are in the panel", until: () => focused() === "Travel", then: () => rightClick("Clients") },

            // Inside a folder, from its menu.
            { what: "its menu", until: () => items().length > 0, then: () => {
                is(items().map(item => item.text).join(), "Mark all as read,New folder inside…,Rename,Move folder…,Hide folder,Delete folder", "the menu")
                check(items().every(item => item.implicitWidth <= item.width), "each row of the menu shows all its words")
                click(items()[1])
            } },
            { what: "the dialog, with the focus in the name", until: () => ready(), then: () => {
                is(dialog.title, "New folder in Clients", "the title")
                is(path(), "Work/Clients", "where")
                is(field().error, "", "nothing is wrong yet")
                check(button("Create").enabled, "Create works for an empty name")
                from = work.rows.length
                before = inside("Clients")[0].label
                key(Qt.Key_Return)
            } },
            { what: "no name", until: () => field().error !== "", then: () => {
                is(field().error, "Type a name for the folder.", "the reason")
                says("A", "")
                says(before.toUpperCase(), "“" + before + "” exists already. Choose another name.")
                says("Nowhere/A", "")
                is(path(), "Work/Clients", "the place of a path that is not there")
                key(Qt.Key_Return)
                is(field().error, "There is no folder “Nowhere”. Create it first.", "a missing parent")
                says("A//B", "")
                key(Qt.Key_Return)
                is(field().error, "Type a name between the “/” signs.", "an empty part")
                says("x".repeat(work.nameLimit - 3), "")
                is(field().hint, "3 characters left", "the count")
                says(before + "/Year 2030", "")
                is(path(), "Work/Clients/" + before, "the path follows")
                clear()
                type("Umbrella ")
                field().input.insert(9, "é")
                key(Qt.Key_Return)
            } },
            { what: "the new folder, with the focus", until: () => closed() && calm() && row("Umbrella é") !== null && focused() === "Umbrella é", then: () => {
                is(folderRow("Umbrella é").parent, String(folderRow("Clients").id), "it is in Clients")
                is(work.rows.length, from + 1, "one folder")
                is(shell.mailboxTitle, "Travel", "the open folder stays")
                check(!shell.toast.visible, "no toast while the panel shows")
                // The key makes one inside the folder that has the focus.
                create()
            } },
            { what: "the key, in the panel", until: () => ready(), then: () => {
                is(dialog.title, "New folder in Umbrella é", "the title")
                key(Qt.Key_Escape)
            } },
            { what: "Esc", until: () => closed() && focused() === "Umbrella é", then: () => {
                shell.listPane.currentIndex = 0
                shell.listPane.forceActiveFocus()
                hold()
                create()
            } },

            // A server that takes its time.
            { what: "the key, in the list", until: () => ready(), then: () => {
                is(dialog.title, "New folder", "the title")
                is(path(), "Work", "the account")
                type("Offers")
                key(Qt.Key_Return)
                key(Qt.Key_Return)
                is(sent.length, 1, "one request")
                check(field().readOnly, "the name stays")
            } },
            { what: "the spinner", until: () => dialog.busy, then: () => is(field().hint, "", "not slow yet") },
            { what: "a slow server", until: () => field().hint !== "", then: () => {
                is(field().hint, "Gmail is slow to answer. Hyperbox is still waiting.", "the note")
                creation.answer(sent[0].ask, -1, "refused", "Too many folders.")
            } },
            { what: "the refusal", until: () => !dialog.busy && field().error !== "", then: () => {
                is(field().error, "Gmail did not create the folder. Too many folders.", "the reason")
                is(field().text, "Offers", "the name stays")
                check(field().input.activeFocus && !field().readOnly, "the person can type")
                check(row("Offers") === null, "no row")
                key(Qt.Key_Return)
                is(field().error, "", "a second try")
                key(Qt.Key_Escape)
            } },
            { what: "Esc while it waits: the row", until: () => closed() && calm() && row("Offers") !== null, then: () => {
                is(row("Offers").health, "syncing", "on its way")
                is(creation.check(work.id, null, "offers").bad, "“offers” exists already. Choose another name.", "the name is taken")
                is(shell.mailboxTitle, "Travel", "nothing opens")
            } },
            { what: "its spinner stays", until: () => all(row("Offers"), c => c.decorative === true).length === 1, then: () => creation.answer(sent[1].ask, -1, "later", "") },
            { what: "a late refusal", until: () => toast("Gmail did not create Offers") && calm() && row("Offers") === null, then: () => press("Try again") },
            { what: "the dialog again", until: () => ready(), then: () => {
                is(field().text, "Offers", "with the name")
                is(field().error, "Gmail did not create the folder. Try again.", "and the reason")
                creation.send = real
                key(Qt.Key_Return)
            } },
            { what: "it is there, and the list keeps the focus", until: () => closed() && calm() && row("Offers") !== null && row("Offers").health === "", then: () => {
                is(folderRow("Offers").parent, "", "at the top")
                is(focused(), "", "the focus")

                // Offline.
                shell.folderCreation.sidebarState.offlineAccounts = [work.id]
                create()
            } },
            { what: "offline", until: () => toast("Connect to the internet to create a folder"), then: () => rightClick("Clients") },
            { what: "the menu, offline", until: () => items().length > 0, then: () => {
                check(!items()[1].enabled, "New folder is off")
                is(items()[1].reason, "Connect to the internet to create a folder.", "why")
                key(Qt.Key_Escape)
            } },
            { what: "no menu", until: () => items().length === 0, then: () => {
                shell.folderCreation.sidebarState.offlineAccounts = []
                shell.go(-1, "inbox")
                shell.listPane.forceActiveFocus()
            } },

            // No account is on screen.
            { what: "the Unified Inbox", until: () => shell.scope === -1 && !shell.threads.folderLoading, then: () => create() },
            { what: "which place", until: () => place?.opened, then: () => {
                is(place.items.map(item => item.label).join(), shell.nav.accounts.map(a => a.name).join(), "the accounts")
                type("clients")
                is(place.items[0].path?.join("/"), "Clients", "a folder")
                key(Qt.Key_Return)
            } },
            { what: "the dialog for it", until: () => ready(), then: () => {
                is(path(), "Work/Clients", "where")
                shell.sidebarExpanded = false
                type("Hooli")
                key(Qt.Key_Return)
            } },
            { what: "a toast when no panel shows", until: () => closed() && toast("Hooli created"), then: () => press("Open") },
            { what: "Open", until: () => shell.mailboxTitle === "Hooli", then: () => {
                shell.sidebarExpanded = true
                shell.go(work.id, "inbox")
            } },

            // The move picker.
            { what: "the Inbox of Work", until: () => shell.mailbox === "inbox" && shell.threads.threadCount > 2 && !shell.threads.folderLoading, then: () => {
                shell.listPane.currentIndex = 0
                shell.listPane.forceActiveFocus()
                from = shell.threads.threadCount
                key(Qt.Key_V)
            } },
            { what: "Move to", until: () => picker.opened && picker.items.length > 0, then: () => {
                type("clients")
                check(!picker.items.some(item => item.creates), "a name that exists gets no row")
                clear()
                type("Clie")
                is(picker.items[picker.items.length - 1].label, "Create “Clie”", "the last row")
                check(picker.activeIndex === 0 && picker.items.length > 1, "a folder that matches comes first")
                clear()
                type("Clients/Zeta")
                is(picker.items.map(item => item.label).join(), "Create “Zeta” in Clients", "a path")
                clear()
                type("Zeta")
                is(picker.items.map(item => item.label).join(), "Create “Zeta”", "the only row")
                sent = []
                hold()
                key(Qt.Key_Return)
                is(sent.length, 1, "the request")
            } },
            { what: "it waits", until: () => picker.items[0].label === "Creating “Zeta”…", then: () => {
                check(picker.opened && picker.input.readOnly, "the picker stays")
                creation.answer(sent[0].ask, -1, "refused", "Too many folders.")
            } },
            { what: "a refused folder moves nothing", until: () => picker.note !== "", then: () => {
                is(picker.note, "Gmail did not create the folder. Too many folders.", "the reason")
                is(picker.query, "Zeta", "the name stays")
                is(shell.threads.threadCount, from, "the threads")
                creation.send = real
                key(Qt.Key_Return)
            } },
            { what: "the move", until: () => !picker.visible && toast("Moved 1 thread to the new folder Zeta") && shell.threads.threadCount === from - 1 && calm() && row("Zeta") !== null, then: () => press("Undo") },
            { what: "Undo: the thread is back, the folder stays", until: () => shell.threads.threadCount === from, then: () => {
                check(folderRow("Zeta") !== null, "the folder")
                from = shell.threads.threadCount
                shell.readerActions.runCurrent("add")
            } },

            // A label: the thread gets it and stays.
            { what: "Add to", until: () => picker.opened && picker.adding && picker.items.length > 0, then: () => {
                type("Eta")
                is(picker.items[picker.items.length - 1].label, "Create “Eta”", "the last row")
                picker.activeIndex = picker.items.length - 1
                key(Qt.Key_Return)
            } },
            { what: "it has the new label", until: () => !picker.visible && folderRow("Eta") !== null && shell.toast.visible && shell.toast.message.includes("Eta"), then: () => {
                is(shell.threads.threadCount, from, "the thread stays")
                shell.toast.dismiss()
                rightClick("Work")
            } },

            // The menu of an account in All accounts.
            { what: "the menu of a group", until: () => items().length > 2, then: () => {
                is(items()[0].text, "New folder…", "its first item")
                check(items().every(item => item.implicitWidth <= item.width), "each of its rows shows all its words")
                key(Qt.Key_Escape)
            } },
            { what: "it closes", until: () => items().length === 0, then: () => shell.chooseAccount(shell.nav.accounts.findIndex(a => a.id === work.id)) },

            // The other two places of the command, in the panel of one account.
            { what: "Work alone", until: () => shell.scope === work.id && calm() && actions() !== null, then: () => click(actions()) },
            { what: "the menu of the account", until: () => items().length > 0, then: () => {
                is(items().filter(item => item.visible)[0].text, "New folder…", "its first item")
                click(items()[0])
            } },
            { what: "the dialog from it", until: () => ready(), then: () => {
                is(path(), "Work", "at the top level")
                key(Qt.Key_Escape)
            } },
            { what: "an account without folders", until: () => closed(), then: () => {
                const stored = JSON.parse(boxes.json)
                shell.nav = Object.assign({}, stored, { accounts: stored.accounts.map(a => a.name === "Work" ? Object.assign({}, a, { rows: a.rows.filter(r => r.folder === "") }) : a) })
            } },
            { what: "the quiet row", until: () => calm() && row("New folder…") !== null && row("Clients") === null, then: () => tap("New folder…") },
            { what: "the dialog from the row", until: () => ready(), then: () => is(path(), "Work", "at the top level") }
        ]
    }
}
