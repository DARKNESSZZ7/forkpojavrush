// env: HYPERBOX_DEMO_STATE=old-mail
import QtQuick
import QtQuick.Templates as T
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A person empties Trash and Spam: the bar, the menu and the palette,
// the question with the number from the server and what it says when there is none, its keys and its
// focus, then the work itself on a slow server that has far more mail than this computer.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property int timeout: 30000
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var center: workspace.item?.commandPalette ?? null
    readonly property var emptying: shell?.folderEmptying ?? null
    readonly property var changes: shell?.largeChanges ?? null
    readonly property var list: shell?.listPane ?? null
    readonly property var dialog: emptying?.dialog ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    readonly property string provider: work?.provider ?? ""
    function placeRow(key) { return work?.rows.find(r => r.key === key) ?? null }
    // What a server of the test was asked.
    property var asked: []
    property var count: null
    property int onServer: 0
    property string told: ""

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
    function type(text) { for (const letter of text) events.keyClickChar(letter, Qt.NoModifier, -1) }
    function tree() { return all(shell, item => item.places !== undefined && item.lines !== undefined)[0] ?? null }
    function row(text) { return all(tree(), item => item.line !== undefined && item.turn !== undefined && item.parent.run >= 0).find(item => item.text === text) ?? null }
    function items() { return all(test.T.Overlay.overlay, item => item.triggered !== undefined && item.checkable !== undefined) }
    function toast(text) { return shell.toast.visible && shell.toast.message === text }
    function bar() { return all(shell, c => c.objectName === "emptyFolderButton")[0] ?? null }
    function button(text) { return all(dialog.contentItem, c => c.text === text && c.clicked !== undefined)[0] ?? null }
    function first() { return dialog.body.split("\n")[0] }
    function second() { return dialog.body.split("\n")[1] }
    function says(...words) { return words.every(text => all(list, c => c.text === text).length > 0) }
    function listed(name) { return shell.mailboxTitle === name && !shell.threads.folderLoading && shell.threads.threadCount > 0 }
    function opened() { return dialog?.opened && button("Cancel").activeFocus }
    function hold() { count = emptying.count; emptying.count = (...question) => { asked = question } }
    function answer(emails, kind = "", reason = "") { MailService.emailsCounted(asked[0], emails, kind, reason) }
    function online(on) { emptying.sidebarState.offlineAccounts = on ? [] : [work.id] }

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
            { what: "the demo", until: () => work !== null && placeRow("trash") !== null, then: () => {
                shell.goAccount(shell.nav.accounts.indexOf(work))
                shell.go(work.id, "trash")
            } },
            { what: "Trash, with its bar", until: () => listed("Trash") && bar() !== null, then: () => {
                is(bar().text, "Empty Trash", "the button")
                check(bar().enabled, "the button works")
                hold()
                list.listView.currentIndex = 0
                click(bar())
            } },

            // The question.
            { what: "the question, at once", until: () => opened(), then: () => {
                is(dialog.title, "Empty Trash?", "the title")
                is(first(), "Asking " + provider + " for the number of emails…", "it asks the server")
                check(!button("Empty Trash").enabled, "the red button waits for the number")
                key(Qt.Key_Return, Qt.ControlModifier)
                check(dialog.opened, "Ctrl Enter waits too")
                is(asked[1], work.id, "the account")
                answer(4812)
                is(first(), "4,812 emails will be removed from " + provider + " forever.", "the number")
                is(second(), "Mail that arrives later stays.", "what stays")
                check(button("Empty Trash").enabled, "the red button works")
                told = ""
                emptying.send = () => { told = "sent" }
                key(Qt.Key_Return)
            } },
            { what: "Enter is not a yes", until: () => !dialog.visible, then: () => {
                is(told, "", "nothing was emptied")
                check(list.listView.count > 0, "the rows stay")
                click(bar())
            } },
            { what: "again", until: () => opened(), then: () => {
                answer(1)
                is(first(), "1 email will be removed from " + provider + " forever.", "one email")
                // An answer to an older question says nothing.
                MailService.emailsCounted(asked[0] - 1, 77, "", "")
                is(first(), "1 email will be removed from " + provider + " forever.", "the late answer")
                answer(0)
                is(first(), "Trash is empty on " + provider + ".", "nothing there")
                is(button("Empty Trash"), null, "no red button")
                check(button("Close") !== null, "only Close")
                answer(-1, "refused", "Too many requests.")
                is(first(), provider + " did not give the number of emails. Too many requests.", "a refusal")
                const before = asked[0]
                click(button("Try again"))
                check(asked[0] > before, "it asks again")
                check(dialog.visible, "the dialog stays")
                is(first(), "Asking " + provider + " for the number of emails…", "it waits again")
                answer(-1, "offline")
                is(first(), "Hyperbox could not reach " + provider + ". Check your internet connection.", "no answer")
                answer(-1, "signIn")
                is(first(), "Sign in to " + provider + " to empty Trash.", "no sign-in")
                answer(-1, "gone")
                is(first(), "Trash was deleted on another device.", "no folder")
                answer(12)
                online(false)
                is(first(), "Connect to the internet to empty Trash.", "offline in the dialog")
                check(!button("Empty Trash").enabled, "the red button is off")
                const last = asked[0]
                online(true)
                check(asked[0] > last, "back online, it asks again")
                key(Qt.Key_Escape)
            } },

            // Offline before it.
            { what: "Esc", until: () => !dialog.visible, then: () => {
                is(told, "", "nothing was emptied")
                online(false)
                check(!bar().enabled, "the button is off")
                is(bar().tooltip, "Connect to the internet to empty Trash.", "the reason")
                events.mouseClick(row("Trash"), 60, 15, Qt.RightButton, Qt.NoModifier, -1)
            } },
            { what: "the menu of Trash, offline", until: () => items().length > 0, then: () => {
                const item = items().find(i => i.text === "Empty Trash…")
                check(item !== undefined, "the item: " + items().map(i => i.text).join())
                check(!item.enabled, "it is off")
                key(Qt.Key_Escape)
            } },
            { what: "the menu is closed", until: () => items().length === 0, then: () => {
                online(true)
                events.mouseClick(row("Spam"), 60, 15, Qt.RightButton, Qt.NoModifier, -1)
            } },

            // Spam, from its menu, while Trash is on screen.
            { what: "the menu of Spam", until: () => items().length > 0, then: () => click(items().find(i => i.text === "Empty Spam…")) },
            { what: "its question", until: () => opened(), then: () => {
                is(dialog.title, "Empty Spam?", "the title")
                answer(30)
                key(Qt.Key_Return, Qt.ControlModifier)
            } },
            { what: "it runs, and the list on screen stays", until: () => !dialog.visible && toast("Emptying Spam…"), then: () => {
                is(told, "sent", "it goes to the server")
                check(!emptying.here && listed("Trash"), "Trash has its rows")
                MailService.folderEmptied(placeRow("spam").empties.folders[0], -1, "offline", "", "[]")
                check(toast("Connect to the internet to empty Spam"), "it could not start")
                shell.toast.dismiss()
                // From here the demo's server answers.
                emptying.count = count
                emptying.send = (account, folder) => MailService.emptyFolder(account, folder)
                changes.showAfter = 0
                key(Qt.Key_K, Qt.ControlModifier)
            } },
            { what: "the palette", until: () => center.visible, then: () => type("empty trash") },
            { what: "has the command", until: () => center.items.some(i => i.label === "Empty Trash…"), then: () => key(Qt.Key_Return) },
            { what: "the number on the server", until: () => opened() && first().includes("forever"), then: () => {
                onServer = Number(first().split(" ")[0].replace(/,/g, ""))
                check(onServer > 4800, "more than this computer has: " + onServer)
                key(Qt.Key_Escape)
            } },
            { what: "the bar", until: () => !dialog.visible, then: () => click(bar()) },
            { what: "the question with the number", until: () => opened() && first().includes("forever"), then: () => {
                click(button("Empty Trash"))
                is([list.count, list.footerEnd].join("|"), "|", "no old numbers over an empty list")
            } },

            // The work.
            { what: "the rows are gone at once", until: () => !dialog.visible && says("Emptying Trash…", "You can work in other folders while this runs."), then: () => {
                is(bar(), null, "no bar over an empty list")
                check(list.listView.activeFocus, "the list has the focus")
                is(shell.thread, null, "no thread is open")
                check(!shell.toast.visible, "no toast: the list says it")
            } },
            { what: "the footer", until: () => changes.kind === "runs" && changes.front.done > 0, then: () => {
                is(list.footerStart, "Deleting " + onServer.toLocaleString(Qt.locale("en_US"), "f", 0) + " emails…", "what runs")
                check(list.footerEnd.endsWith(" done"), "how far: " + list.footerEnd)
                check(all(list, c => c.objectName === "footerProgress").length === 1, "the line")
                check(says("Emptying Trash…"), "the list stays empty")
                is(list.listEnd, null, "no older mail is on its way")
                is(emptying.off(work.id, placeRow("trash")), "Hyperbox is emptying Trash.", "why it is off")
                shell.go(work.id, "spam")
            } },
            { what: "another folder", until: () => listed("Spam"), then: () => {
                check(list.footerStart.endsWith(" emails in Trash…"), "the footer names the folder: " + list.footerStart)
                check(bar().enabled, "Spam can go at the same time")
                list.listView.currentIndex = 1
            } },
            { what: "the end, from there", timeout: 15000, until: () => toast("Emptied Trash"), then: () => {
                is(list.listView.currentIndex, 1, "the open thread stays")
                is(list.footerKind, "ended", "the footer")
                check(list.footerStart.startsWith("Deleted "), "what is done: " + list.footerStart)
                shell.go(work.id, "trash")
            } },
            { what: "Trash is empty", until: () => shell.mailboxTitle === "Trash" && shell.listEnd.state === "end" && shell.threads.threadCount === 0 && !says("Emptying Trash…"), then: () => {
                is(emptying.off(work.id, placeRow("trash")), "Trash is empty.", "nothing to empty")
                is(bar(), null, "no bar")
            } }
        ]
    }
}
