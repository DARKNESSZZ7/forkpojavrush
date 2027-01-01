import QtQuick
import QtQuick.Templates as T
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A person deletes folders in Trash for good: the menu, the key and
// the palette, the question with the numbers from the server and what it says when there are none, the
// row that goes at once, and the folder that comes back. The demo has no folder in Trash, so the test
// puts some there and gives the answers.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var removing: shell?.folderRemoving ?? null
    readonly property var dialog: removing?.dialog ?? null
    readonly property var center: workspace.item?.commandPalette ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    readonly property string provider: work?.provider ?? ""
    // The questions for the numbers, [ask, account, folder], and the yeses.
    property var asked: []
    property var sent: []
    property var stored: null
    // The list of the server: `names` are in Trash, and the ones of `gone` are nowhere.
    function list(names, gone = []) {
        shell.nav = Object.assign({}, stored, { accounts: stored.accounts.map(a => {
            if (a.name !== "Work") return a
            const rows = a.rows.slice()
            const cut = name => {
                const from = rows.findIndex(r => r.label === name)
                let to = from + 1
                while (rows[to]?.depth > rows[from].depth) ++to
                return rows.splice(from, to - from)
            }
            for (const name of names) {
                const branch = cut(name), root = branch[0]
                const moved = branch.map(r => Object.assign({}, r, {
                    depth: r.depth - root.depth + 1, parent: r === root ? "trash" : r.parent, count: 0, inTrash: true,
                    menu: [{ id: "deleteForever", folders: [r.id] }] }))
                rows.splice(rows.findIndex(r => r.key === "trash") + 1, 0, ...moved)
            }
            gone.forEach(cut)
            return Object.assign({}, a, { rows })
        }) })
    }
    function button(text) { return all(dialog.contentItem, c => c.text === text && c.clicked !== undefined)[0] ?? null }
    function says() { return dialog.body.trim() }
    function opened() { return dialog?.opened && button("Cancel").activeFocus }
    function last() { return asked[asked.length - 1] }
    function answer(folders, emails, kind = "", reason = "") { MailService.folderContents(last()[0], folders, emails, kind, reason) }
    function online(on) { removing.sidebarState.offlineAccounts = on ? [] : [work.id] }
    function calmed() { return calm() && items().length === 0 && !(dialog?.visible ?? false) }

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
    function items() { return all(test.T.Overlay.overlay, item => item.triggered !== undefined && item.checkable !== undefined) }
    function item(text) { return items().find(item => item.text === text) ?? null }
    function toast(text) { return shell.toast.visible && shell.toast.message === text }
    function press(action) { click(all(shell.toast.contentItem, c => c.text === action)[0]) }
    function at(name) { return work.rows.find(r => r.label === name) ?? null }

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
            { what: "the demo", until: () => work !== null && at("Signed") !== null, then: () => {
                removing.count = (...question) => { asked = asked.concat([question]) }
                removing.send = ask => { sent = sent.concat(ask) }
                stored = shell.nav
                shell.openAccounts = {}
                list(["Invoices", "Travel"])
                shell.setBranches(work.id, ["trash", String(at("Invoices").id)], true)
                shell.goAccount(shell.nav.accounts.indexOf(work))
            } },
            { what: "folders in Trash", until: () => calm() && row("2026") !== null, then: () => tap("2026") },
            { what: "the folder in Invoices", until: () => shell.mailboxTitle === "2026" && !shell.threads.folderLoading, then: () => {
                shell.focusFolders()
                rightClick("Invoices")
            } },

            // The question.
            { what: "the menu", until: () => item("Delete forever…") !== null, then: () => {
                is(item("Delete folder"), null, "it is in Trash already")
                check(item("Delete forever…").danger, "in red")
                is(item("Delete forever…").kbd, "Delete", "its key")
                click(item("Delete forever…"))
            } },
            { what: "the question, at once", until: () => opened(), then: () => {
                is(dialog.title, "Delete “Invoices” forever?", "the title")
                is(says(), "Asking " + provider + " for the number of emails…", "it asks the server")
                is(last().slice(1).join(), [work.id, at("Invoices").id].join(), "the folder")
                check(!button("Delete forever").enabled, "the red button waits for the numbers")
                key(Qt.Key_Return, Qt.ControlModifier)
                check(dialog.opened, "Ctrl Enter waits too")
                const height = dialog.height
                answer(3, 1204)
                is(says(), "3 folders and 1,204 emails will be removed from Work and cannot be restored.", "the numbers")
                is(dialog.height, height, "the dialog keeps its height")
                check(button("Delete forever").enabled, "the red button works")
                answer(1, 1)
                is(says(), "The folder and 1 email will be removed from Work and cannot be restored.", "one email")
                answer(1, 0)
                is(says(), "The folder will be removed from Work and cannot be restored.", "no email")
                answer(2, 0)
                is(says(), "2 folders will be removed from Work and cannot be restored.", "no email in two folders")
                MailService.folderContents(last()[0] - 1, 9, 9, "", "")
                is(says(), "2 folders will be removed from Work and cannot be restored.", "a late answer says nothing")
                key(Qt.Key_Return)
            } },
            { what: "Enter is not a yes", until: () => calmed(), then: () => {
                is(sent.length, 0, "nothing was deleted")
                check(row("Invoices") !== null, "the folder stays")
                tree().focusLine(lines().find(l => l.text === "Invoices").line.id)
                key(Qt.Key_Delete)
            } },

            // No numbers, so no delete.
            { what: "the question from the key", until: () => opened(), then: () => {
                answer(-1, -1, "refused", "Too many requests.")
                is(says(), "Hyperbox cannot delete Invoices. Too many requests.", "a refusal")
                is(button("Delete forever"), null, "no red button")
                const before = asked.length
                click(button("Try again"))
                is(asked.length, before + 1, "it asks again")
                check(dialog.visible, "the dialog stays")
                answer(-1, -1, "later")
                is(says(), provider + " did not give the number of emails.", "no answer")
                answer(-1, -1, "offline")
                is(says(), "Hyperbox could not reach " + provider + ". Check your internet connection.", "no connection")
                answer(-1, -1, "gone")
                is(says(), "Invoices was deleted on another device.", "no folder")
                check(button("Close") !== null && button("Delete forever") === null, "only Close")
                answer(-1, -1, "signIn")
                is(says(), "Sign in to " + provider + " to delete Invoices.", "no sign-in")
                answer(2, 40)
                online(false)
                is(says(), "Connect to the internet to delete a folder forever.", "offline in the dialog")
                check(!button("Delete forever").enabled, "the red button is off")
                online(true)
                is(asked.length, before + 2, "back online, it asks again")
                is(says(), "Asking " + provider + " for the number of emails…", "the old numbers are gone")
                key(Qt.Key_Return, Qt.ControlModifier)
                is(sent.length, 0, "no yes without numbers")
                key(Qt.Key_Escape)
            } },
            { what: "Esc", until: () => calmed(), then: () => { online(false); rightClick("Invoices") } },
            { what: "the menu, offline", until: () => item("Delete forever…") !== null, then: () => {
                check(!item("Delete forever…").enabled, "it is off")
                key(Qt.Key_Escape)
            } },
            { what: "no menu", until: () => calmed(), then: () => {
                tree().focusLine(lines().find(l => l.text === "Invoices").line.id)
                key(Qt.Key_Delete)
                check(toast("Connect to the internet to delete a folder forever"), "the key says why: " + shell.toast.message)
                online(true)
                key(Qt.Key_Delete)
            } },

            // The yes, with a folder inside it on screen.
            { what: "the question again", until: () => opened(), then: () => { answer(2, 40); click(button("Delete forever")) } },
            { what: "the folders are gone at once", until: () => calmed() && row("Invoices") === null, then: () => {
                is(row("2026"), null, "with the folder inside")
                is(sent.join(), String(last()[0]), "the yes is about these numbers")
                check(toast("Deleting Invoices…"), "the toast: " + shell.toast.message)
                is(shell.mailbox, "inbox", "the Inbox opens")
                is(focused(), "Inbox", "with the focus")
                check(at("Invoices") !== null, "the list still has it")
                MailService.folderDeletedForever(sent[0], "", "", "[]")
                // Other news comes before the new list.
                list(["Invoices", "Travel"])
            } },
            { what: "it does not come back", until: () => calmed(), then: () => {
                is(row("Invoices"), null, "no row")
                list(["Travel"], ["Invoices"])
                is(removing.sidebarState.removed.length, 0, "the list is without it")
            } },

            // Something came into it: it is there again.
            { what: "the list without it", until: () => calmed() && row("Travel") !== null, then: () => {
                shell.toast.dismiss()
                list(["Invoices", "Travel"])
                MailService.folderStays(JSON.stringify({ account: work.id, folder: at("Invoices").id, name: "Invoices", provider: "Outlook", refused: false }))
            } },
            { what: "it is back, and a toast says it", until: () => calmed() && row("Invoices") !== null && toast("Hyperbox did not delete Invoices"), then: () => {
                is(shell.mailbox, "inbox", "the view stays")
                MailService.folderStays(JSON.stringify({ account: work.id, folder: at("Invoices").id, name: "Invoices", provider: "Outlook", refused: true }))
                check(toast("Outlook did not delete Invoices"), "a refusal: " + shell.toast.message)
                press("Try again")
            } },
            { what: "Try again asks first", until: () => opened(), then: () => {
                is(sent.length, 1, "nothing was sent")
                answer(2, 1)
                key(Qt.Key_Return, Qt.ControlModifier)
            } },
            { what: "it goes again", until: () => calmed() && row("Invoices") === null, then: () => {
                is(sent.length, 2, "the yes")
                MailService.folderDeletedForever(sent[1], "later", "", "[]")
                check(toast("Hyperbox did not delete Invoices"), "it could not start: " + shell.toast.message)
            } },
            { what: "it is back again", until: () => calmed() && row("Invoices") !== null, then: () => {
                shell.toast.dismiss()
                tap("Travel")
            } },

            // The palette, for the folder on screen.
            { what: "Travel", until: () => shell.mailboxTitle === "Travel" && !shell.toast.visible && !shell.threads.folderLoading, then: () => key(Qt.Key_K, Qt.ControlModifier) },
            { what: "the palette", until: () => center.visible, then: () => type("delete travel") },
            { what: "has the command", until: () => center.items.some(i => i.label === "Delete Travel forever…"), then: () => key(Qt.Key_Return) },
            { what: "its question", until: () => !center.visible && opened(), then: () => {
                is(dialog.title, "Delete “Travel” forever?", "the title")
                // Another device deletes the folder.
                list(["Invoices"], ["Travel"])
            } },
            { what: "no question about a folder that is gone", until: () => calmed(), then: () => is(sent.length, 2, "nothing was sent") }
        ]
    }
}
