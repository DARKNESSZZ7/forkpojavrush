pragma ComponentBehavior: Bound
import QtQuick
import Hyperbox
import Hyperbox.Ui

// Deletes folders for the whole window: the row that goes, the view and the focus after it, and the
// toast with its Undo (board Folders, states delete to delete-refuse). Most folders go to Trash. A
// label goes from its emails, and the server hears of it when the toast is gone, because it cannot
// bring a label back. The same for a server that takes no folder into Trash: only the emails go
// there, and Hyperbox asks first.
Item {
    id: root

    // It has no look of its own, and the layout around it gives it no place.
    visible: false

    required property var shell
    required property MailSidebarState sidebarState
    required property FolderToasts toasts
    readonly property var nav: sidebarState.nav

    // The deletes that wait for the answer of Hyperbox: { ask, account, folder, name, key, open, view,
    // focus, left }. `open`: the keys of the open folders in it. `view`: the row of the folder on
    // screen, when that is the folder or one inside it. `focus`: the panel had the focus. `left`:
    // where the delete put the person, "" before it did.
    property var waiting: []
    // What the last toast is about: { labels, items, undone, joined }, where an item is a delete with
    // `deleted`, the words of MailService.folderDeleted for the way back. Deletes one after the other
    // share one toast and one Undo.
    property var group: null
    property var undoLast: null
    // The deletes that Undo takes back, one after the other, and the number of the question about the
    // first one. `landing`: the ones that `nav` does not have in their places yet.
    property var back: []
    property int backAsk: 0
    property var landing: []
    // A label that comes back has another id: its old key, and the new one.
    property var newKeys: ({})
    property int asked: 0
    // A label has no Trash, so its toast stays longer.
    readonly property int labelTime: 10000
    // Properties for the tests.
    property var send: (ask, account, folder) => MailService.deleteFolder(ask, account, folder)
    property var sendBack: (ask, account, deleted) => MailService.restoreFolder(ask, account, JSON.stringify(deleted))
    property var endUndo: (account, deleted) => MailService.endFolderUndo(account, JSON.stringify(deleted))
    readonly property alias dialog: dialogLoader.item
    // The folder that the dialog is about: { account, id }.
    property var question: null

    onNavChanged: {
        for (const item of waiting) if (isAway(item)) leave(item)
        if (landing.length > 0) land()
        if (dialog?.visible && isAway({ account: question.account, folder: question.id })) dialog.close()
    }

    function accountOf(id) { return nav.accounts.find(a => a.id === id) ?? null }
    function rowOf(account, folder) { return accountOf(account)?.rows.find(row => row.id === folder && row.folder !== "") ?? null }
    // A name can hold "%2": all go in at once.
    function fill(words, ...parts) { return words.replace(/%[12]/g, n => parts[n[1] - 1]) }
    function sayNo(message, action = "", run = null) { shell.compose.showToast({ message, tone: "error", action }, run) }

    // The key of the folder, then the ones of all that is inside it.
    function branchOf(account, row) {
        const rows = accountOf(account).rows, from = rows.indexOf(row)
        let to = from + 1
        while (rows[to]?.depth > row.depth) to++
        return rows.slice(from, to).map(r => sidebarState.rowKey(r))
    }
    function isAway(item) {
        const row = rowOf(item.account, item.folder)
        return !row || inTrash(item.account, row)
    }
    function inTrash(account, row) {
        const rows = accountOf(account).rows
        for (let at = rows.indexOf(row); at >= 0; at--) if (rows[at].depth === 0) return rows[at].key === "trash"
        return false
    }

    function start(account, id) {
        const row = rowOf(account, id)
        if (!row || waiting.some(item => item.account === account && item.folder === row.id)) return
        if (!row.menu.some(command => command.id === "delete" && command.folders.length))
            return shell.compose.showToast({ message: qsTr("You can only read this folder"), icon: "info" })
        if (row.deleteWay !== "groups") return go(account, row)
        question = { account, id: row.id }
        dialogLoader.active = true
        dialog.open()
    }
    function agreed() {
        const row = rowOf(question.account, question.id)
        if (row) go(question.account, row)
    }
    function questionText() {
        const row = question ? rowOf(question.account, question.id) : null
        if (!row) return ""
        const provider = accountOf(question.account).provider, n = branchOf(question.account, row).length - 1
        const trash = fill(qsTr("%1 allows no folders in Trash, so Hyperbox moves only the emails there."), provider)
        return trash + " " + (n === 0 ? qsTr("The folder is deleted forever.") : n === 1 ? qsTr("The folder and the one inside it are deleted forever.")
            : qsTr("The folder and the %1 folders inside it are deleted forever.").arg(n))
    }
    Loader {
        id: dialogLoader
        active: false
        sourceComponent: Dialog {
            objectName: "deleteFolderDialog"
            readonly property var row: root.question ? root.rowOf(root.question.account, root.question.id) : null
            title: root.fill(qsTr("Delete “%1”?"), row ? root.toasts.nameOf(root.question.account, row) : "")
            body: root.questionText()
            confirmText: qsTr("Delete folder")
            danger: true
            enterConfirms: false
            onAccepted: root.agreed()
        }
    }
    function go(account, row) {
        const branch = branchOf(account, row), open = sidebarState.openFolders[account] ?? {}
        const view = shell.scope === account && branch.includes(String(shell.folderId)) ? shell.folderRow : null
        const item = {
            ask: ++asked, account, folder: row.id, name: toasts.nameOf(account, row), key: String(row.id),
            open: branch.filter(key => open[key]), view, focus: shell.folderPanel?.focusInside === true, left: ""
        }
        waiting = waiting.concat(item)
        landing = landing.filter(other => other.account !== account || keyNow(other.key) !== item.key)
        sidebarState.asked = { account, key: item.key, deleted: true, leaves: view !== null, trash: !accountOf(account).labels && row.deleteWay !== "label" }
        send(item.ask, account, row.id)
    }
    // The folder is out of its place: the person leaves it, when it was on screen.
    function leave(item) {
        if (!item.view || item.left !== "") return
        if (shell.folderId === item.view.id) shell.leaveFolder()
        item.left = shell.place
    }

    // `deleted`, `kind` and `reason` as in MailService.folderDeleted.
    function answer(ask, deleted, kind) {
        const item = waiting.find(w => w.ask === ask)
        if (!item) return
        waiting = waiting.filter(w => w !== item)
        if (kind !== "") {
            if (sidebarState.asked?.key === item.key) sidebarState.asked = null
            if (kind !== "gone") sayNo(fill(qsTr("Hyperbox did not delete %1"), item.name), qsTr("Try again"), () => start(item.account, item.folder))
            return
        }
        leave(item)
        item.deleted = deleted
        show(item)
    }
    function show(item) {
        const labels = item.deleted.labels !== null, compose = shell.compose
        const shared = group && group.labels === labels && !group.undone
            && (compose.undoAction === undoLast || compose.waitingToast?.action === undoLast)
        if (shared) group.joined = true
        const now = { labels, items: (shared ? group.items : []).concat(item), undone: false, joined: false }
        group = now
        undoLast = () => undo(now)
        const n = now.items.length
        const message = labels ? (n === 1 ? fill(qsTr("%1 deleted. Its emails stay in All Mail."), item.name) : qsTr("%1 folders deleted. Their emails stay in All Mail.").arg(n))
            : n === 1 ? fill(qsTr("%1 moved to Trash"), item.name) : qsTr("%1 folders moved to Trash").arg(n)
        compose.showToast({
            message, icon: "trash", action: qsTr("Undo"), kbd: Keymap.hint("app.undo"), undo: true, replaces: true,
            time: labels ? labelTime : undefined, onGone: () => end(now)
        }, undoLast)
    }
    // The toast is gone, and its Undo with it.
    function end(group) {
        if (group.undone || group.joined) return
        // The others went out at once.
        for (const { account, deleted } of group.items) if (deleted.labels !== null || (deleted.groups ?? null) !== null) endUndo(account, deleted)
    }

    // ---- Undo, the last one first: a folder can be inside another one of them.
    function undo(group) {
        if (group.undone) return
        group.undone = true
        const free = back.length === 0
        back = back.concat(group.items.slice().reverse())
        if (free) nextBack()
    }
    function nextBack() {
        if (!back.length) return
        backAsk = ++asked
        sendBack(backAsk, back[0].account, back[0].deleted)
    }
    // `ids`: [[old, new]], the folders that have another id now.
    function restored(ask, ids, kind) {
        if (ask !== backAsk || !back.length) return
        const item = back[0]
        back = back.slice(1)
        if (kind !== "") notBack(item, kind)
        else {
            for (const [old, id] of ids) if (old !== id) newKeys[old] = String(id)
            landing = landing.concat(item)
            land()
        }
        nextBack()
    }
    function keyNow(key) {
        while (newKeys[key]) key = newKeys[key]
        return key
    }
    // The folders that `nav` has in their places again. The view and the focus go back only after an
    // Undo, and the view only when the person is still where the delete put them.
    function land() {
        for (const item of landing) {
            const row = rowOf(item.account, Number(keyNow(item.key)))
            if (!row || inTrash(item.account, row)) continue
            landing = landing.filter(i => i !== item)
            sidebarState.reveal(item.account, row.id)
            sidebarState.setBranches(item.account, item.open.map(keyNow), true)
            sidebarState.asked = { account: item.account, key: String(row.id), hidden: row.hidden === true, moved: true }
            if (item.refused) continue
            const view = item.view && shell.place === item.left ? rowOf(item.account, Number(keyNow(String(item.view.id)))) : null
            if (view) shell.go(item.account, "", view, false)
            // The panel has the new rows after this.
            if (item.focus) Qt.callLater(() => shell.folderPanel?.focusOn(item.account, row.id))
        }
    }

    function notBack(item, kind) {
        const label = item.deleted.labels !== null
        if (kind === "exists") return taken(item.account, item.name, placeOf(item.account, Number(keyNow(String(item.deleted.parent ?? -1)))), label)
        if (kind === "refused" && (item.deleted.groups ?? null) !== null) return sayNo(fill(qsTr("%1 is deleted already. Its emails are in Trash."), item.name))
        if (kind === "refused" && label) return sayNo(fill(qsTr("%1 deleted %2 already"), accountOf(item.account)?.provider ?? "", item.name))
        sayNo(fill(qsTr("Hyperbox did not bring %1 back"), item.name), qsTr("Try again"), () => undo({ items: [item], undone: false }))
    }
    // The name of the folder with the id `parent`, or of the account for its top level.
    function placeOf(account, parent) {
        const entry = accountOf(account), row = parent >= 0 ? entry?.rows.find(r => r.place === parent) : null
        return row ? toasts.nameOf(account, row) : entry?.name ?? ""
    }
    function taken(account, name, place, label) {
        if (label) return sayNo(fill(qsTr("%1 has a folder “%2” already"), place, name))
        sayNo(fill(qsTr("%1 stays in Trash: %2 has a folder with this name already"), name, place), qsTr("Open Trash"), () => shell.go(account, "trash"))
    }

    // ---- The answers of the server, which can come much later. They change no view and no focus.
    function refused(account, folder, name, provider) {
        // A label that is back has a new id.
        const item = group?.items.find(i => i.account === account && (i.folder === folder || i.deleted.labels !== null && i.deleted.name === name))
        const row = rowOf(account, folder)
        if (item) {
            group.items = group.items.filter(i => i !== item)
            landing = landing.concat(Object.assign({}, item, { key: String(folder), refused: true }))
            land()
        }
        sayNo(fill(qsTr("%1 did not delete %2"), provider, row ? toasts.nameOf(account, row) : name), qsTr("Try again"), () => start(account, folder))
    }
    function stays(account, name, parent, isTaken, provider) {
        if (isTaken) return taken(account, name, placeOf(account, parent), false)
        sayNo(fill(qsTr("%1 did not move %2 out of Trash"), provider, name), qsTr("Open Trash"), () => shell.go(account, "trash"))
    }

    Connections {
        target: MailService
        function onFolderDeleted(ask, deleted, kind) { root.answer(ask, kind === "" ? JSON.parse(deleted) : null, kind) }
        function onFolderRestored(ask, ids, kind) { root.restored(ask, kind === "" ? JSON.parse(ids) : [], kind) }
        function onFolderDeleteRefused(json) {
            const { account, folder, name, provider } = JSON.parse(json)
            root.refused(account, folder, name, provider)
        }
        function onFolderStaysInTrash(json) {
            const { account, name, parent, taken, provider } = JSON.parse(json)
            root.stays(account, name, parent ?? -1, taken, provider)
        }
    }
}
