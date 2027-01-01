// env: HYPERBOX_DEMO_STATE=old-mail-refused
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The server does not mark some of the emails of a folder as read: they
// are unread again, one message says how many, and its button asks again.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property int timeout: 30000
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var reading: shell?.folderReading ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    readonly property string provider: work?.provider ?? ""

    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }
    function all(item, match, out = []) {
        if (!item || !item.visible) return out
        if (match(item)) out.push(item)
        for (const child of item.children) all(child, match, out)
        return out
    }
    function inbox() { return work.rows.find(r => r.key === "inbox") }
    function listed(name) { return shell.mailboxTitle === name && !shell.threads.folderLoading && shell.threads.threadCount > 0 }

    Loader {
        id: workspace
        anchors.fill: parent
        sourceComponent: RailedShell { Component.onCompleted: shell.sidebarExpanded = true }
    }

    StepDriver {
        id: driver
        timeout: 9000
        steps: [
            { what: "the demo", until: () => work !== null, then: () => {
                shell.goAccount(shell.nav.accounts.indexOf(work))
                shell.go(work.id, "inbox")
            } },
            { what: "the inbox", until: () => listed("Inbox"), then: () => MailService.markThreads(JSON.stringify([0, 1].map(row => shell.threads.threadId(row))), "unread") },
            { what: "two unread emails", until: () => inbox().unread === 2, then: () => reading.run(work.id, inbox(), "palette") },
            { what: "all of them are read at once", until: () => shell.toast.message === "Marked all as read in Inbox" && inbox().unread === 0, then: () => {} },
            { what: "the refused ones are unread again", timeout: 15000, until: () => shell.toast.visible && shell.toast.tone === "error" && inbox().unread === 2, then: () => {
                is(shell.toast.message, provider + " did not mark 2 emails as read", "the message")
                is(shell.toast.action, "Try again", "its button")
                all(shell.toast.contentItem, c => c.text === "Try again")[0].clicked()
            } },
            { what: "it asks again", until: () => shell.toast.message === "Marked all as read in Inbox", then: () => {} }
        ]
    }
}
