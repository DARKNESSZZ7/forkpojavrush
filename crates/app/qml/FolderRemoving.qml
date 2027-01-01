pragma ComponentBehavior: Bound
import QtQuick
import Hyperbox
import Hyperbox.Ui

// Deletes folders in Trash for good, for the whole window: the question with the numbers from the
// server, the row that goes at once, and the words when a folder stays (board Folders, state
// delete-forever). There is no Undo. The footer has the progress (LargeChanges.qml).
Item {
    id: root

    // It has no look of its own, and the layout around it gives it no place.
    visible: false

    required property var shell
    required property MailSidebarState sidebarState
    required property LargeChanges changes
    readonly property var nav: sidebarState.nav

    // Properties for the tests.
    property var count: (ask, account, folder) => MailService.askFolderContents(ask, account, folder)
    property var send: ask => MailService.deleteFolderForever(ask)
    readonly property alias dialog: dialogLoader.item

    // { account, folder, name, via }, and what the server said: `folders` and `emails` (-1: no answer
    // yet), or `kind` and `reason` as in MailService.folderContents.
    property var question: null
    property var reply: waiting
    readonly property var waiting: ({ folders: -1, emails: -1, kind: "", reason: "" })
    property int ask: 0
    // The yes that waits for the answer of Hyperbox: [{ ask, account, folder, name }].
    property var starting: []

    onNavChanged: {
        // The list is without them, so their rows need no help any more.
        const gone = sidebarState.removed.filter(r => !rowOf(r.account, r.folder) && !starting.some(job => isOf(r, job)))
        if (gone.length) sidebarState.removed = sidebarState.removed.filter(r => !gone.includes(r))
        if (asks && !rowOf(question.account, question.folder)) dialog.close()
    }

    function accountOf(id) { return nav.accounts.find(a => a.id === id) ?? null }
    function rowOf(account, folder) { return accountOf(account)?.rows.find(row => row.id === folder && row.folder !== "") ?? null }
    function isOf(one, other) { return one.account === other.account && one.folder === other.folder }
    function both(text, one, two) { return changes.both(text, one, two) }
    // The keys of the folder and of all that is inside it.
    function branchOf(account, folder) {
        const rows = accountOf(account)?.rows ?? [], from = rows.findIndex(row => row.id === folder && row.folder !== "")
        if (from < 0) return []
        let to = from + 1
        while (rows[to]?.depth > rows[from].depth) to++
        return rows.slice(from, to).map(row => sidebarState.rowKey(row))
    }

    // ---- The question.
    readonly property bool offline: question !== null && sidebarState.offline(question.account)
    readonly property bool asks: dialog?.visible ?? false
    readonly property bool failed: !offline && ["offline", "refused", "later"].includes(reply.kind)
    readonly property bool closes: !offline && ["gone", "signIn"].includes(reply.kind)
    onOfflineChanged: if (asks) offline ? forget() : request()

    function open(account, row, via) {
        if (sidebarState.removed.some(r => r.account === account && r.keys.includes(String(row.id)))) return
        if (sidebarState.offline(account))
            return shell.compose.showToast({ message: sidebarState.removeOfflineText.replace(/\.$/, ""), icon: "info" })
        question = { account, folder: row.id, name: row.label, via }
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
    function counted(answer, folders, emails, kind, reason) {
        if (answer === ask && asks) reply = { folders, emails, kind, reason }
    }
    function words() {
        if (!question) return ""
        const account = accountOf(question.account), provider = account?.provider ?? "", { folders, emails } = reply
        if (offline) return sidebarState.removeOfflineText
        switch (reply.kind) {
        case "offline": return qsTr("Hyperbox could not reach %1. Check your internet connection.").arg(provider)
        case "signIn": return both(qsTr("Sign in to %1 to delete %2."), provider, question.name)
        case "gone": return qsTr("%1 was deleted on another device.").arg(question.name)
        case "refused": return both(qsTr("Hyperbox cannot delete %1. %2"), question.name, reply.reason)
        case "later": return qsTr("%1 did not give the number of emails.").arg(provider)
        }
        if (folders < 0) return qsTr("Asking %1 for the number of emails…").arg(provider)
        const mail = emails === 1 ? qsTr("1 email") : qsTr("%1 emails").arg(changes.number(emails))
        const what = folders === 1 ? (emails === 0 ? qsTr("The folder") : qsTr("The folder and %1").arg(mail))
            : emails === 0 ? qsTr("%1 folders").arg(changes.number(folders)) : both(qsTr("%1 folders and %2"), changes.number(folders), mail)
        return both(qsTr("%1 will be removed from %2 and cannot be restored."), what, account?.name ?? "")
    }
    TextMetrics { id: metrics; font: Theme.text.row.font; text: root.words() }
    Loader {
        id: dialogLoader
        active: false
        sourceComponent: Dialog {
            objectName: "removeFolderDialog"
            title: qsTr("Delete “%1” forever?").arg(root.question?.name ?? "")
            // The dialog keeps its height: the numbers take two lines.
            body: metrics.advanceWidth > Theme.px(cardWidth) - 40 ? metrics.text : metrics.text + "\n "
            confirmText: root.closes ? "" : root.failed ? qsTr("Try again") : qsTr("Delete forever")
            confirmReason: root.closes || root.failed ? "" : root.offline ? root.sidebarState.removeOfflineText
                : root.reply.folders < 0 ? qsTr("Hyperbox is waiting for the number of emails.") : ""
            cancelText: root.closes ? qsTr("Close") : qsTr("Cancel")
            danger: !root.failed
            enterConfirms: false
            closeOnConfirm: !root.failed
            property var confirmed: null
            onAboutToShow: confirmed = null
            onAccepted: {
                if (root.failed) return root.request()
                confirmed = Object.assign({ ask: root.ask }, root.question)
            }
            // The row has the focus again then, and gives it to the next one.
            onClosed: if (confirmed) root.start(confirmed)
        }
    }

    // ---- The work.
    function start(yes) {
        const { ask, account, folder, name, via } = yes, keys = branchOf(account, folder)
        Analytics.count("delete", via)
        const leaves = shell.scope === account && keys.includes(String(shell.folderId))
        starting = starting.concat({ ask, account, folder, name })
        sidebarState.asked = { account, key: String(folder), deleted: true, leaves, trash: false }
        sidebarState.removed = sidebarState.removed.concat({ account, folder, keys })
        if (leaves) shell.leaveFolder()
        // It takes the place of the Undo of the move to Trash, which cannot come back now.
        shell.compose.showToast({ message: qsTr("Deleting %1…").arg(name), icon: "trash", replaces: true })
        send(ask)
    }
    function showAgain(folder) { sidebarState.removed = sidebarState.removed.filter(r => !isOf(r, folder)) }
    function answer(ask, kind, undos) {
        shell.dropUndo(undos)
        const job = starting.find(j => j.ask === ask)
        if (!job) return
        starting = starting.filter(j => j !== job)
        // The list can be without it already, or it comes without it a moment later.
        if (kind === "") {
            if (!rowOf(job.account, job.folder)) showAgain(job)
            return
        }
        showAgain(job)
        const provider = accountOf(job.account)?.provider ?? ""
        if (kind === "gone") return
        notDeleted(job, kind === "offline" ? qsTr("Connect to the internet to delete %1").arg(job.name)
            : kind === "signIn" ? both(qsTr("Sign in to %1 to delete %2"), provider, job.name)
            : qsTr("Hyperbox did not delete %1").arg(job.name))
    }
    // The answer of the server, which can come much later. It changes no view and no focus.
    function stays(account, folder, name, provider, refused) {
        showAgain({ account, folder })
        notDeleted({ account, folder }, refused ? both(qsTr("%1 did not delete %2"), provider, name) : qsTr("Hyperbox did not delete %1").arg(name))
    }
    function notDeleted(job, message) {
        shell.compose.showToast({ message, tone: "error", action: qsTr("Try again") }, () => {
            const row = rowOf(job.account, job.folder)
            if (row?.menu.some(command => command.id === "deleteForever")) open(job.account, row, "button")
        })
    }

    Connections {
        target: MailService
        function onFolderContents(ask, folders, emails, kind, reason) { root.counted(ask, folders, emails, kind, reason) }
        function onFolderDeletedForever(ask, kind, reason, undos) { root.answer(ask, kind, JSON.parse(undos || "[]")) }
        function onFolderStays(json) {
            const { account, folder, name, provider, refused } = JSON.parse(json)
            root.stays(account, folder, name, provider, refused)
        }
    }
}
