import QtQuick
import Hyperbox
import Hyperbox.Ui

// Marks all the mail of a folder, or of the Unified Inbox, as read for the whole window: why it cannot
// now, the toast with its Undo, and what a server did not do (board Folders, states read-start to
// read-menu). The store changes the rows and the numbers when the list of the server is there. The
// footer has the progress (LargeChanges.qml).
Item {
    id: root

    // It has no look of its own, and the layout around it gives it no place.
    visible: false

    required property var shell
    required property MailSidebarState sidebarState
    required property LargeChanges changes
    required property FolderToasts toasts
    readonly property var nav: sidebarState.nav

    // A property for the tests.
    property var send: (ask, folders) => MailService.readFolders(ask, JSON.stringify(folders))
    // Most servers answer before this, and then the toast with Undo is the first word.
    property int signAfter: 400

    property int ask: 0
    // Until the servers have said what is unread: { ask, account, row, folders, from }. The Unified Inbox
    // has the account -1 and no row.
    property var starting: []
    readonly property string connectText: qsTr("Connect to the internet to mark all mail as read.")

    function accountOf(id) { return nav.accounts.find(a => a.id === id) ?? null }
    function nameOf(job) { return job.row ? toasts.nameOf(job.account, job.row) : qsTr("the Unified Inbox") }
    // The Inbox of each account that the Unified Inbox shows: { account, row }.
    function inboxes() {
        return nav.accounts.filter(a => a.unified !== false)
            .map(a => ({ account: a.id, row: a.rows.find(row => row.key === "inbox") })).filter(inbox => inbox.row?.reads)
    }
    function foldersOf(account, row) {
        return (row ? [{ account, row }] : inboxes()).map(inbox => [inbox.account, inbox.row.reads.folders[0]])
    }
    // Only a folder inside this one has unread mail.
    function inside(account, row) {
        const rows = accountOf(account)?.rows ?? [], key = sidebarState.rowKey(row)
        for (let i = rows.findIndex(r => sidebarState.rowKey(r) === key) + 1; i > 0 && i < rows.length && rows[i].depth > row.depth; i++)
            if (!rows[i].hidden && rows[i].unread > 0) return true
        return false
    }
    // Why the command is off now, "" when it works.
    function off(account, row) {
        if (row?.problem) return row.problem + "."
        const all = row ? [{ account, row }] : inboxes(), on = all.filter(one => !sidebarState.offline(one.account))
        if (all.length && !on.length) return connectText
        if (starting.some(job => job.account === account && job.row?.reads.folders[0] === row?.reads.folders[0]))
            return qsTr("Hyperbox is marking this mail as read.")
        if (on.some(one => one.row.unread > 0)) return ""
        if (all.some(one => one.row.unread > 0)) return connectText
        return !row ? qsTr("All mail in the Unified Inbox is read.")
            : inside(account, row) ? qsTr("The unread mail is in a folder inside this one.") : qsTr("All mail in this folder is read.")
    }

    // The command. A null row is the Unified Inbox.
    function run(account, row, via) {
        const reason = off(account, row)
        if (reason) return shell.compose.showToast({ message: reason.replace(/\.$/, ""), icon: "info" })
        Analytics.count("mark_read", via)
        start(account, row)
    }
    function start(account, row) {
        const job = { ask: ++ask, account, row, folders: foldersOf(account, row), from: Date.now() }
        starting = starting.concat(job)
        if (!sign.running) sign.restart()
        send(job.ask, job.folders)
    }
    Timer {
        id: sign
        interval: root.signAfter
        onTriggered: {
            const job = root.starting[root.starting.length - 1]
            if (!job) return
            if (Date.now() - job.from < interval / 2) return restart()
            root.shell.compose.showToast({ message: qsTr("Marking all as read in %1…").arg(root.nameOf(job)), icon: "mark-read", replaces: true })
        }
    }

    // ---- The answer.
    function answer(ask, folders, undo) {
        const job = starting.find(j => j.ask === ask)
        if (!job) return
        starting = starting.filter(j => j !== job)
        const failed = folders.filter(folder => folder.emails < 0)
        if (!undo && failed.length) return refused(job, failed)
        const name = nameOf(job)
        if (!undo) return shell.compose.showToast({ message: qsTr("All mail in %1 is read").arg(name), icon: "mark-read", replaces: true })
        const done = qsTr("Marked all as read in %1").arg(name)
        shell.compose.showToast({
            message: failed.length ? done + ". " + missed(failed) : done, icon: "mark-read",
            action: qsTr("Undo"), kbd: Keymap.hint("app.undo"), undo: true, replaces: true
        }, () => MailService.undoAction(undo))
    }
    // The accounts of the Unified Inbox that did not change, while others did.
    function missed(failed) {
        if (failed.length > 1) return qsTr("%1 accounts did not change.").arg(changes.number(failed.length))
        const name = accountOf(failed[0].account)?.name ?? ""
        return (failed[0].kind === "offline" ? qsTr("%1 is offline.") : qsTr("%1 did not change.")).arg(name)
    }
    function refused(job, failed) {
        const provider = failed.length === 1 ? accountOf(failed[0].account)?.provider ?? "" : "", kind = failed[0].kind, name = nameOf(job)
        const message = failed.every(f => f.kind === "offline") ? connectText.replace(/\.$/, "")
            : !provider ? qsTr("Hyperbox could not mark the mail in %1 as read").arg(name)
            : kind === "signIn" ? qsTr("Sign in to %1 to mark all mail as read").arg(provider)
            : kind === "gone" ? qsTr("%1 was deleted on another device").arg(name)
            : changes.both(qsTr("%1 did not mark the mail in %2 as read"), provider, name)
        says(message, kind === "gone" && provider ? null : () => start(job.account, job.row))
    }
    // The end of a change: what the server did not take is unread again.
    function ended(change) {
        if (change.kind !== "read" || change.refused === 0 || shell.wholeSelection.claims(change)) return
        const provider = accountOf(change.account)?.provider ?? "", row = changes.rowOf(change.account, change.folder)
        says(change.refused === 1 ? qsTr("%1 did not mark 1 email as read").arg(provider)
            : changes.both(qsTr("%1 did not mark %2 emails as read"), provider, changes.number(change.refused)),
            row?.reads ? () => start(change.account, row) : null)
    }
    function says(message, again) {
        shell.compose.showToast({ message, tone: "error", action: again ? qsTr("Try again") : "" }, again)
    }
    Connections {
        target: MailService
        function onFoldersRead(ask, folders, undo) { root.answer(ask, JSON.parse(folders), undo) }
        function onLargeChangeEnded(json) { root.ended(JSON.parse(json)) }
    }
}
