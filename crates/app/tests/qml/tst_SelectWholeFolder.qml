// env: HYPERBOX_DEMO_STATE=old-mail-more
import QtQuick
import QtQuick.Templates as T
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A person selects all mail of a folder, also the mail that is only on
// the server: the offer and its link, a list that they stop, the words of the line, the bar and the
// reader, one thread that stays out, each action, and what an answer of the server says. The server
// has far more mail than this computer, and is slow.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property int timeout: 90000
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var whole: shell?.wholeSelection ?? null
    readonly property var threads: shell?.threads ?? null
    readonly property var changes: shell?.largeChanges ?? null
    readonly property var list: shell?.listPane ?? null
    readonly property var actions: shell?.readerActions ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    readonly property string provider: work?.provider ?? ""
    readonly property string connect: "Connect to the internet to select all mail."
    // What a server of the test was asked: [ask, kind, to, leaves].
    property var asked: []
    property var change: null
    property int emails: 0
    property int rows: 0
    property real out: -1
    property real other: -1
    property real since: 0

    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }
    function all(item, match, out = []) {
        if (!item || !item.visible) return out
        if (match(item)) out.push(item)
        for (const child of item.children) all(child, match, out)
        return out
    }
    function click(item) { events.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1) }
    function key(code, modifiers = Qt.NoModifier) { events.keyClick(code, modifiers, -1) }
    function toast(text) { return shell.toast.visible && shell.toast.message === text }
    function number(n) { return n.toLocaleString(Format.locale, "f", 0) }
    function line() { return all(list, c => c.objectName === "selectAllOffer")[0] ?? null }
    function link() { return all(line(), c => c.objectName === "selectAllLink")[0] ?? null }
    function says(text) { return all(shell, c => c.text === text).length > 0 }
    function button(text) { return all(whole.dialog.contentItem, c => c.text === text && c.clicked !== undefined)[0] ?? null }
    function item(id) {
        for (let i = 0; actions.menu.visible && i < actions.menu.count; i++)
            if (actions.menu.itemAt(i).entry?.id === id) return actions.menu.itemAt(i).entry
        return null
    }
    function listed(name) { return shell.mailboxTitle === name && threads.threadCount > 0 && list.listView.count > 0 }
    function checkAll() {
        list.listView.forceActiveFocus()
        key(Qt.Key_A, Qt.ControlModifier)
    }
    function offline(...accounts) { whole.sidebarState.offlineAccounts = accounts.map(a => a.id) }
    function hold() { whole.change = (...question) => { asked = question } }
    function inbox() { return work.rows.find(r => r.key === "inbox").reads.folders[0] }
    // What the server says about the Inbox of Work: how many emails, or why not.
    function answer(emails, undo = 0, kind = "", reason = "") {
        threads.wholeChanged(asked[0], JSON.stringify([{ account: work.id, folder: inbox(), emails, kind, reason }]), undo, "[]")
    }
    function listAnswer(...ends) {
        whole.asked = { ask: 9000, name: whole.name, unified: whole.unified }
        threads.wholeListed(9000, JSON.stringify(ends.map(([account, emails, kind]) => ({ account, folder: 1, emails, kind: kind ?? "", reason: "" }))))
    }

    TestEvent { id: events }
    Loader {
        id: workspace
        anchors.fill: parent
        sourceComponent: RailedShell {}
    }

    StepDriver {
        id: driver
        windows: shell?.readerWindows ?? []
        timeout: 12000
        steps: [
            { what: "the demo", until: () => work !== null && test.Window.active, then: () => shell.go(-1, "inbox") },
            { what: "the Unified Inbox", until: () => listed("Unified Inbox") && list.listView.count >= 50, then: () => {
                is(line(), null, "no line without a selection")
                checkAll()
            } },

            // The offer.
            { what: "all loaded threads", until: () => line() !== null && link() !== null, then: () => {
                is(line().text, "All " + list.listView.count + " threads in view are selected.", "the line")
                // The server has more than this computer knows of.
                is(link().text, "Select all in Unified Inbox", "the link, with no number")
                threads.toggleChecked(1)
                is(line(), null, "no line when a row is unchecked")
                threads.toggleChecked(1)
                offline(...shell.nav.accounts)
                check(line() !== null && !link().enabled, "offline it is off")
                is(line().off, connect, "why")
                offline()
                check(link().enabled, "it works again")
                click(link())
            } },
            { what: "the quiet sign", until: () => link()?.text === "Selecting all in Unified Inbox…", then: () => {
                check(threads.listingWhole, "the list is on its way")
                check(list.listView.activeFocus, "the list has the keys")
                key(Qt.Key_Escape)
                check(!threads.listingWhole && threads.checkedCount === 0, "Esc stops it")
                since = Date.now()
            } },
            { what: "the late answer", until: () => Date.now() - since > 1500, then: () => {
                is(threads.checkedCount, 0, "it selects nothing")
                is(whole.whole, null, "nor the folder")
                checkAll()
            } },
            { what: "the offer again", until: () => link() !== null, then: () => {
                link().forceActiveFocus(Qt.TabFocusReason)
                key(Qt.Key_Return)
                check(threads.listingWhole, "Enter on the link")
                check(shell.showSummary, "and no thread opens")
            } },

            // All of it.
            { what: "the whole Unified Inbox", until: () => whole.whole !== null, then: () => {
                emails = threads.checkedCount
                check(emails > 9600, "the mail of each account: " + emails)
                is(line().text, "All " + number(emails) + " emails in Unified Inbox are selected.", "the line")
                is(link().text, "Clear selection", "the link")
                check(all(shell.actionBar.contentItem, c => c.text === number(emails) + " selected").length > 0, "the bar")
                check(says(number(emails) + " emails selected"), "the reader")
                check(shell.selectionDetail(shell.selection).startsWith("Every email in the Unified Inbox, from "), "its words: " + shell.selectionDetail(shell.selection))
                is(shell.actionBar.moveBlocked, "Pick threads from one account to move them.", "no move")
                check(shell.selection.ids.length < 30, "the ids are not in the text")
                rows = list.listView.count
                threads.loadMore()
            } },
            { what: "the checks of older rows", until: () => list.listView.count > rows
                && threads.isChecked(threads.threadId(list.listView.count - 1)), then: () => {
                is(threads.checkedCount, emails, "the number is the same")
                click(link())
                is(threads.checkedCount, 0, "Clear selection")
                check(list.listView.activeFocus, "the list has the keys")

                // One account is offline, or does not answer.
                listAnswer([work.id, -1, "offline"], [2, 5])
                check(toast("Work is offline and not in the selection"), "one is offline: " + shell.toast.message)
                listAnswer([work.id, -1, "refused"], [2, 5])
                check(toast("Work is not in the selection"), "one refused: " + shell.toast.message)
                shell.go(work.id, "inbox")
            } },

            // One folder.
            { what: "the Inbox of Work", until: () => listed("Inbox"), then: () => checkAll() },
            { what: "its offer", until: () => link() !== null, then: () => {
                is(link().text, "Select all in Inbox · Work", "the link")
                for (const [kind, words, again] of [
                    ["offline", "Connect to the internet to select all mail", "Try again"],
                    ["signIn", "Sign in to " + provider + " to select all mail", "Try again"],
                    ["gone", "Inbox was deleted on another device", ""],
                    ["refused", provider + " did not list the mail in Inbox", "Try again"]
                ]) {
                    listAnswer([work.id, -1, kind])
                    check(toast(words), kind + ": " + shell.toast.message)
                    is(shell.toast.action, again, kind)
                    is(threads.checkedCount, list.listView.count, "the selection is as it was")
                }
                all(shell.toast.contentItem, c => c.text === "Try again")[0].clicked()
                check(threads.listingWhole, "Try again asks again")
            } },
            { what: "the whole Inbox", until: () => whole.whole !== null, then: () => {
                shell.toast.dismiss()
                emails = threads.checkedCount
                rows = list.listView.count
                out = threads.threadId(1)
                other = threads.threadId(2)
                is(line().text, "All " + number(emails) + " emails in Inbox · Work are selected.", "the line")
                is(shell.selectionDetail(shell.selection), "Every email in Inbox, from Work.", "the reader")
                // One thread stays out, and comes back.
                threads.toggleChecked(1)
                check(threads.checkedCount < emails, "fewer emails")
                is(line().text, number(threads.checkedCount) + " emails in Inbox · Work are selected.", "the line says it")
                threads.toggleChecked(1)
                is(threads.checkedCount, emails, "it is back")

                // The menu.
                actions.showSelection(shell.actionBar.contentItem)
            } },
            { what: "its menu", until: () => actions.menu.visible, then: () => {
                is(item("archive")?.reason, "", "Archive works")
                is(item("move")?.reason, "", "Move works")
                is(item("add")?.reason ?? "", item("add") ? "Pick threads in view to add them to a folder." : "", "Add to folder is off")
                check(item("delete") !== null, "Delete")
                key(Qt.Key_Escape)
            } },
            { what: "the menu is closed", until: () => !actions.menu.visible, then: () => {
                check(whole.whole !== null, "the selection stays")
                offline(work)
                is(shell.actionBar.blocked, "Connect to the internet to change all of this mail.", "offline the bar is off")
                hold()
                key(Qt.Key_S)
            } },
            { what: "the reason", until: () => toast("Connect to the internet to change all of this mail."), then: () => {
                is(asked.length, 0, "nothing was asked")
                offline()
                shell.toast.dismiss()
                key(Qt.Key_S)
            } },
            { what: "S stars all of it", until: () => asked.length > 0, then: () => {
                is(asked.slice(1).join(), [shell.selection.starred ? "unstar" : "star", -1, false].join(), "the change")
                answer(1, 7)
                check(/^(Starred|Unstarred) 1 email$/.test(shell.toast.message), "one email: " + shell.toast.message)
                is(shell.toast.action, "Undo", "its Undo")
                check(whole.whole !== null, "the selection stays")
                asked = []
                key(Qt.Key_V)
            } },
            { what: "V opens the picker", until: () => actions.picker.opened, then: () => {
                actions.picker.query = "contracts"
                key(Qt.Key_Return)
            } },
            { what: "a move of all of it", until: () => asked.length > 0, then: () => {
                is(asked[1], "move", "the change")
                check(asked[2] >= 0 && asked[3], "to a folder, and the rows leave")
                is(threads.checkedCount, 0, "nothing is selected any more")
                answer(4812, 7)
                check(toast("Moved 4,812 emails to Contracts"), "the toast: " + shell.toast.message)
                for (const [kind, words] of [
                    ["offline", "Connect to the internet to change all of this mail"],
                    ["signIn", "Sign in to " + provider + " to change all of this mail"],
                    ["later", provider + " did not change the mail in Inbox"]
                ]) {
                    whole.starting = [{ ask: 9001, kind: "archive", to: null, leaves: true, name: "Inbox", place: shell.place, account: work.id }]
                    asked = [9001]
                    answer(-1, 0, kind)
                    check(toast(words), kind + ": " + shell.toast.message)
                    is(shell.toast.tone, "error", kind)
                }
                whole.change = change
                shell.toast.dismiss()
            } },
            { what: "the picker is closed", until: () => !actions.picker.visible, then: () => checkAll() },

            // From here the demo's server answers. One thread stays out.
            { what: "the offer once more", until: () => link() !== null && threads.checkedCount === list.listView.count, then: () => click(link()) },
            { what: "all but one", until: () => whole.whole !== null, then: () => {
                threads.toggleChecked(threads.rowOf(out))
                emails = threads.checkedCount
                changes.showAfter = 0
                key(Qt.Key_E)
            } },
            { what: "the rows leave before the answer", until: () => threads.rowOf(other) < 0, then: () => {
                is(whole.starting.length, 1, "the server works")
                check(threads.rowOf(out) >= 0, "the unchecked thread stays")
            } },
            { what: "archived", until: () => toast("Archived " + number(emails) + " emails"), then: () => {
                is(shell.toast.action, "Undo", "one Undo")
                check(threads.rowOf(other) < 0 && threads.rowOf(out) >= 0, "the list is the same")
            } },
            { what: "the footer", until: () => changes.kind === "runs", then: () => {
                is(list.footerStart, "Archiving " + number(emails) + " emails…", "what runs")
                list.listView.forceActiveFocus()
                key(Qt.Key_Z)
            } },
            { what: "Z brings all of it back", until: () => threads.rowOf(other) >= 0 && list.listView.count >= rows, then: () => shell.go(work.id, "trash") },

            // For good.
            { what: "Trash", until: () => listed("Trash"), then: () => checkAll() },
            { what: "its offer", until: () => link() !== null, then: () => click(link()) },
            { what: "all of Trash", until: () => whole.whole !== null, then: () => {
                emails = threads.checkedCount
                check(shell.actionBar.forever, "the bar says Delete forever")
                key(Qt.Key_Delete)
            } },
            { what: "the question", until: () => whole.dialog?.opened ?? false, then: () => {
                is(whole.dialog.title, "Delete the selected mail forever?", "the title")
                check(!button("Delete forever").enabled, "it waits for the number")
            } },
            { what: "its number", until: () => whole.reply.emails >= 0, then: () => {
                is(whole.dialog.body.split("\n")[0], number(emails) + " emails will be removed from " + provider + " forever.", "the number of the server")
                click(button("Delete forever"))
            } },
            { what: "deleted", until: () => toast("Deleted " + number(emails) + " emails forever"), then: () => {
                is(shell.toast.action, "", "no Undo")
                is(threads.checkedCount, 0, "nothing is selected")
                shell.toast.dismiss()
                shell.go(-1, "inbox")
                test.width = 480
            } },

            // A narrow window.
            { what: "the list in a narrow window", until: () => shell.compact && listed("Unified Inbox") && list.visible, then: () => checkAll() },
            { what: "its line", until: () => link() !== null, then: () => {
                const left = link().mapToItem(line(), 0, 0)
                check(left.x >= 0 && left.x + link().width <= line().width, "the link fits")
                check(left.y + link().height <= line().height, "in the line")
                click(link())
            } },
            { what: "all, in a narrow window", until: () => whole.whole !== null, then: () => {
                shell.go(work.id, "inbox")
                is(threads.checkedCount, 0, "another folder clears it")
                is(whole.whole, null, "all of it")
                shell.toast.dismiss()
            } },
            { what: "the end", until: () => !shell.toast.visible && changes.kind !== "runs", timeout: 30000 }
        ]
    }
    Connections {
        target: workspace
        function onLoaded() { test.change = test.whole.change }
    }
}
