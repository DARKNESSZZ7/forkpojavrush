import QtQuick
import QtQuick.Templates as T
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A person deletes folders in the app: first labels, with the demo's
// provider, then folders that go to Trash, with the answers of the test. The row that goes, the view
// and the focus after it, the toast with Undo, and the deletes that do not go.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var deleting: shell?.folderDeleting ?? null
    readonly property var center: workspace.item?.commandPalette ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    function folderRow(name) { return work?.rows.find(r => r.label === name) ?? null }
    // What Hyperbox was asked, when the test answers, and the undo times that ended.
    property var sent: []
    property var ended: []
    function hold() {
        sent = []
        deleting.send = (ask, account, folder) => { sent = sent.concat({ ask, folder }) }
        deleting.sendBack = (ask, account, deleted) => { sent = sent.concat({ ask, folder: deleted.folder, back: true }) }
    }
    // The answer to the question `i`: the folder is in Trash, or out of it.
    function yes(i) {
        const { ask, folder, back } = sent[i], row = folderRow0(folder)
        if (back) deleting.restored(ask, [[folder, folder]], "")
        else deleting.answer(ask, { folder, name: row.label, parent: row.parent === "" ? null : Number(row.parent), labels: null }, "")
    }
    // The folders in Trash, and the folder list with them there.
    property var stored: null
    function folderRow0(id) { return stored.accounts.find(a => a.name === "Work").rows.find(r => r.id === id) }
    function throwIn(...ids) {
        shell.nav = Object.assign({}, stored, { accounts: stored.accounts.map(a => {
            if (a.name !== "Work") return a
            let rows = a.rows.slice()
            for (const id of ids) {
                const from = rows.findIndex(r => r.id === id), root = rows[from]
                let to = from + 1
                while (rows[to]?.depth > root.depth) ++to
                const branch = rows.splice(from, to - from).map(r => Object.assign({}, r, {
                    depth: r.depth - root.depth + 1, parent: r === root ? "trash" : r.parent, menu: [], count: 0 }))
                rows.splice(rows.findIndex(r => r.key === "trash") + 1, 0, ...branch)
            }
            return Object.assign({}, a, { labels: false, rows })
        }) })
    }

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
    function done() { return calm() && items().length === 0 && deleting.waiting.length === 0 && deleting.back.length === 0 && deleting.landing.length === 0 }
    function at(path) { return work.rows.find(r => r.path.join("/") === path) ?? null }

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
                deleting.endUndo = (account, deleted) => { ended = ended.concat(deleted.labels ?? deleted.groups) }
                shell.openAccounts = {}
                shell.setBranches(work.id, Object.keys(shell.openFolders[work.id]), false)
                shell.setBranches(work.id, [String(at("Invoices").id)], true)
                shell.goAccount(shell.nav.accounts.indexOf(work))
            } },
            { what: "Work", until: () => calm() && row("2026") !== null, then: () => tap("2026") },
            { what: "the folder in Invoices", until: () => shell.mailboxTitle === "2026" && !shell.threads.folderLoading, then: () => rightClick("Sent") },
            { what: "the menu of a special folder", until: () => items().length > 0 || calm(), then: () => {
                is(item("Delete folder"), null, "no delete")
                if (items().length) key(Qt.Key_Escape)
            } },

            // A label: the open folder is inside the one that goes.
            { what: "no menu", until: () => items().length === 0, then: () => shell.focusFolders() },
            { what: "the focus in the panel", until: () => focused() === "2026", then: () => rightClick("Invoices") },
            { what: "the menu of Invoices", until: () => item("Delete folder") !== null, then: () => {
                is(items()[items().length - 1].text, "Delete folder", "the last one")
                check(item("Delete folder").danger, "in red")
                is(item("Delete folder").kbd, "Delete", "its key")
                click(item("Delete folder"))
            } },
            { what: "Invoices is gone", until: () => done() && at("Invoices") === null, then: () => {
                is(at("Invoices/2026"), null, "with the folder inside")
                is(shell.mailbox, "inbox", "the Inbox opens")
                is(shell.scope, work.id, "of the account")
                is(focused(), "Inbox", "with the focus")
                check(toast("Invoices deleted. Its emails stay in All Mail."), "the toast: " + shell.toast.message)
                is(shell.toast.lifetime, 10000, "it stays longer")
                is(ended.length, 0, "the undo time runs")
                press("Undo")
            } },
            { what: "Undo", until: () => done() && at("Invoices/2026") !== null && shell.mailboxTitle === "2026" && focused() === "Invoices", then: () => {
                check(row("2026") !== null, "it is open again")
                check(!shell.toast.visible, "no toast")
                is(ended.length, 0, "no delete went on")
                tap("Travel")
            } },

            // Two with the key, and the focus that goes on. The open folder stays.
            { what: "Travel", until: () => calm() && shell.mailboxTitle === "Travel", then: () => {
                shell.focusFolders()
                tree().key({ key: Qt.Key_Delete, modifiers: 0, text: "", isAutoRepeat: true }, lines().find(l => l.text === "Projects").line.id)
                is(deleting.waiting.length, 0, "a key that is held down deletes nothing more")
                tree().focusLine(lines().find(l => l.text === "Invoices").line.id)
                key(Qt.Key_Delete)
            } },
            { what: "no Invoices", until: () => done() && at("Invoices") === null, then: () => {
                is(shell.mailboxTitle, "Travel", "the open folder stays")
                is(focused(), "Projects", "the next folder has the focus")
                key(Qt.Key_Delete)
            } },
            { what: "no Projects", until: () => done() && at("Projects") === null, then: () => {
                is(focused(), "Travel", "the next one again")
                check(toast("2 folders deleted. Their emails stay in All Mail."), "one toast for both: " + shell.toast.message)
                is(ended.length, 0, "the undo time runs for both")
                key(Qt.Key_Z)
            } },
            { what: "both are back", until: () => done() && at("Invoices") !== null && at("Projects/Website") !== null, then: () => {
                is(shell.mailboxTitle, "Travel", "the view stays")
                is(ended.length, 0, "no delete went on")
                // The person goes somewhere else before Undo.
                deleting.start(work.id, at("Travel").id)
            } },
            { what: "no Travel", until: () => done() && at("Travel") === null, then: () => { shell.go(work.id, "sent"); press("Undo") } },
            { what: "Travel is back", until: () => done() && at("Travel") !== null, then: () => {
                is(shell.mailbox, "sent", "the person stays where they went")
                deleting.start(work.id, at("Travel").id)
            } },
            { what: "no Travel again", until: () => done() && at("Travel") === null, then: () => {
                shell.compose.showToast({ message: "Another toast" })
                is(ended.length, 1, "the undo time ends with the toast")
                shell.toast.dismiss()
                shell.openAccounts = { [work.id]: true }
                shell.go(work.id, "", at("Invoices"))
                shell.focusFolders()
                key(Qt.Key_K, Qt.ControlModifier)
            } },

            // The palette.
            { what: "the palette", until: () => center.visible, then: () => type("delete inv") },
            { what: "its row", until: () => center.items.some(i => i.label === "Delete Invoices"), then: () => key(Qt.Key_Return) },
            { what: "Invoices goes from it", until: () => !center.visible && done() && at("Invoices") === null, then: () => {
                is(shell.mailbox, "inbox", "the Inbox opens")
                press("Undo")
            } },
            { what: "it is back", until: () => done() && at("Invoices") !== null && shell.mailboxTitle === "Invoices", then: () => {
                MailService.folderDeleteRefused(JSON.stringify({ account: work.id, folder: at("Invoices").id, name: "Invoices", provider: "Gmail" }))
                check(toast("Gmail did not delete Invoices"), "a refusal: " + shell.toast.message)
                is(shell.mailboxTitle, "Invoices", "the view stays")
                shell.toast.dismiss()

                // Folders that go to Trash, offline too.
                stored = shell.nav
                throwIn()
                hold()
                deleting.sidebarState.offlineAccounts = [work.id]
                shell.setBranches(work.id, ["trash"], false)
            } },
            { what: "a provider with a Trash", until: () => calm() && !shell.toast.visible && row("2026") !== null, then: () => {
                shell.focusFolders()
                rightClick("Invoices")
            } },
            { what: "its menu", until: () => item("Delete folder") !== null, then: () => { check(item("Delete folder").enabled, "offline too"); click(item("Delete folder")) } },
            { what: "the question", until: () => sent.length === 1, then: () => {
                deleting.start(work.id, at("Invoices").id)
                is(sent.length, 1, "one for each folder")
                throwIn(sent[0].folder)
                yes(0)
            } },
            { what: "it is in Trash", until: () => done() && row("Invoices") === null, then: () => {
                is(shell.mailbox, "inbox", "the Inbox opens")
                is(focused(), "Inbox", "with the focus")
                check(toast("Invoices moved to Trash"), "the toast: " + shell.toast.message)
                is(shell.toast.lifetime, Theme.timing.durationToastLife, "it stays as long as the others")
                deleting.start(work.id, at("Projects").id)
                throwIn(sent[0].folder, sent[1].folder)
                yes(1)
            } },
            { what: "two in Trash", until: () => done() && toast("2 folders moved to Trash"), then: () => {
                is(row("Trash").line.count ?? 0, 0, "no number")
                press("Undo")
                is(sent.length, 3, "one after the other")
                is(sent[2].folder, sent[1].folder, "the last one first")
                yes(2)
                throwIn(sent[0].folder)
                is(sent[3].folder, sent[0].folder, "then the first one")
                yes(3)
                is(shell.mailbox, "inbox", "it is not back yet")
                throwIn()
            } },
            { what: "both are out of Trash", until: () => done() && row("2026") !== null && focused() === "Invoices", then: () => {
                is(shell.mailboxTitle, "Invoices", "the folder is open again")
                deleting.sidebarState.offlineAccounts = []

                // Trash is open: the folder is a row in it, and the focus goes to the next one.
                shell.go(work.id, "sent")
                shell.setBranches(work.id, ["trash"], true)
                tree().focusLine(lines().find(l => l.text === "Invoices").line.id)
                key(Qt.Key_Delete)
                is(sent.length, 5, "the question")
                throwIn(sent[4].folder)
                yes(4)
            } },
            { what: "an open Trash", until: () => done() && row("Invoices").parent.y > row("Trash").parent.y, then: () => {
                is(focused(), "Projects", "the next folder")
                key(Qt.Key_Delete)
            } },
            { what: "Projects does not go", until: () => sent.length === 6, then: () => {
                deleting.answer(sent[5].ask, null, "later")
                check(toast("Hyperbox did not delete Projects"), "the toast: " + shell.toast.message)
                press("Try again")
                is(sent.length, 7, "Try again")
                deleting.answer(sent[6].ask, null, "gone")
            } },

            // Undo that does not go.
            { what: "no toast", until: () => !shell.toast.visible, then: () => {
                deleting.undo({ items: [{ account: work.id, folder: 1, key: "1", name: "Travel", open: [], view: null, focus: false, left: "", deleted: { folder: 1, name: "Travel", parent: null, labels: null } }] })
                deleting.restored(sent[7].ask, [], "exists")
                check(toast("Travel stays in Trash: Work has a folder with this name already"), "a name that came back: " + shell.toast.message)
                press("Open Trash")
                is(shell.mailbox, "trash", "Open Trash")
                MailService.folderStaysInTrash(JSON.stringify({ account: work.id, folder: 1, name: "Travel", parent: at("Clients").id, taken: true, provider: "Outlook" }))
                check(toast("Travel stays in Trash: Clients has a folder with this name already"), "the same from the server: " + shell.toast.message)
                MailService.folderStaysInTrash(JSON.stringify({ account: work.id, folder: 1, name: "Travel", parent: null, taken: false, provider: "Outlook" }))
                check(toast("Outlook did not move Travel out of Trash"), "another reason: " + shell.toast.message)
                deleting.undo({ items: [{ account: work.id, folder: 1, key: "1", name: "Travel", open: [], view: null, focus: false, left: "", deleted: { folder: 1, name: "Travel", parent: null, labels: 4 } }] })
                deleting.restored(sent[8].ask, [], "refused")
                check(toast("Gmail deleted Travel already"), "a label that is gone: " + shell.toast.message)

                // The server refuses later: the folder comes back, and the person stays where they are.
                throwIn()
                shell.toast.dismiss()
            } },
            { what: "all folders", until: () => done() && !shell.toast.visible && row("Invoices") !== null, then: () => {
                deleting.start(work.id, at("Invoices").id)
                throwIn(at("Invoices").id)
                yes(9)
                shell.listPane.forceActiveFocus()
            } },
            { what: "Invoices in Trash", until: () => done() && toast("Invoices moved to Trash"), then: () => {
                MailService.folderDeleteRefused(JSON.stringify({ account: work.id, folder: sent[9].folder, name: "Invoices", provider: "Outlook" }))
                check(toast("Outlook did not delete Invoices"), "the toast: " + shell.toast.message)
                throwIn()
            } },
            { what: "Invoices is back", until: () => done() && row("2026") !== null, then: () => {
                is(shell.mailbox, "trash", "the view stays")
                check(shell.listPane.activeFocus, "the focus stays")
                press("Try again")
                is(sent.length, 11, "Try again")
                deleting.answer(sent[10].ask, null, "gone")

                // A folder of another person, for reading only.
                shell.nav = Object.assign({}, shell.nav, { accounts: shell.nav.accounts.map(a => a.id !== work.id ? a
                    : Object.assign({}, a, { rows: a.rows.map(r => r.label === "Projects" ? Object.assign({}, r, { menu: [{ id: "delete", folders: [] }] }) : r) })) })
            } },
            { what: "a folder for reading only", until: () => done() && !shell.toast.visible, then: () => rightClick("Projects") },
            { what: "its menu, for reading only", until: () => item("Delete folder") !== null, then: () => {
                check(!item("Delete folder").enabled, "off")
                key(Qt.Key_Escape)
            } },
            { what: "no menu of it", until: () => items().length === 0, then: () => {
                tree().focusLine(lines().find(l => l.text === "Projects").line.id)
                key(Qt.Key_Delete)
                check(toast("You can only read this folder"), "the key says why: " + shell.toast.message)
                is(sent.length, 11, "no question")
                throwIn()
                shell.toast.dismiss()
                shell.sidebarExpanded = false
                test.width = 1000
            } },

            // The other two places of the panel: over the list, and a page of its own.
            { what: "a window with the panel over the list", until: () => !shell.docked && !shell.compact && !shell.panelShown && !shell.toast.visible, then: () => shell.focusFolders() },
            { what: "the panel over the list", until: () => calm() && row("Invoices") !== null, then: () => {
                tree().focusLine(lines().find(l => l.text === "Invoices").line.id)
                key(Qt.Key_Delete)
                throwIn(sent[11].folder)
                yes(11)
            } },
            { what: "the next folder in it", until: () => done() && focused() === "Projects", then: () => {
                check(shell.panelShown, "the panel stays")
                press("Undo")
                yes(12)
                throwIn()
            } },
            { what: "the focus in it", until: () => done() && focused() === "Invoices", then: () => shell.toggleSidebar() },
            { what: "the panel closes", until: () => !shell.panelShown, then: () => { test.width = 400; test.height = 640 } },
            { what: "a narrow window", until: () => shell.compact, then: () => shell.focusFolders() },
            { what: "the page of the folders", until: () => shell.page === 0 && !shell.toast.visible && calm() && row("Invoices") !== null, then: () => {
                tree().focusLine(lines().find(l => l.text === "Invoices").line.id)
                key(Qt.Key_Delete)
                throwIn(sent[13].folder)
                yes(13)
            } },
            { what: "the next folder on the page", until: () => done() && focused() === "Projects" && shell.toast.visible, then: () => {
                is(shell.page, 0, "the page stays")
                shell.toast.dismiss()

                // A server that takes no folder into Trash: the question comes first.
                stored = Object.assign({}, stored, { accounts: stored.accounts.map(a => a.name !== "Work" ? a
                    : Object.assign({}, a, { rows: a.rows.map(r => r.label === "Projects" ? Object.assign({}, r, { deleteWay: "groups" }) : r) })) })
                throwIn()
            } },
            { what: "a server without folders in Trash", until: () => done() && !shell.toast.visible && at("Projects")?.deleteWay === "groups", then: () => deleting.start(work.id, at("Projects").id) },
            { what: "the question before the delete", until: () => deleting.dialog?.opened ?? false, then: () => {
                is(deleting.dialog.title, "Delete “Projects”?", "its title")
                is(deleting.dialog.body, "Gmail allows no folders in Trash, so Hyperbox moves only the emails there. The folder and the one inside it are deleted forever.", "its words")
                is(sent.length, 14, "nothing goes yet")
                key(Qt.Key_Return)
            } },
            { what: "Enter cancels", until: () => !deleting.dialog.visible, then: () => {
                is(sent.length, 14, "nothing went")
                deleting.start(work.id, at("Projects").id)
            } },
            { what: "the question again", until: () => deleting.dialog.opened, then: () => deleting.dialog.confirm() },
            { what: "the delete in groups", until: () => !deleting.dialog.visible && sent.length === 15, then: () => {
                throwIn(sent[14].folder)
                deleting.answer(sent[14].ask, { folder: sent[14].folder, name: "Projects", parent: null, labels: null, groups: 7 }, "")
                check(toast("Projects moved to Trash"), "the toast: " + shell.toast.message)
                check(!ended.includes(7), "the undo time runs")
                shell.toast.dismiss()
            } },
            { what: "the end of its undo time", until: () => !shell.toast.visible, then: () => {
                is(ended[ended.length - 1], 7, "the server hears of it now")
                deleting.undo({ items: [{ account: work.id, folder: 1, key: "1", name: "Travel", open: [], view: null, focus: false, left: "", deleted: { folder: 1, name: "Travel", parent: null, labels: null, groups: 7 } }] })
                deleting.restored(sent[15].ask, [], "refused")
                check(toast("Travel is deleted already. Its emails are in Trash."), "too late: " + shell.toast.message)
            } }
        ]
    }
}
