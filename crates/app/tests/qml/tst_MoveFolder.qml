import QtQuick
import QtQuick.Templates as T
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A person moves folders in the app, with the demo's provider: the
// places of the picker, the row in its new place, the toast with Undo, and the moves that do not go.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var moving: shell?.folderMoving ?? null
    readonly property var picker: moving?.picker ?? null
    readonly property var center: workspace.item?.commandPalette ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    function folderRow(name) { return work?.rows.find(r => r.label === name) ?? null }
    // The requests that a server of the test holds.
    property var sent: []
    property var real: null
    function hold() { sent = []; moving.send = (ask, account, folder, parent) => { sent = sent.concat({ ask, account, folder, parent }) } }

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
    function row(text) { return lines().find(item => item.text === text) ?? null }
    function focused() { return lines().find(item => item.activeFocus)?.text ?? "" }
    function calm() { return shell !== null && tree() !== null && !tree().stale && tree().moving === null }
    function tap(text) { events.mouseClick(row(text), 18, 15, Qt.LeftButton, Qt.NoModifier, -1) }
    function rightClick(text) { events.mouseClick(row(text), 60, 15, Qt.RightButton, Qt.NoModifier, -1) }
    function click(item) { events.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1) }
    function key(code, modifiers = Qt.NoModifier) { events.keyClick(code, modifiers, -1) }
    function type(text) { for (const letter of text) events.keyClickChar(letter, Qt.NoModifier, -1) }
    function clear() { key(Qt.Key_A, Qt.ControlModifier); key(Qt.Key_Backspace) }
    function items() { return all(test.T.Overlay.overlay, item => item.triggered !== undefined && item.checkable !== undefined) }
    function item(text) { return items().find(item => item.text === text) ?? null }
    function toast(text) { return shell.toast.visible && shell.toast.message === text }
    function press(action) { click(all(shell.toast.contentItem, c => c.text === action)[0]) }
    function picks() { return picker !== null && picker.opened && picker.input.activeFocus && items().length === 0 }
    function done() { return calm() && !(picker?.visible ?? false) && moving.waiting.length === 0 }
    // The places, as a person reads them.
    function offered() { return picker.items.map(i => i.path ? i.path.join("/") : i.label).join() }
    function choose(text) { type(text); key(Qt.Key_Return) }
    function at(path) { return work.rows.find(r => r.path.join("/") === path) ?? null }
    function branches() { return Object.keys(shell.openFolders[work.id]).sort().join() }
    function within() { const pane = tree(), line = lines().find(item => item.activeFocus); return line && line.mapToItem(pane, 0, 0).y >= 0 && line.mapToItem(pane, 0, line.height).y <= pane.height }
    property string before
    property var undoFirst: null
    property real loads: 0
    Connections { target: shell?.threads ?? null; function onFolderLoadingChanged() { ++loads } }

    TestEvent { id: events }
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
                real = moving.send
                shell.setBranches(work.id, Object.keys(shell.openFolders[work.id]), false)
                shell.openAccounts = {}
                shell.goAccount(shell.nav.accounts.indexOf(work))
            } },
            { what: "Work", until: () => calm() && row("Clients") !== null, then: () => tap("Invoices") },
            { what: "Invoices", until: () => shell.mailboxTitle === "Invoices" && !shell.threads.folderLoading, then: () => rightClick("Sent") },
            { what: "the menu of a special folder", until: () => items().length > 0 || calm(), then: () => {
                is(item("Move folder…"), null, "no move")
                if (items().length) key(Qt.Key_Escape)
            } },

            // The picker.
            { what: "no menu", until: () => items().length === 0, then: () => shell.focusFolders() },
            { what: "the focus in the panel", until: () => focused() === "Invoices", then: () => rightClick("Invoices") },
            { what: "the menu of Invoices", until: () => item("Move folder…") !== null, then: () => {
                const names = items().map(i => i.text)
                is(names.indexOf("Move folder…"), names.indexOf("Rename") + 1, "after Rename")
                click(item("Move folder…"))
            } },
            { what: "the picker", until: () => picks(), then: () => {
                is(picker.prefix, "Move Invoices to", "its chip")
                is(all(picker.contentItem, i => i.truncated === true).length, 0, "all of it")
                is(offered(), "Top level of Work,Clients,Clients/North,Clients/North/2026,Clients/North/Contracts,Clients/North/Contracts/Renewals,"
                    + "Clients/North/Contracts/Renewals/Q1,Clients/North/Contracts/Renewals/Q1/Signed,Projects,Projects/Website,Travel", "the places")
                is(picker.items.filter(i => i.current).map(i => i.label).join(), "Top level of Work", "the present place")
                is(picker.activeIndex, 1, "it cannot be picked")
                type("top")
                is(offered(), "Top level of Work", "the top level by its words")
                is(picker.activeIndex, -1, "and not here")
                clear()
                type("nor 20")
                is(offered(), "Clients/North/2026", "two words of a path")
                clear()
                type("north")
                is(picker.items[0].label, "North", "the name first")
                is(picker.items.length, 6, "then the ones inside")
                clear()
                type("invoices")
                is(offered(), "", "not the folder itself")
                key(Qt.Key_Escape)
            } },
            { what: "Esc", until: () => done() && focused() === "Invoices", then: () => {
                check(at("Invoices") !== null, "nothing moved")
                before = branches()
                loads = 0
                rightClick("Invoices")
            } },

            // The move.
            { what: "the menu again", until: () => item("Move folder…") !== null, then: () => click(item("Move folder…")) },
            { what: "the picker again", until: () => picks(), then: () => choose("north") },
            { what: "the new place", until: () => done() && at("Clients/North/Invoices") !== null && focused() === "Invoices", then: () => {
                check(row("Clients").parent.y < row("North").parent.y && row("North").parent.y < row("Invoices").parent.y
                    && row("Invoices").parent.y < row("Travel").parent.y, "inside North")
                check(within(), "the row is visible")
                check(at("Clients/North/Invoices/2026") !== null, "with the folder inside")
                check(toast("Invoices moved to North"), "the toast: " + shell.toast.message)
                is(shell.mailboxTitle, "Invoices", "the open folder stays open")
                is(loads, 0, "its list does not load again")
                check(branches() !== before, "the parents are open")
                key(Qt.Key_Z)
            } },
            { what: "Undo", until: () => done() && at("Invoices") !== null && row("North") === null, then: () => {
                is(branches(), before, "the parents are closed again")
                is(loads, 0, "no list loads")
                check(!shell.toast.visible, "no toast")
                shell.setBranches(work.id, [String(at("Clients").id), String(at("Invoices").id)], true)
            } },

            // To the top level, and a name that comes to the old place.
            { what: "open branches", until: () => calm() && row("2026") !== null && row("North") !== null, then: () => rightClick("2026") },
            { what: "the menu of 2026", until: () => item("Move folder…") !== null, then: () => click(item("Move folder…")) },
            { what: "its places", until: () => picks(), then: () => {
                is(offered(), "Top level of Work,Clients,Clients/North/2026,Clients/North/Contracts,Clients/North/Contracts/Renewals,"
                    + "Clients/North/Contracts/Renewals/Q1,Clients/North/Contracts/Renewals/Q1/Signed,Invoices,Projects,Projects/Website,Travel", "not North, which has a 2026")
                is(picker.items.filter(i => i.current).map(i => i.label).join(), "Invoices", "the present place")
                choose("top")
            } },
            { what: "the top level", until: () => done() && at("2026") !== null && focused() === "2026", then: () => {
                check(toast("Invoices › 2026 moved to the top level"), "the toast: " + shell.toast.message)
                undoFirst = shell.compose.undoAction
                moving.choose(work.id, at("Clients/North/2026"))
            } },
            { what: "the other 2026", until: () => picks(), then: () => {
                check(!offered().startsWith("Top"), "not the top level")
                choose("invoices")
            } },
            { what: "it is in Invoices", until: () => done() && at("Invoices/2026") !== null && shell.toast.visible, then: () => {
                // The button closes its toast after its action: the answer has to stay.
                shell.compose.toastAction = undoFirst
                press("Undo")
            } },
            { what: "no Undo", until: () => toast("Invoices › 2026 stays in its new place: Invoices has a folder with this name already"), then: () => {
                check(at("2026") !== null, "the folder stays")
                hold()
                undoFirst()
                is(sent.length, 0, "no request")

                // Moves that do not go.
                rightClick("Travel")
            } },
            { what: "the menu of Travel", until: () => item("Move folder…") !== null, then: () => {
                moving.sidebarState.offlineAccounts = [work.id]
                check(item("Move folder…").enabled, "offline too")
                click(item("Move folder…"))
            } },
            { what: "the picker, offline", until: () => picks(), then: () => choose("website") },
            { what: "the request", until: () => !picker.visible, then: () => {
                moving.sidebarState.offlineAccounts = []
                is(sent.map(r => [r.folder, r.parent].join()).join(), [at("Travel").id, at("Projects/Website").id].join(), "the folder and its place")
                moving.answer(sent[0].ask, -1, "exists")
                check(toast("Travel did not move: Website has a folder with this name already"), "exists: " + shell.toast.message)
                moving.start(work.id, at("Travel").id, { parent: at("Clients").id, key: String(at("Clients").id), name: "Clients" }, null)
                moving.answer(sent[1].ask, -1, "gone")
                check(toast("Travel did not move: the folder or its new place was deleted on another device"), "gone: " + shell.toast.message)
                moving.start(work.id, at("Travel").id, { parent: at("Clients").id, key: String(at("Clients").id), name: "Clients" }, null)
                moving.answer(sent[2].ask, -1, "later")
                check(toast("Hyperbox did not move Travel"), "another error: " + shell.toast.message)
                moving.send = real
                press("Try again")
            } },
            { what: "the second try", until: () => done() && at("Clients/Travel") !== null, then: () => {
                check(toast("Travel moved to Clients"), "the toast: " + shell.toast.message)
                before = branches()
                shell.listPane.currentIndex = 0
                shell.listPane.forceActiveFocus()
                hold()
                MailService.folderMoveRefused(JSON.stringify({ account: work.id, folder: at("Clients/Travel").id, name: "Travel", parent: at("Projects").id, provider: "Outlook" }))
            } },
            { what: "a refusal", until: () => toast("Outlook did not move Travel"), then: () => {
                check(shell.listPane.activeFocus, "the focus stays")
                is(branches(), before, "the view stays")
                press("Try again")
            } },
            { what: "Try again", until: () => sent.length === 1, then: () => {
                is(sent[0].parent, at("Projects").id, "to the same place")
                moving.waiting = []
                moving.send = real
                shell.toast.dismiss()
                shell.focusFolders()
                key(Qt.Key_K, Qt.ControlModifier)
            } },

            // The palette moves the open folder.
            { what: "the palette", until: () => center.visible, then: () => type("move inv") },
            { what: "its row", until: () => center.items.some(i => i.label === "Move Invoices…"), then: () => key(Qt.Key_Return) },
            { what: "the picker from it", until: () => !center.visible && picks(), then: () => choose("projects") },
            { what: "Invoices in Projects", until: () => done() && at("Projects/Invoices") !== null, then: () => {
                is(shell.mailboxTitle, "Invoices", "it is open")

                // The "/" in a new name.
                const own = at("Projects/Invoices"), creation = shell.folderCreation
                is(creation.nameProblem(work, at("Projects"), "A/B", own).bad, "Use “Move folder…” to change the place of a folder.", "where a folder can move")
                is(creation.nameProblem(work, at("Projects"), "A/B", Object.assign({}, own, { menu: [] })).bad,
                   "Hyperbox does not allow “/” in a name. Choose another name.", "where it cannot")
                shell.sidebarExpanded = false
                test.width = 1000
            } },

            // The other two places of the panel: over the list, and a page of its own.
            { what: "a window with the panel over the list", until: () => !shell.docked && !shell.compact && !shell.panelShown, then: () => shell.focusFolders() },
            { what: "the panel over the list", until: () => calm() && row("Invoices") !== null, then: () => rightClick("Invoices") },
            { what: "the menu in it", until: () => item("Move folder…") !== null, then: () => click(item("Move folder…")) },
            { what: "the picker over it", until: () => picks(), then: () => choose("signed") },
            { what: "deep inside", until: () => done() && folderRow("Signed") !== null && at("Clients/North/Contracts/Renewals/Q1/Signed/Invoices") !== null && focused() === "Invoices", then: () => {
                check(within(), "the row is visible")
                shell.toggleSidebar()
            } },
            { what: "the panel closes", until: () => !shell.panelShown, then: () => { shell.toast.dismiss(); test.width = 400; test.height = 640 } },
            { what: "a narrow window", until: () => shell.compact, then: () => shell.focusFolders() },
            { what: "the page of the folders", until: () => shell.page === 0 && !shell.toast.visible && calm() && row("Invoices") !== null, then: () => rightClick("Invoices") },
            { what: "its menu there", until: () => item("Move folder…") !== null, then: () => click(item("Move folder…")) },
            { what: "the picker on the page", until: () => picks(), then: () => {
                picker.width = 368
                picker.prefix = "Move " + "Invoices ".repeat(9) + "to"
            } },
            { what: "a long name", until: () => picker.input.width < 300, then: () => {
                check(picker.input.width > 100, "room to type: " + picker.input.width)
                choose("top")
            } },
            { what: "the top level again", until: () => done() && at("Invoices") !== null && focused() === "Invoices", then: () => is(shell.page, 0, "the page stays") }
        ]
    }
}
