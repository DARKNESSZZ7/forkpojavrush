import QtQuick
import Hyperbox
import Hyperbox.Ui

// Empties Trash and Spam for the whole window: the question with the number from the server, the
// list that is empty at once, and the words about it (board Folders, states empty-ask to
// empty-part). The footer has the progress (LargeChanges.qml).
Item {
    id: root

    // It has no look of its own, and the layout around it gives it no place.
    visible: false

    required property var shell
    required property MailSidebarState sidebarState
    required property LargeChanges changes
    required property ThreadListModel threads
    required property var list
    readonly property var nav: sidebarState.nav

    // Properties for the tests.
    property var count: (ask, account, folder) => MailService.countEmails(ask, account, folder)
    property var send: (account, folder) => MailService.emptyFolder(account, folder)
    readonly property alias dialog: dialogLoader.item

    // { account, row, folder, via }, and what the server said: `emails` (-1: no answer yet), or
    // `kind` and `reason` as in MailService.emailsCounted.
    property var question: null
    property var reply: waiting
    readonly property var waiting: ({ emails: -1, kind: "", reason: "" })
    property int ask: 0
    // The folders that the person emptied, until the store has it: { account, row, folder, answered }.
    property var starting: []

    function accountOf(id) { return nav.accounts.find(a => a.id === id) ?? null }
    function providerOf(id) { return accountOf(id)?.provider ?? "" }
    function both(text, one, two) { return changes.both(text, one, two) }
    function onScreen(job) { return changes.onScreen(job) }
    function runs(folder) { return starting.some(job => job.folder === folder) || changes.deletes(folder) }
    function connectText(name) { return qsTr("Connect to the internet to empty %1.").arg(name) }

    // ---- The list on screen.
    // Its rows are gone for the person, and the store has them still.
    readonly property bool covers: !threads.searching && starting.some(job => onScreen(job))
    readonly property bool here: covers || (shell.rowOnScreen?.empties?.folders.some(folder => changes.deletes(folder)) ?? false)
    readonly property bool hereOffline: here && sidebarState.offline(shell.scope)
    function known(account, row) {
        return onScreen({ account, folder: row.empties.folders[0] }) && !threads.searching && shell.localRead && threads.threadCount === 0 && shell.listEnd.state === "end"
    }
    // Why the command is off now, "" when it works.
    function off(account, row) {
        if (sidebarState.offline(account)) return connectText(row.label)
        if (row.empties.folders.some(runs)) return qsTr("Hyperbox is emptying %1.").arg(row.label)
        return known(account, row) ? qsTr("%1 is empty.").arg(row.label) : ""
    }
    // For the rows of the sidebar: { "account:row": { off, turns } }.
    readonly property var work: {
        const all = {}
        for (const account of nav.accounts) {
            for (const row of account.rows) {
                if (row.empties) all[account.id + ":" + sidebarState.rowKey(row)] = { off: off(account.id, row), turns: false }
            }
        }
        for (const key of changes.turning) all[key] = { off: all[key]?.off ?? "", turns: true }
        return all
    }

    // ---- The question.
    readonly property bool offline: question !== null && sidebarState.offline(question.account)
    readonly property bool asks: dialog?.visible ?? false
    readonly property bool failed: !offline && ["offline", "refused", "later"].includes(reply.kind)
    readonly property bool closes: !offline && (reply.emails === 0 || ["gone", "signIn"].includes(reply.kind))
    onOfflineChanged: if (asks) offline ? forget() : request()
    onNavChanged: if (asks && !accountOf(question.account)) dialog.close()

    function open(account, row, via) {
        const reason = off(account, row)
        if (reason) return shell.compose.showToast({ message: reason.replace(/\.$/, ""), icon: "info" })
        question = { account, row, folder: row.empties.folders[0], via }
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
        count(ask, question.account, question.folder)
    }
    function counted(answer, emails, kind, reason) {
        if (answer === ask && asks) reply = { emails, kind, reason }
    }
    function firstLine() {
        if (!question) return ""
        const provider = providerOf(question.account), name = question.row.label, n = reply.emails
        if (offline) return connectText(name)
        switch (reply.kind) {
        case "offline": return qsTr("Hyperbox could not reach %1. Check your internet connection.").arg(provider)
        case "signIn": return both(qsTr("Sign in to %1 to empty %2."), provider, name)
        case "gone": return qsTr("%1 was deleted on another device.").arg(name)
        case "refused": return both(qsTr("%1 did not give the number of emails. %2"), provider, reply.reason)
        case "later": return qsTr("%1 did not give the number of emails.").arg(provider)
        }
        if (n < 0) return qsTr("Asking %1 for the number of emails…").arg(provider)
        if (n === 0) return both(qsTr("%2 is empty on %1."), provider, name)
        return n === 1 ? qsTr("1 email will be removed from %1 forever.").arg(provider)
            : both(qsTr("%1 emails will be removed from %2 forever."), changes.number(n), provider)
    }
    // The dialog keeps its height: this line has its place before its words.
    function secondLine() {
        if (!question || offline || reply.emails <= 0) return " "
        const rows = accountOf(question.account)?.rows ?? [], at = rows.findIndex(row => row.empties?.folders.includes(question.folder))
        return at >= 0 && (rows[at + 1]?.depth ?? 0) > rows[at].depth
            ? qsTr("Folders in %1 stay, and so does mail that arrives later.").arg(question.row.label) : qsTr("Mail that arrives later stays.")
    }
    Loader {
        id: dialogLoader
        active: false
        sourceComponent: Dialog {
            objectName: "emptyFolderDialog"
            property bool confirmed: false
            title: qsTr("Empty %1?").arg(root.question?.row.label ?? "")
            body: root.firstLine() + "\n" + root.secondLine()
            confirmText: root.closes ? "" : root.failed ? qsTr("Try again") : qsTr("Empty %1").arg(root.question?.row.label ?? "")
            confirmReason: root.closes || root.failed ? "" : root.offline ? root.connectText(root.question.row.label)
                : root.reply.emails < 0 ? qsTr("Hyperbox is waiting for the number of emails.") : ""
            cancelText: root.closes ? qsTr("Close") : qsTr("Cancel")
            danger: !root.failed
            enterConfirms: false
            closeOnConfirm: !root.failed
            onAboutToShow: confirmed = false
            onAccepted: {
                if (root.failed) return root.request()
                confirmed = true
                root.start(root.question)
            }
            // The button that opened it is gone with the rows.
            onClosed: if (confirmed && root.question.via === "button") root.list.listView.forceActiveFocus()
        }
    }

    // ---- The work.
    function start(job) {
        Analytics.count("delete", job.via)
        starting = starting.concat({ account: job.account, row: job.row, folder: job.folder, answered: false })
        if (onScreen(job)) shell.clearRows()
        else shell.compose.showToast({ message: qsTr("Emptying %1…").arg(job.row.label), icon: "trash", replaces: true })
        send(job.account, job.folder)
    }
    function drop(job) { starting = starting.filter(j => j !== job) }
    function answer(folder, emails, kind, reason, undos) {
        shell.dropUndo(undos)
        const job = starting.find(j => j.folder === folder)
        if (!job) return
        if (kind !== "") {
            drop(job)
            return refused(job, refusal(job, kind))
        }
        if (emails === 0 || !onScreen(job)) {
            drop(job)
            if (emails === 0) done(job)
            return
        }
        // The list has the new rows a moment later.
        starting = starting.map(j => j === job ? Object.assign({}, j, { answered: true }) : j)
        if (threads.threadCount === 0) return uncover()
        wait.restart()
    }
    function uncover() {
        wait.stop()
        if (starting.some(job => job.answered)) starting = starting.filter(job => !job.answered)
    }
    Timer { id: wait; interval: 1000; onTriggered: root.uncover() }
    function done(job) {
        if (!onScreen(job)) shell.compose.showToast({ message: qsTr("Emptied %1").arg(job.row.label), icon: "check" })
    }
    function refusal(job, kind) {
        const provider = providerOf(job.account), name = job.row.label
        return kind === "offline" ? qsTr("Connect to the internet to empty %1").arg(name)
            : kind === "signIn" ? both(qsTr("Sign in to %1 to empty %2"), provider, name)
            : both(qsTr("%1 did not empty %2"), provider, name)
    }
    function refused(job, message) {
        shell.compose.showToast({ message, tone: "error", action: qsTr("Try again") }, () => open(job.account, job.row, "button"))
    }
    function ended(change) {
        if (shell.wholeSelection.claims(change)) return
        const row = change.kind === "delete" ? changes.rowOf(change.account, change.folder) : null
        if (!row?.empties) return
        const job = { account: change.account, folder: change.folder, row }
        if (change.refused === 0) return done(job)
        const provider = providerOf(change.account)
        refused(job, change.refused === 1 ? qsTr("%1 did not delete 1 email").arg(provider)
            : both(qsTr("%1 did not delete %2 emails"), provider, changes.number(change.refused)))
    }
    Connections {
        target: MailService
        function onEmailsCounted(ask, emails, kind, reason) { root.counted(ask, emails, kind, reason) }
        function onFolderEmptied(folder, emails, kind, reason, undos) { root.answer(folder, emails, kind, reason, JSON.parse(undos || "[]")) }
        function onLargeChangeEnded(json) { root.ended(JSON.parse(json)) }
    }
    Connections {
        target: root.threads
        function onLoaded() { root.uncover() }
    }
}
