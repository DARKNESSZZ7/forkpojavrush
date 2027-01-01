// env: HYPERBOX_DEMO_STATE=old-mail
import QtQuick
import QtQuick.Templates as T
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A person marks all the mail of a folder as read: the menu of each
// kind of row and its reasons, the palette, the key, the toast and its Undo, what an answer of the
// server says, the Unified Inbox, and a narrow window. The server has far more unread mail than this
// computer, and is slow.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property int timeout: 60000
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var center: workspace.item?.commandPalette ?? null
    readonly property var reading: shell?.folderReading ?? null
    readonly property var changes: shell?.largeChanges ?? null
    readonly property var list: shell?.listPane ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    readonly property string provider: work?.provider ?? ""
    readonly property string label: "Mark all as read"
    readonly property string connect: "Connect to the internet to mark all mail as read"
    // What a server of the test was asked.
    property var asked: []
    property var send: null
    property int before: 0

    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }
    function all(item, match, out = []) {
        if (!item || !item.visible) return out
        if (match(item)) out.push(item)
        for (const child of item.children) all(child, match, out)
        return out
    }
    function click(item, button = Qt.LeftButton) { events.mouseClick(item, Math.min(60, item.width / 2), item.height / 2, button, Qt.NoModifier, -1) }
    function key(code, modifiers = Qt.NoModifier) { events.keyClick(code, modifiers, -1) }
    function type(text) { for (const letter of text) events.keyClickChar(letter, Qt.NoModifier, -1) }
    function tree() { return all(shell, item => item.places !== undefined && item.lines !== undefined)[0] ?? null }
    function row(text) { return all(tree(), item => item.line !== undefined && item.turn !== undefined && item.parent.run >= 0).find(item => item.text === text) ?? null }
    function items() { return all(test.T.Overlay.overlay, item => item.triggered !== undefined && item.checkable !== undefined) }
    function item() { return items().find(i => i.text === label) ?? null }
    function fits() {
        const card = shell.toast.contentItem, left = card.mapToItem(null, 0, 0).x
        return left >= 0 && left + card.width <= test.width
    }
    function toast(text) { return shell.toast.visible && shell.toast.message === text }
    function place(key) { return work?.rows.find(r => r.key === key) ?? null }
    function folder(name) { return work?.rows.find(r => r.label === name) ?? null }
    function listed(name) { return shell.mailboxTitle === name && !shell.threads.folderLoading && shell.threads.threadCount > 0 }
    function offline(...accounts) { reading.sidebarState.offlineAccounts = accounts.map(a => a.id) }
    function hold() { asked = []; reading.send = (...question) => { asked = question } }
    // What the server says about the folders of the last question: [emails, kind] for each.
    function answer(undo, ...ends) {
        MailService.foldersRead(asked[0], JSON.stringify(asked[1].map(([account, folder], i) =>
            ({ account, folder, emails: ends[i][0], kind: ends[i][1] ?? "", reason: "" }))), undo)
    }
    function footer() { return list.footerStart }

    TestEvent { id: events }
    Loader {
        id: workspace
        anchors.fill: parent
        sourceComponent: RailedShell { Component.onCompleted: shell.sidebarExpanded = true }
    }

    StepDriver {
        id: driver
        windows: shell?.readerWindows ?? []
        timeout: 9000
        steps: [
            { what: "the demo", until: () => work !== null && place("inbox")?.reads, then: () => {
                shell.goAccount(shell.nav.accounts.indexOf(work))
                shell.go(work.id, "inbox")
            } },
            { what: "its inbox", until: () => listed("Inbox"), then: () => MailService.markThreads(JSON.stringify([0, 1].map(row => shell.threads.threadId(row))), "unread") },
            { what: "two unread emails", until: () => place("inbox").unread === 2, then: () => shell.toast.dismiss() },

            // The menus.
            { what: "the inbox", until: () => listed("Inbox") && row("Inbox") !== null, then: () => {
                const without = work.rows.filter(r => !r.reads).map(r => r.key)
                check(["starred", "drafts"].every(key => without.includes(key)), "no item for Starred and Drafts: " + without.join())
                check(["inbox", "sent", "spam", "trash"].every(key => place(key)?.reads), "an item for each other mailbox")
                hold()
                click(row("Inbox"), Qt.RightButton)
            } },
            { what: "the menu of the inbox", until: () => items().length > 0, then: () => {
                is(items()[0].text, label, "the first item")
                check(item().enabled, "it works")
                key(Qt.Key_Escape)
            } },
            { what: "it is closed", until: () => items().length === 0, then: () => click(row("Drafts"), Qt.RightButton) },
            { what: "no menu, or one without it", until: () => true, then: () => {
                is(item(), null, "Drafts")
                key(Qt.Key_Escape)
                click(row("Spam"), Qt.RightButton)
            } },
            { what: "the menu of Spam", until: () => items().length > 1, then: () => {
                is(items()[0].text, label, "the first item")
                is(items()[items().length - 1].text, "Empty Spam…", "the last item")
                key(Qt.Key_Escape)
            } },
            { what: "offline", until: () => items().length === 0, then: () => {
                offline(work)
                click(row("Inbox"), Qt.RightButton)
            } },
            { what: "the menu, offline", until: () => item() !== null, then: () => {
                check(!item().enabled, "it is off")
                is(item().reason, connect + ".", "the reason")
                key(Qt.Key_Escape)
            } },
            { what: "the reasons", until: () => items().length === 0, then: () => {
                offline()
                const inbox = place("inbox"), none = Object.assign({}, inbox, { unread: 0 })
                is(reading.off(work.id, none), "All mail in this folder is read.", "no unread mail")
                is(reading.off(work.id, Object.assign({}, inbox, { problem: "Gmail did not open this folder" })), "Gmail did not open this folder.", "a folder with an error")
                is(reading.off(work.id, inbox), "", "unread mail")
                const outer = work.rows.find((r, i) => r.reads && work.rows[i + 1]?.depth > r.depth && work.rows[i + 1].unread > 0)
                check(outer !== undefined, "a folder that holds one with unread mail")
                is(reading.off(work.id, Object.assign({}, outer, { unread: 0 })), "The unread mail is in a folder inside this one.", "a folder inside")

                // The click, and what the server can say.
                click(row("Inbox"), Qt.RightButton)
            } },
            { what: "the menu again", until: () => item() !== null, then: () => {
                before = place("inbox").unread
                click(item())
            } },
            { what: "the quiet sign", until: () => toast("Marking all as read in Inbox…"), then: () => {
                is(asked[1].join(), [work.id, place("inbox").reads.folders[0]].join(), "the question")
                is(place("inbox").unread, before, "no number changed yet")
                is(reading.off(work.id, place("inbox")), "Hyperbox is marking this mail as read.", "no second question")
                answer(7, [4812])
                check(toast("Marked all as read in Inbox"), "the toast: " + shell.toast.message)
                is(shell.toast.action, "Undo", "its button")
                is(reading.off(work.id, place("inbox")), "", "it works again")

                reading.start(work.id, place("inbox"))
                answer(0, [0])
                check(toast("All mail in Inbox is read"), "nothing was unread: " + shell.toast.message)
                is(shell.toast.action, "", "no Undo")
                for (const [kind, words, again] of [
                    ["offline", connect, "Try again"],
                    ["signIn", "Sign in to " + provider + " to mark all mail as read", "Try again"],
                    ["gone", "Inbox was deleted on another device", ""],
                    ["refused", provider + " did not mark the mail in Inbox as read", "Try again"]
                ]) {
                    reading.start(work.id, place("inbox"))
                    answer(0, [-1, kind])
                    check(toast(words), kind + ": " + shell.toast.message)
                    is(shell.toast.tone, "error", kind)
                    is(shell.toast.action, again, kind)
                }
                const last = asked[0]
                all(shell.toast.contentItem, c => c.text === "Try again")[0].clicked()
                check(asked[0] > last, "Try again asks again")
                // An answer to an older question says nothing.
                MailService.foldersRead(last, "[]", 9)
                check(!toast("Marked all as read in Inbox"), "a late answer")
                answer(0, [0])
            } },
            { what: "the toast of the new answer", until: () => toast("All mail in Inbox is read"), then: () => {
                // What the server did not take at the end.
                const end = { id: 1, account: work.id, folder: place("inbox").reads.folders[0], kind: "read", to: "", emails: 500, done: 286, refused: 214, beforeStart: true }
                MailService.largeChangeEnded(JSON.stringify(end))
                check(toast(provider + " did not mark 214 emails as read"), "refused: " + shell.toast.message)
                is(shell.toast.action, "Try again", "its button")
                MailService.largeChangeEnded(JSON.stringify(Object.assign(end, { done: 499, refused: 1 })))
                check(toast(provider + " did not mark 1 email as read"), "one refused: " + shell.toast.message)
                shell.toast.dismiss()

                // The key, for the mailbox on screen and for the row with the focus.
                Keymap.add("folders.markAllRead", "Ctrl+Alt+U", false)
                asked = []
                list.listView.forceActiveFocus()
                key(Qt.Key_U, Qt.ControlModifier | Qt.AltModifier)
                is(asked[1]?.join(), [work.id, place("inbox").reads.folders[0]].join(), "the key, for the list")
                answer(0, [0])
                reading.sidebarState.openAround(work.id, folder("Contracts").id)
                check(shell.folderPanel.focusOn(work.id, folder("Contracts").id), "the row of Contracts")
            } },
            { what: "the focus on a folder", until: () => shell.folderPanel.focusRow?.row?.label === "Contracts", then: () => {
                asked = []
                key(Qt.Key_U, Qt.ControlModifier | Qt.AltModifier)
                is(asked[1]?.join(), [work.id, folder("Contracts").id].join(), "the key, for the folder")
                check(shell.folderPanel.focusRow?.row?.label === "Contracts", "the focus stays")
                answer(0, [0])
                shell.toast.dismiss()

                // From here the demo's server answers.
                reading.send = send
                changes.showAfter = 0
                key(Qt.Key_K, Qt.ControlModifier)
            } },
            { what: "the palette", until: () => center.visible, then: () => type("mark all as read") },
            { what: "has the command", until: () => center.items.some(i => i.label === "Mark all as read in Inbox"), then: () => key(Qt.Key_Return) },
            { what: "the numbers go when the server has answered", until: () => toast("Marked all as read in Inbox") && place("inbox").unread === 0, then: () => {
                check(listed("Inbox"), "the list stays")
                is(reading.off(work.id, place("inbox")), "All mail in this folder is read.", "the item is off now")
            } },
            { what: "the footer", until: () => changes.kind === "runs" && changes.front.done > 0, then: () => {
                check(/^Marking 4,8\d\d emails as read…$/.test(footer()), "what runs: " + footer())
                check(list.footerEnd.endsWith(" done"), "how far: " + list.footerEnd)
                shell.go(work.id, "spam")
            } },
            { what: "another folder", until: () => listed("Spam"), then: () => {
                check(footer().endsWith(" emails as read in Inbox…"), "the footer names the folder: " + footer())
                shell.go(work.id, "inbox")
            } },
            { what: "the inbox again", until: () => listed("Inbox"), then: () => {
                list.listView.forceActiveFocus()
                key(Qt.Key_Z)
            } },
            { what: "Z brings back the unread mail", until: () => place("inbox").unread === before, then: () => {
                check(!shell.toast.visible || shell.toast.tone !== "error", "no error: " + shell.toast.message)
            } },
            { what: "the work is over", timeout: 15000, until: () => changes.kind !== "runs", then: () => {
                is(place("inbox").unread, before, "still unread")

                // The Unified Inbox.
                changes.showAfter = 60000
                hold()
                shell.go(-1, "inbox")
            } },
            { what: "the Unified Inbox", until: () => listed("Unified Inbox"), then: () => {
                reading.run(-1, null, "palette")
                check(asked[1]?.length > 1, "the inbox of each account: " + JSON.stringify(asked[1]))
                answer(8, ...asked[1].map(() => [5]))
                check(toast("Marked all as read in the Unified Inbox"), "one toast: " + shell.toast.message)
                is(shell.toast.action, "Undo", "one Undo")
                reading.start(-1, null)
                answer(8, ...asked[1].map((_, i) => i ? [5] : [-1, "offline"]))
                const first = shell.nav.accounts.find(a => a.id === asked[1][0][0]).name
                check(toast("Marked all as read in the Unified Inbox. " + first + " is offline."), "one is offline: " + shell.toast.message)
                is(shell.toast.action, "Undo", "the Undo of the others")
                reading.start(-1, null)
                answer(8, ...asked[1].map((_, i) => i ? [-1, "offline"] : [-1, "refused"]))
                check(shell.toast.message.endsWith(" accounts did not change."), "more than one: " + shell.toast.message)
                reading.start(-1, null)
                answer(0, ...asked[1].map(() => [-1, "refused"]))
                check(toast("Hyperbox could not mark the mail in the Unified Inbox as read"), "none: " + shell.toast.message)
                offline(...shell.nav.accounts)
                is(reading.off(-1, null), connect + ".", "all offline")
                offline()
                reading.send = send
                reading.start(-1, null)
            } },
            { what: "all the inboxes", until: () => toast("Marked all as read in the Unified Inbox") && reading.off(-1, null) !== "", then: () => {
                is(shell.nav.accounts.filter(a => a.unified !== false).reduce((n, a) => n + (a.rows.find(r => r.key === "inbox")?.unread ?? 0), 0), 0, "no unread mail")
                is(reading.off(-1, null), "All mail in the Unified Inbox is read.", "the item is off now")
                all(shell.toast.contentItem, c => c.text === "Undo")[0].clicked()
            } },
            { what: "one Undo for all", until: () => place("inbox").unread === before && reading.off(-1, null) === "", then: () => {
                // A narrow window: the panel is a drawer.
                hold()
                shell.toast.dismiss()
                shell.goAccount(shell.nav.accounts.indexOf(work))
                shell.go(work.id, "inbox")
                test.width = 480
            } },
            { what: "a narrow window", until: () => shell.compact && listed("Inbox"), then: () => {
                reading.run(work.id, place("inbox"), "palette")
                answer(0, [-1, "refused"])
            } },
            { what: "its toast", until: () => shell.toast.visible, then: () => {
                check(fits(), "the toast fits")
                check(all(shell.toast.contentItem, c => c.text === "Try again").length > 0, "its button: " + shell.toast.message)
                // The page of the folders is narrower than the list.
                shell.page = 0
                reading.start(-1, null)
                answer(8, ...asked[1].map((_, i) => i ? [5] : [-1, "offline"]))
            } },
            { what: "the long toast", until: () => shell.toast.visible && shell.toast.message.endsWith(" is offline."), then: () => {
                check(fits(), "the long toast fits: " + shell.toast.message)
                check(shell.toast.contentItem.height > 40, "on two lines")
            } }
        ]
    }
    Connections {
        target: workspace
        function onLoaded() { test.send = test.reading.send }
    }
}
