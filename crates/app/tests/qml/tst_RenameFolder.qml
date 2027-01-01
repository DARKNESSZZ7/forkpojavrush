import QtQuick
import QtQuick.Templates as T
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A person renames folders in the app, with the demo's provider: the
// field in the row from the menu and from the key, what it says about a name, a slow server, a
// refusal, offline, a folder that goes away, and a press in another place.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var renaming: shell?.folderRenaming ?? null
    readonly property var center: workspace.item?.commandPalette ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    function folderRow(name) { return work?.rows.find(r => r.label === name) ?? null }
    // The requests that a server of the test holds.
    property var sent: []
    property var real: null
    function hold() { sent = []; renaming.send = (ask, account, folder, name) => { sent = sent.concat({ ask, account, folder, name }) } }
    property real folder: -1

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
    function part(name) { return all(tree(), c => c.objectName === name)[0] ?? null }
    function field() { return part("folderName") }
    function note() { return renaming.field?.note ?? "" }
    // The words under the field, each sentence on its line.
    function shown() { return all(part("folderNameNote"), c => c.text !== undefined).map(c => c.text).join() }
    function ready() { return calm() && field() !== null && field().activeFocus && items().length === 0 }
    function closed() { return calm() && renaming.field === null && field() === null }
    function write(text) { field().selectAll(); key(Qt.Key_Backspace); type(text) }
    function says(text, wanted) { write(text); is(note(), wanted, "for \"" + text + "\"") }
    // Drops a folder from the list, as when another device deletes it.
    property var gone: []
    function leave(name) { gone = gone.concat(folderRow(name).id); shell.nav = Object.assign({}, shell.nav, { accounts: shell.nav.accounts.map(a => a.id === work.id ? Object.assign({}, a, { rows: a.rows.filter(r => !gone.includes(r.id)) }) : a) }) }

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
                real = renaming.send
                shell.setBranches(work.id, Object.keys(shell.openFolders[work.id]), false)
                shell.openAccounts = {}
                shell.goAccount(shell.nav.accounts.indexOf(work))
            } },
            { what: "Work", until: () => calm() && row("Clients") !== null, then: () => tap("Travel") },
            { what: "Travel", until: () => shell.mailboxTitle === "Travel" && !shell.threads.folderLoading, then: () => rightClick("Sent") },
            { what: "the menu of a special folder", until: () => items().length > 0 || calm(), then: () => {
                is(item("Rename"), null, "no Rename")
                if (items().length) key(Qt.Key_Escape)
            } },

            // From the menu.
            { what: "no menu", until: () => items().length === 0, then: () => rightClick("Invoices") },
            { what: "the menu of Invoices", until: () => item("Rename") !== null, then: () => { hold(); click(item("Rename")) } },
            { what: "the field, with the focus", until: () => ready(), then: () => {
                folder = folderRow("Invoices").id
                is(field().text, "Invoices", "the name")
                is(field().selectedText, "Invoices", "all of it is selected")
                is(note(), "", "nothing is wrong")
                says("Inv", "")
                says("travel", "“Travel” exists already. Choose another name.")
                check(renaming.field.bad, "as an error")
                says("", "")
                key(Qt.Key_Return)
                is(note(), "Type a name for the folder.", "no name")
                says("A/B", "Use “Move folder…” to change the place of a folder.")
                says("x".repeat(work.nameLimit + 1), "Gmail allows " + work.nameLimit + " characters. Type a shorter name.")
                says("travel", "“Travel” exists already. Choose another name.")
                key(Qt.Key_Return)
                is(field().selectedText, "travel", "Enter selects a name that is not possible")
                is(sent.length, 0, "no request")
            } },
            { what: "the note", until: () => shown() === "“Travel” exists already.\nChoose another name.", then: () => key(Qt.Key_Escape) },
            { what: "Esc", until: () => closed() && focused() === "Invoices", then: () => key(Qt.Key_F2) },
            { what: "the key", until: () => ready(), then: () => {
                is(renaming.field.name, "Invoices", "the folder with the focus")
                type("  Invoices  ")
                key(Qt.Key_Return)
            } },
            { what: "the same name only closes", until: () => closed() && focused() === "Invoices", then: () => {
                is(sent.length, 0, "no request")
                key(Qt.Key_F2)
            } },

            // A server that takes its time.
            { what: "again", until: () => ready(), then: () => {
                type("Yards")
                key(Qt.Key_Return)
                key(Qt.Key_Return)
                is(sent.map(r => r.name).join(), "Yards", "one request")
                is(sent[0].folder, folder, "its folder")
                check(field().readOnly, "the name stays")
                type("j")
                is(field().text, "Yards", "no letter goes in")
                is(shell.mailboxTitle, "Travel", "no key goes to the list")
            } },
            { what: "the spinner", until: () => part("folderNameSpinner") !== null, then: () => is(note(), "", "not slow yet") },
            { what: "a slow server", until: () => note() !== "", then: () => {
                is(note(), "Gmail is slow to answer. Hyperbox is still waiting.", "the note")
                check(!renaming.field.bad, "no error")
                renaming.answer(sent[0].ask, -1, "refused", "Too many changes.")
            } },
            { what: "a refusal", until: () => ready() && !field().readOnly, then: () => {
                is(note(), "Gmail did not rename the folder. Too many changes.", "the reason")
                is(field().text, "Yards", "the typed name stays")
                is(field().selectedText, "Yards", "ready for another one")
                key(Qt.Key_Return)
                is(note(), "", "a second try")
                key(Qt.Key_Escape)
            } },
            { what: "Esc while it waits", until: () => closed() && row("Yards") !== null, then: () => {
                is(focused(), "Yards", "the focus")
                check(row("Invoices") === null, "the row has the new name")
                check(row("Yards").parent.y < row("Travel").parent.y, "and its old place")
                rightClick("Yards")
            } },
            { what: "its spinner", until: () => all(row("Yards"), c => c.decorative === true).length === 1, then: () => {
                is(items().length, 0, "no menu while it waits")
                rightClick("Clients")
            } },
            { what: "a menu that opens while it waits", until: () => item("Rename") !== null, then: () => renaming.answer(sent[1].ask, -1, "exists", "") },
            { what: "a late refusal", until: () => toast("Gmail did not rename Invoices"), then: () => {
                check(item("Rename") !== null, "the menu stays")
                key(Qt.Key_Escape)
            } },
            { what: "the old name", until: () => items().length === 0 && closed() && row("Invoices") !== null && row("Yards") === null, then: () => press("Rename") },
            { what: "the field again", until: () => ready(), then: () => {
                is(field().text, "Yards", "the typed name")
                is(note(), "“Yards” exists already. Choose another name.", "the reason")
                renaming.send = real
                type("Yards 2")
                key(Qt.Key_Return)
            } },
            { what: "the new name, in its place", until: () => closed() && folderRow("Yards 2") !== null && row("Yards 2") !== null, then: () => {
                is(folderRow("Yards 2").id, folder, "the same folder")
                is(focused(), "Yards 2", "the focus")
                check(row("Yards 2").parent.y > row("Travel").parent.y, "the order")
                is(renaming.waiting.length, 0, "nothing waits")
                is(all(row("Yards 2"), c => c.decorative === true).length, 0, "no spinner")
                hold()
                tap("Yards 2")
            } },

            // A press in another place saves.
            { what: "its list", until: () => shell.mailboxTitle === "Yards 2" && !shell.threads.folderLoading, then: () => rightClick("Yards 2") },
            { what: "its menu", until: () => item("Rename") !== null, then: () => click(item("Rename")) },
            { what: "the field", until: () => ready(), then: () => {
                renaming.send = real
                type("Bills")
                tap("Travel")
            } },
            { what: "a press on a row saves and opens the row", until: () => closed() && row("Bills") !== null && shell.mailboxTitle === "Travel", then: () => {
                check(!shell.toast.visible, "no toast")
                tap("Bills")
            } },
            { what: "the title has the new name", until: () => shell.mailboxTitle === "Bills" && !shell.threads.folderLoading, then: () => { shell.focusFolders(); key(Qt.Key_F2) } },
            { what: "the field of Bills", until: () => ready(), then: () => {
                type("travel")
                click(shell.listPane)
            } },
            { what: "a name that is not possible", until: () => closed() && toast("Work has a folder “Travel” already, so Bills kept its name"), then: () => {
                check(row("Bills") !== null, "the old name")
                press("Rename")
            } },
            { what: "the typed name is back", until: () => ready(), then: () => {
                is(field().text, "travel", "the name")
                is(note(), "“Travel” exists already. Choose another name.", "the reason")
                key(Qt.Key_Escape)
            } },

            // The answer comes when the focus is in another place.
            { what: "Bills", until: () => closed(), then: () => { hold(); shell.focusFolders(); key(Qt.Key_F2) } },
            { what: "its field", until: () => ready(), then: () => {
                type("Costs")
                key(Qt.Key_Return)
                key(Qt.Key_Escape)
                shell.listPane.currentIndex = 0
                shell.listPane.forceActiveFocus()
            } },
            { what: "the row waits", until: () => closed() && row("Costs") !== null, then: () => {
                renaming.send = real
                real(sent[0].ask, sent[0].account, sent[0].folder, sent[0].name)
            } },
            { what: "a late answer", until: () => folderRow("Costs") !== null && calm() && renaming.waiting.length === 0, then: () => {
                is(focused(), "", "moves no focus")
                check(shell.listPane.activeFocus, "the list has it")
                is(shell.mailboxTitle, "Costs", "the title")
                rightClick("Costs")
            } },

            // Offline.
            { what: "the menu of Costs", until: () => item("Rename") !== null, then: () => click(item("Rename")) },
            { what: "the field of Costs", until: () => ready(), then: () => {
                type("Spending")
                renaming.sidebarState.offlineAccounts = [work.id]
                key(Qt.Key_Return)
                is(note(), "Connect to the internet to rename a folder.", "the note")
                check(!renaming.field.bad, "it is no error")
                is(field().text, "Spending", "the name stays")
                key(Qt.Key_Escape)
            } },
            { what: "Esc, offline", until: () => closed(), then: () => key(Qt.Key_F2) },
            { what: "the key, offline", until: () => toast("Connect to the internet to rename a folder"), then: () => rightClick("Costs") },
            { what: "the menu, offline", until: () => item("Rename") !== null, then: () => {
                check(!item("Rename").enabled, "Rename is off")
                is(item("Rename").reason, "Connect to the internet to rename a folder.", "why")
                key(Qt.Key_Escape)
            } },
            { what: "online", until: () => items().length === 0, then: () => {
                renaming.sidebarState.offlineAccounts = []
                shell.toast.dismiss()
                key(Qt.Key_K, Qt.ControlModifier)
            } },

            // The palette, and a hidden folder.
            { what: "the palette", until: () => center.visible, then: () => type("rename") },
            { what: "its row", until: () => center.items.some(i => i.label === "Rename Costs"), then: () => key(Qt.Key_Return) },
            { what: "the field from it", until: () => !center.visible && ready(), then: () => {
                is(renaming.field.name, "Costs", "the open folder")
                key(Qt.Key_Escape)
            } },
            { what: "it closes", until: () => closed(), then: () => rightClick("Costs") },
            { what: "the menu to hide", until: () => item("Hide folder") !== null, then: () => click(item("Hide folder")) },
            { what: "a hidden row", until: () => calm() && folderRow("Costs").hidden && row("Costs") !== null, then: () => {
                shell.toast.dismiss()
                rightClick("Costs")
            } },
            { what: "its own menu", until: () => item("Rename") !== null, then: () => click(item("Rename")) },
            { what: "the field in the hidden row", until: () => ready(), then: () => {
                type("Archive 2030")
                key(Qt.Key_Return)
            } },
            { what: "the hidden folder has the name", until: () => closed() && folderRow("Archive 2030")?.hidden === true && row("Archive 2030") !== null, then: () => {
                is(focused(), "Archive 2030", "the focus")
                shell.sidebarExpanded = false
                test.width = 1000
            } },

            // The other two places of the panel: over the list, and a page of its own.
            { what: "a window with the panel over the list", until: () => !shell.docked && !shell.compact && !shell.panelShown, then: () => shell.focusFolders() },
            { what: "the panel over the list", until: () => calm() && row("Travel") !== null, then: () => rightClick("Travel") },
            { what: "the menu in it", until: () => item("Rename") !== null, then: () => click(item("Rename")) },
            { what: "the field in it", until: () => ready(), then: () => { type("Trips"); key(Qt.Key_Escape) } },
            { what: "Esc closes only the field", until: () => closed(), then: () => {
                check(row("Travel") !== null, "the panel stays")
                rightClick("Travel")
            } },
            { what: "the menu again", until: () => item("Rename") !== null, then: () => click(item("Rename")) },
            { what: "the field once more", until: () => ready(), then: () => {
                type("Trips")
                events.mouseClick(test, test.width - 20, test.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
            } },
            { what: "a press beside the panel saves", until: () => folderRow("Trips") !== null && renaming.field === null && !shell.panelShown, then: () => renaming.start(work.id, folderRow("Trips")) },
            { what: "the closed panel opens with the field", until: () => ready() && shell.panelShown, then: () => key(Qt.Key_Escape) },
            { what: "only the field closes", until: () => closed() && focused() === "Trips", then: () => {
                check(shell.panelShown, "the panel stays")
                shell.toggleSidebar()
            } },
            { what: "the panel closes", until: () => !shell.panelShown, then: () => test.width = 800 },
            { what: "a narrow window", until: () => shell.compact, then: () => shell.focusFolders() },
            { what: "the page of the folders", until: () => shell.page === 0 && calm() && row("Trips") !== null, then: () => rightClick("Trips") },
            { what: "its menu there", until: () => item("Rename") !== null, then: () => click(item("Rename")) },
            { what: "the field on the page", until: () => ready(), then: () => { type("Voyages"); key(Qt.Key_Return) } },
            { what: "the name on the page", until: () => closed() && row("Voyages") !== null && focused() === "Voyages", then: () => {
                is(shell.page, 0, "the page stays")
                rightClick("Clients")
            } },

            // Another device deletes the folder.
            { what: "the menu of Clients", until: () => item("Rename") !== null, then: () => click(item("Rename")) },
            { what: "the field of Clients", until: () => ready(), then: () => { type("Customers"); leave("Clients") } },
            { what: "it says so", until: () => note() !== "", then: () => {
                is(note(), "This folder was deleted on another device. The new name is not saved.", "the note")
                is(field()?.text, "Customers", "the field stays")
                key(Qt.Key_Return)
            } },
            { what: "Enter closes it", until: () => closed() && row("Clients") === null, then: () => {
                check(!shell.toast.visible, "no toast")
                hold()
                rightClick("Voyages")
            } },

            // The server says it first: the list still has the folder.
            { what: "the menu of Voyages", until: () => item("Rename") !== null, then: () => click(item("Rename")) },
            { what: "the field of Voyages", until: () => ready(), then: () => {
                type("Tours")
                key(Qt.Key_Return)
                renaming.answer(sent[0].ask, -1, "gone", "")
            } },
            { what: "the server does not have it", until: () => note() !== "", then: () => {
                is(note(), "This folder was deleted on another device. The new name is not saved.", "the note")
                is(field().text, "Tours", "the typed name stays")
                key(Qt.Key_Return)
            } },
            { what: "Enter does not ask again", until: () => closed(), then: () => is(sent.length, 1, "one request") }
        ]
    }
}
