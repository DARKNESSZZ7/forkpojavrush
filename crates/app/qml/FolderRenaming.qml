pragma ComponentBehavior: Bound
import QtQuick
import Hyperbox
import Hyperbox.Ui

// Renames folders for the whole window: the field in the row of a folder (`Sidebar.renaming`), what
// is wrong with a typed name, and the requests on their way to a server.
Item {
    id: root

    // It has no look of its own, and the layout around it gives it no place.
    visible: false

    required property var shell
    required property MailSidebarState sidebarState
    // It has the rules of a name.
    required property FolderCreation creation
    readonly property var nav: sidebarState.nav

    // The open name: { account, folder, old, text, error, quiet, gone, ask }, or null. `quiet`: the
    // error is not about the name. `ask`: the request that it waits for, or 0.
    property var open: null
    // The requests: { ask, account, folder, old, name, done }. `done`: the server has the new name,
    // and the folder list does not have it yet.
    property var waiting: []
    property int asked: 0
    // A property for the tests: the demo answers at once.
    property var send: (ask, account, folder, name) => MailService.renameFolder(ask, account, folder, name)

    // The open name as `Sidebar.renaming` wants it.
    readonly property var field: open === null ? null : {
        account: open.account, folder: open.folder, name: open.old, text: open.text,
        note: wait.slow ? creation.slowText(open.account) : open.error,
        bad: open.error !== "" && !open.quiet, busy: open.ask > 0, spins: wait.spins
    }
    SlowAnswer {
        id: wait
        waiting: (root.open?.ask ?? 0) > 0
    }

    // The rows of the names that wait with no field open.
    function showWaiting() {
        sidebarState.naming = waiting.filter(r => r.ask !== open?.ask).map(({ account, folder, name, done }) => ({ account, folder, name, done }))
    }
    onWaitingChanged: showWaiting()
    onOpenChanged: if (waiting.length > 0) showWaiting()

    onNavChanged: {
        // At once: the panel takes the new rows after this, and has to know whose they are.
        if (waiting.length > 0) land()
        if (open && !open.ask && !open.gone && accountOf(open.account)?.listed !== false && !rowOf(open.account, open.folder))
            change({ gone: true, quiet: false, error: qsTr("This folder was deleted on another device. The new name is not saved.") })
    }
    // A panel that closes is a click outside.
    readonly property bool panelShows: shell.folderPanel !== null
    onPanelShowsChanged: if (!panelShows && open) open.ask ? close() : save(true)

    function accountOf(id) { return nav.accounts.find(a => a.id === id) ?? null }
    function rowOf(account, folder) { return accountOf(account)?.rows.find(row => row.id === folder && row.folder !== "") ?? null }
    function change(values) { open = Object.assign({}, open, values) }

    // ---- The field.
    // `text`, `error` and `quiet`: what it starts with after a name that did not go.
    function openName(account, folder, text, error, quiet) {
        const row = rowOf(account, folder)
        if (!row) return
        if (open) open.ask ? close() : save(true)
        sidebarState.reveal(account, folder)
        if (!panelShows) shell.focusFolders()
        open = { account, folder, old: row.label, text, error, quiet, gone: false, ask: 0 }
    }
    function start(account, row) { openName(account, row.id, row.label, "", false) }
    // The key: the folder that has the focus in the panel, else the one on screen.
    function startHere() {
        const id = shell.folderPanel?.focusFolder ?? -1
        for (const account of nav.accounts) {
            const row = id >= 0 ? account.rows.find(row => row.id === id)
                : account.id === shell.scope && shell.folderRow ? rowOf(account.id, shell.folderId) : null
            if (!row) continue
            if (!(row.menu ?? []).some(command => command.id === "rename") || waiting.some(r => r.account === account.id && r.folder === row.id)) return
            if (sidebarState.offline(account.id)) return shell.compose.showToast({ message: qsTr("Connect to the internet to rename a folder"), icon: "info" })
            return start(account.id, row)
        }
    }
    function edit(text) {
        if (!open || open.ask || open.gone) return
        const row = rowOf(open.account, open.folder), name = text.trim()
        const problem = row && name !== row.label ? problemOf(row, name) : null
        change({ text, error: problem?.live ? problem.bad : "", quiet: false })
    }
    // What is wrong with the name: { bad, live }, and { near } with the folder that has it.
    function problemOf(row, name) {
        const entry = accountOf(open.account)
        const parent = entry.rows.find(r => sidebarState.rowKey(r) === String(row.parent ?? "")) ?? null
        const near = creation.inside(entry, parent).find(r => r.id !== row.id && creation.same(r.label, name))
        return Object.assign(creation.nameProblem(entry, parent, name, row), { near, place: parent ? parent.label : entry.name })
    }
    // `left`: the person went to another place, so the field closes in each case.
    function save(left) {
        if (!open || open.ask) return
        const { account, folder, text, gone } = open, name = text.trim(), row = rowOf(account, folder)
        if (gone || !row || name === row.label) return close()
        const off = sidebarState.offline(account)
        const problem = off ? { bad: sidebarState.renameOfflineText } : problemOf(row, name)
        if (problem.bad) {
            if (!left) return change({ error: problem.bad, quiet: off })
            close()
            const message = problem.near ? fill(qsTr("%1 has a folder “%2” already, so %3 kept its name"), problem.place, problem.near.label, row.label)
                : off ? fill(qsTr("Hyperbox is offline, so %1 kept its name"), row.label)
                : name === "" ? fill(qsTr("The name was empty, so %1 kept its name"), row.label)
                : fill(qsTr("This name is not possible, so %1 kept its name"), row.label)
            return sayNo(message, account, folder, text, problem.bad, off)
        }
        const ask = ++asked
        change({ ask, error: "", quiet: false })
        waiting = waiting.concat({ ask, account, folder, old: row.label, name, done: false })
        send(ask, account, folder, name)
    }
    // A request goes on, and the row shows its name.
    function close() { open = null }

    // ---- The answer. `kind` and `reason` as in MailService.folderRenamed.
    function answer(ask, folder, kind, reason) {
        const request = waiting.find(r => r.ask === ask)
        if (!request) return
        const held = open?.ask === ask
        if (folder >= 0) {
            waiting = waiting.map(r => r === request ? Object.assign({}, r, { done: true }) : r)
            if (held) close()
            return land()
        }
        const error = refusal(request, kind, reason), quiet = kind === "offline"
        if (held) change({ ask: 0, error, quiet, gone: kind === "gone" })
        waiting = waiting.filter(r => r !== request)
        if (held || !rowOf(request.account, request.folder)) return
        sayNo(fill(qsTr("%1 did not rename %2"), accountOf(request.account).provider, request.old), request.account, request.folder, request.name, error, quiet)
    }
    function refusal(request, kind, reason) {
        const provider = accountOf(request.account)?.provider ?? ""
        switch (kind) {
        case "exists": return creation.existsText(request.name)
        case "gone": return qsTr("This folder was deleted on another device. The new name is not saved.")
        case "offline": return sidebarState.renameOfflineText
        case "signIn": return qsTr("%1 did not rename the folder. Sign in again.").arg(provider)
        case "refused": return fill(qsTr("%1 did not rename the folder. %2"), provider, reason)
        }
        return qsTr("%1 did not rename the folder. Try again.").arg(provider)
    }
    function sayNo(message, account, folder, text, error, quiet) {
        shell.compose.showToast({ message, tone: "error", action: qsTr("Rename") }, () => openName(account, folder, text, error, quiet))
    }
    // A name can hold "%2": all go in at once.
    function fill(words, ...parts) { return words.replace(/%[1-3]/g, n => parts[n[1] - 1]) }
    // The renamed folders that the folder list has now: their rows go to their new places.
    function land() {
        const here = waiting.filter(r => r.done && ![r.old, undefined].includes(rowOf(r.account, r.folder)?.label))
        // A request of a folder or an account that is gone shows nothing; its answer can come still.
        const left = waiting.filter(r => !here.includes(r) && !(r.done && !rowOf(r.account, r.folder)))
        if (left.length !== waiting.length) waiting = left
        for (const { account, folder } of here) sidebarState.asked = { account, key: String(folder), hidden: false, named: true }
    }

    Connections {
        target: MailService
        function onFolderRenamed(ask, folder, kind, reason) { root.answer(ask, folder, kind, reason) }
    }
}
