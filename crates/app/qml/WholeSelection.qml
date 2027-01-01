import QtQuick
import Hyperbox
import Hyperbox.Ui

// "Select all" of a whole folder, or of the Unified Inbox, for the whole window: when the line over the
// list offers it, the list of the server, the actions on all of it with one toast and one Undo, and the
// question before mail goes for good (board Selection, states allOffer and allInbox). The model holds
// what is selected (ThreadListModel listWhole), and the footer has the progress (LargeChanges.qml).
Item {
    id: root

    // It has no look of its own, and the layout around it gives it no place.
    visible: false

    required property var shell
    required property MailSidebarState sidebarState
    required property LargeChanges changes
    required property FolderToasts toasts
    required property FolderReading reading
    required property ThreadListModel threads
    required property var list

    // Properties for the tests.
    property var listAll: (ask, folders) => threads.listWhole(ask, JSON.stringify(folders))
    property var count: ask => threads.countWhole(ask)
    property var change: (ask, kind, to, leaves) => threads.changeWhole(ask, kind, to, leaves)
    // Most servers answer before this, and then the answer is the first word.
    property int signAfter: 400
    readonly property alias dialog: dialogLoader.item

    property int ask: 0
    // { count, unit, all, accounts } while a whole folder is selected (rows.rs), else null.
    readonly property var whole: shell.draftsView ? null : shell.selection.whole ?? null
    readonly property bool emails: whole?.unit === "emails"
    // The server did not list the mail of one of the accounts.
    property bool parted: false
    // Nothing is missing: no thread is unchecked, and each account is there.
    readonly property bool all: whole?.all === true && !parted
    readonly property bool unified: shell.scope < 0 && shell.mailbox === "inbox" && shell.folder === ""
    readonly property var row: shell.scope < 0 ? null : shell.rowOnScreen
    readonly property string name: unified ? qsTr("Unified Inbox") : row ? toasts.nameOf(shell.scope, row) : ""
    // The list has no account in its title, so the line names it: "Inbox · Work".
    readonly property string lineName: row?.key && !shell.singleAccount ? name + " · " + (accountOf(shell.scope)?.name ?? "") : name
    readonly property string connectText: qsTr("Connect to the internet to select all mail.")

    function accountOf(id) { return sidebarState.nav.accounts.find(a => a.id === id) ?? null }
    function providerOf(id) { return accountOf(id)?.provider ?? "" }
    function both(text, one, two) { return changes.both(text, one, two) }
    function mail(n) { return n === 1 ? qsTr("1 email") : qsTr("%1 emails").arg(changes.number(n)) }
    function allOffline(accounts) { return accounts.length > 0 && accounts.every(id => sidebarState.offline(id)) }

    // ---- The offer, for the line over the list.
    readonly property int loaded: list.listView.count
    readonly property int checked: shell.checks.checkedCount
    readonly property bool allLoaded: shell.selecting && whole === null && checked > 1 && checked === loaded
    readonly property bool ended: shell.listEnd.state === "end"
    // A list with a filter, a search, Drafts, Starred and the Outbox are not one folder of the server.
    readonly property bool offered: allLoaded && !shell.draftsView && !shell.outboxView && !threads.searching
        && !shell.listFiltered && (unified || !!row?.reads) && (threads.threadCount > loaded || !ended)
    // The server counts no threads: only a list that has all of its mail knows the number.
    // A property for the tests.
    property int known: shell.listEnd.complete ? threads.threadCount : -1
    readonly property string off: offered && allOffline(reading.foldersOf(shell.scope, row).map(f => f[0])) ? connectText : ""
    property bool signed: false
    readonly property bool listing: threads.listingWhole
    onListingChanged: {
        signed = false
        if (listing) listSign.restart()
        else listSign.stop()
    }
    Timer { id: listSign; interval: root.signAfter; onTriggered: root.signed = true }

    // The line, and its link.
    readonly property bool lineShown: allLoaded || whole !== null && shell.selecting
    readonly property string line: {
        const n = changes.number(whole?.count ?? checked)
        if (!whole) return (shell.draftsView ? qsTr("All %1 drafts in view are selected.") : qsTr("All %1 threads in view are selected.")).arg(n)
        if (whole.count === 1) return (emails ? qsTr("1 email in %1 is selected.") : qsTr("1 thread in %1 is selected.")).arg(lineName)
        return both(all ? (emails ? qsTr("All %1 emails in %2 are selected.") : qsTr("All %1 threads in %2 are selected."))
            : emails ? qsTr("%1 emails in %2 are selected.") : qsTr("%1 threads in %2 are selected."), n, lineName)
    }
    readonly property string link: whole ? qsTr("Clear selection") : !offered ? ""
        : signed ? qsTr("Selecting all in %1…").arg(lineName)
        : known > 0 ? both(qsTr("Select all %1 in %2"), changes.number(known), lineName) : qsTr("Select all in %1").arg(lineName)
    // The link goes or changes: the list has the keys of the selection.
    function follow() {
        whole ? threads.clearChecked() : selectAll()
        list.listView.forceActiveFocus()
    }
    // What the reader says while threads are checked (SelectionSummary), which adds the account.
    readonly property string detail: !whole ? ""
        : (all ? (emails ? qsTr("Every email in %1") : qsTr("Every thread in %1")) : emails ? qsTr("Emails in %1") : qsTr("Threads in %1"))
            .arg(unified ? qsTr("the Unified Inbox") : name)
    readonly property string more: offered && known > loaded ? qsTr("The server has %1 more.").arg(changes.number(known - loaded)) : ""

    function selectAll() {
        if (!offered || off !== "" || listing) return
        asked = { ask: ++ask, name, unified }
        listAll(ask, reading.foldersOf(shell.scope, row))
    }
    property var asked: null
    function listed(answer, folders) {
        if (answer !== asked?.ask) return
        const failed = folders.filter(f => f.emails < 0), job = asked
        asked = null
        parted = failed.length > 0
        // A menu of the loaded threads must not act on them now that the whole folder is selected.
        if (folders.some(f => f.emails > 0)) shell.readerActions.dismiss()
        if (!failed.length) {
            if (folders.every(f => f.emails === 0)) shell.compose.showToast({ message: qsTr("%1 is empty").arg(job.name), icon: "info" })
            return
        }
        const provider = providerOf(failed[0].account), kind = failed[0].kind
        const message = folders.length > failed.length ? failed.length === 1
                ? (kind === "offline" ? qsTr("%1 is offline and not in the selection") : qsTr("%1 is not in the selection")).arg(accountOf(failed[0].account)?.name ?? "")
                : qsTr("%1 accounts are not in the selection").arg(changes.number(failed.length))
            : failed.every(f => f.kind === "offline") ? connectText.replace(/\.$/, "")
            : failed.length > 1 ? qsTr("Hyperbox could not select all mail in %1").arg(job.name)
            : kind === "signIn" ? qsTr("Sign in to %1 to select all mail").arg(provider)
            : kind === "gone" ? qsTr("%1 was deleted on another device").arg(job.name)
            : both(qsTr("%1 did not list the mail in %2"), provider, job.name)
        const place = shell.place
        fails(message, kind === "gone" ? null : () => { if (shell.place === place) again() })
    }
    // The checks are as they were, or the person checks all of them again.
    function again() {
        if (whole) threads.clearChecked()
        shell.selectAll()
        selectAll()
    }

    // ---- The actions. Why they cannot run now, "" when they can.
    readonly property string blocked: whole && allOffline(whole.accounts) ? qsTr("Connect to the internet to change all of this mail.") : ""
    // { ask, kind, name, place, folder, target } of each action that the server has not answered.
    property var starting: []
    // The changes that come from a selection: FolderReading and FolderEmptying say nothing about them,
    // for they speak of whole folders. { account, folder, kind }
    property var mine: []
    function claims(change) { return mine.some(m => m.account === change.account && m.folder === change.folder && m.kind === change.kind) }

    // `kind` as in ThreadListModel.changeWhole. `to`: { folder, name, stays, picked } of a move.
    // `stays`: the mail keeps the folder on screen (a label), or can keep it. `picked`: the person
    // chose the folder in the picker.
    function run(kind, to = null) {
        if (!whole || blocked !== "") return
        const leaves = ["archive", "trash", "delete"].includes(kind) || (kind === "move" && !to.stays)
        const job = { ask: ++ask, kind, to, leaves, name, place: shell.place, from: Date.now(),
                      account: whole.accounts.length === 1 ? whole.accounts[0] : -1 }
        const folders = reading.foldersOf(shell.scope, row).filter(([account]) => whole.accounts.includes(account))
        mine = mine.concat(folders.map(([account, folder]) => ({ account, folder, kind })))
        starting = starting.concat(job)
        if (!sign.running) sign.restart()
        if (leaves) {
            shell.endRemoval()
            // First: a thread that was open before the checks must not come back.
            list.currentIndex = -1
        }
        change(job.ask, kind, to?.folder ?? -1, leaves)
        if (leaves) shell.clearRows()
    }
    Timer {
        id: sign
        interval: root.signAfter
        onTriggered: {
            const job = root.starting[root.starting.length - 1]
            if (!job) return
            if (Date.now() - job.from < interval / 2) return restart()
            root.shell.compose.showToast({ message: root.changes.words[job.kind].countsIn(job.name), icon: root.iconOf(job.kind), replaces: true })
        }
    }
    function iconOf(kind) { return ["trash", "delete"].includes(kind) ? "trash" : "check" }
    function doneText(job, n) {
        switch (job.kind) {
        case "archive": return qsTr("Archived %1").arg(mail(n))
        case "trash": return qsTr("Moved %1 to Trash").arg(mail(n))
        case "delete": return qsTr("Deleted %1 forever").arg(mail(n))
        case "move": return both(job.fresh ? qsTr("Moved %1 to the new folder %2") : qsTr("Moved %1 to %2"), mail(n), job.to.name)
        default: return changes.words[job.kind].ended(n)
        }
    }
    function changed(answer, folders, undo, gone) {
        shell.dropUndo(gone)
        const job = starting.find(j => j.ask === answer)
        if (!job) return
        starting = starting.filter(j => j !== job)
        const failed = folders.filter(f => f.emails < 0), n = folders.reduce((sum, f) => sum + Math.max(0, f.emails), 0)
        // No change runs there, so none will end.
        const still = folders.filter(f => f.emails <= 0)
        mine = mine.filter(m => m.kind !== job.kind || !still.some(f => f.account === m.account && f.folder === m.folder))
        if (failed.length === folders.length) return refused(job, failed)
        if (job.to && n > 0) {
            if (job.to.picked) shell.recentFolders.use(job.account, job.to.folder)
            job.fresh = shell.folderCreation.takeNew(job.to.folder)
        }
        // The rows stay in a folder that keeps them, but the work with them is done.
        if (job.to && !job.leaves && !failed.length && whole && shell.place === job.place) threads.clearChecked()
        const rest = failed.length ? ". " + reading.missed(failed) : ""
        if (n === 0 && !rest) {
            const message = job.leaves ? qsTr("The selected mail is not in %1 any more").arg(job.name) : qsTr("The selected mail has this change already")
            return shell.compose.showToast({ message, icon: "info", replaces: true })
        }
        const message = doneText(job, n) + rest
        if (!undo) shell.compose.showToast({ message, icon: iconOf(job.kind), replaces: true })
        else shell.offerUndo(message, iconOf(job.kind), undo, -1, false, true)
    }
    function refused(job, failed) {
        const provider = failed.length === 1 ? providerOf(failed[0].account) : "", kind = failed[0].kind
        const message = failed.every(f => f.kind === "offline") ? qsTr("Connect to the internet to change all of this mail")
            : !provider ? qsTr("Hyperbox could not change the mail in %1").arg(job.name)
            : kind === "signIn" ? qsTr("Sign in to %1 to change all of this mail").arg(provider)
            : kind === "gone" ? qsTr("The mail is the same. %1 was deleted on another device").arg(job.kind === "move" ? qsTr("The folder") : job.name)
            : kind === "refused" && failed[0].reason ? failed[0].reason.replace(/\.$/, "")
            : both(qsTr("%1 did not change the mail in %2"), provider, job.name)
        // The same selection is there again. After any other step of the person nothing may change.
        const held = whole ? JSON.stringify(whole) : ""
        const same = () => shell.place === job.place && whole !== null && JSON.stringify(whole) === held
        const retry = held !== "" && shell.place === job.place && ["offline", "signIn", "later"].includes(kind)
        fails(message, retry ? () => {
            if (!same()) return shell.compose.showToast({ message: qsTr("Nothing changed. Select the mail again"), icon: "info", replaces: true })
            job.kind === "delete" ? askForever("button") : run(job.kind, job.to)
        } : null)
    }
    // The end of a change: what the server did not take is as it was.
    function endedText(change) {
        const provider = providerOf(change.account), n = mail(change.refused)
        const text = {
            read: qsTr("%1 did not mark %2 as read"), unread: qsTr("%1 did not mark %2 as unread"),
            star: qsTr("%1 did not star %2"), unstar: qsTr("%1 did not unstar %2"),
            move: qsTr("%1 did not move %2"), archive: qsTr("%1 did not archive %2"),
            trash: qsTr("%1 did not move %2 to Trash"), delete: qsTr("%1 did not delete %2")
        }[change.kind]
        return both(text, provider, n)
    }
    function finished(change) {
        const claimed = claims(change)
        // Later: the others ask claims() about this same news.
        if (claimed) Qt.callLater(() => { mine = mine.filter(m => m.account !== change.account || m.folder !== change.folder || m.kind !== change.kind) })
        if (change.refused > 0 && (claimed || !["read", "delete"].includes(change.kind))) fails(endedText(change), null)
    }
    function fails(message, again) {
        shell.compose.showToast({ message, tone: "error", action: again ? qsTr("Try again") : "", replaces: true }, again)
    }
    Connections {
        target: root.threads
        function onWholeListed(ask, answers) { root.listed(ask, JSON.parse(answers)) }
        function onWholeChanged(ask, answers, undo, gone) { root.changed(ask, JSON.parse(answers), undo, JSON.parse(gone)) }
        function onWholeCounted(ask, emails, kind, reason) { root.counted(ask, emails, kind, reason) }
        function onLaterMailChecked() {
            root.shell.compose.showToast({ message: qsTr("This mail came after you selected all, so it stays out"), icon: "info" })
        }
    }
    Connections {
        target: MailService
        function onLargeChangeEnded(json) { root.finished(JSON.parse(json)) }
    }

    // ---- The question before mail goes for good: the number is from the server.
    property string via
    property var reply: waiting
    readonly property var waiting: ({ emails: -1, kind: "", reason: "" })
    readonly property bool asks: dialog?.visible ?? false
    readonly property bool failed: blocked === "" && ["offline", "refused", "later"].includes(reply.kind)
    readonly property bool closes: blocked === "" && (reply.emails === 0 || ["gone", "signIn"].includes(reply.kind))
    onWholeChanged: if (asks && !whole) dialog.close()
    onBlockedChanged: if (asks && whole) blocked === "" ? request() : forget()
    function askForever(path) {
        if (!whole || blocked !== "") return
        via = path
        dialogLoader.active = true
        dialog.open()
        request()
    }
    // An answer that is still on its way counts no more.
    function forget() {
        ++ask
        reply = waiting
    }
    function request() {
        forget()
        count(ask)
    }
    function counted(answer, emails, kind, reason) {
        if (answer === ask && asks) reply = { emails, kind, reason }
    }
    function firstLine() {
        const provider = providerOf(shell.scope), n = reply.emails
        if (blocked !== "") return blocked
        switch (reply.kind) {
        case "offline": return qsTr("Hyperbox could not reach %1. Check your internet connection.").arg(provider)
        case "signIn": return qsTr("Sign in to %1 to delete this mail.").arg(provider)
        case "gone": return qsTr("%1 was deleted on another device.").arg(name)
        case "refused": return both(qsTr("%1 did not give the number of emails. %2"), provider, reply.reason)
        case "later": return qsTr("%1 did not give the number of emails.").arg(provider)
        }
        return n < 0 ? qsTr("Asking %1 for the number of emails…").arg(provider)
            : n === 0 ? qsTr("The selected mail is not in %1 any more.").arg(name)
            : both(qsTr("%1 will be removed from %2 forever."), mail(n), provider)
    }
    Loader {
        id: dialogLoader
        active: false
        sourceComponent: Dialog {
            objectName: "deleteWholeDialog"
            title: qsTr("Delete the selected mail forever?")
            // The dialog keeps its height: the second line has its place before its words.
            body: root.firstLine() + "\n" + (root.blocked === "" && root.reply.emails > 0 ? qsTr("Mail that arrives later stays.") : " ")
            confirmText: root.closes ? "" : root.failed ? qsTr("Try again") : qsTr("Delete forever")
            confirmReason: root.closes || root.failed ? "" : root.blocked !== "" ? root.blocked
                : root.reply.emails < 0 ? qsTr("Hyperbox is waiting for the number of emails.") : ""
            cancelText: root.closes ? qsTr("Close") : qsTr("Cancel")
            danger: !root.failed
            enterConfirms: false
            closeOnConfirm: !root.failed
            onAccepted: {
                if (root.failed) return root.request()
                Analytics.count("delete", root.via)
                root.run("delete")
            }
        }
    }
}
