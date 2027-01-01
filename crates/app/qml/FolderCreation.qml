pragma ComponentBehavior: Bound
import QtQuick
import Hyperbox
import Hyperbox.Ui

// Creates folders for the whole window: what is wrong with a typed name, the requests on their way to
// a server, and the new row in the panel. The dialog "New folder" and the move picker ask here.
Item {
    id: root

    // It has no look of its own, and the layout around it gives it no place.
    visible: false

    required property var shell
    required property MailSidebarState sidebarState
    readonly property var nav: sidebarState.nav

    // The requests without an answer: { ask, account, parent, name, done, left }. `parent` is the row
    // of the folder around the new one, or null. `left`: the person closed the place that asked.
    property var waiting: []
    property int asked: 0
    // A property for the tests: the demo answers at once.
    property var send: (ask, account, parent, name) => MailService.createFolder(ask, account, parent, name)
    // The new folders that have no row yet: { account, folder, name, says }. `says`: a toast names it.
    property var landing: []
    // The folder that gets the focus: { folder, landed }, from the answer until its dialog is closed.
    property var focusNext: null
    // The folder that the move picker just made: the toast of the move says that it is new.
    property real newest: -1
    function takeNew(folder) {
        const made = folder >= 0 && folder === newest
        if (made) newest = -1
        return made
    }

    readonly property alias dialog: dialogLoader.item
    readonly property alias place: placeLoader.item

    onWaitingChanged: sidebarState.making = waiting.filter(r => r.left)
        .map(r => ({ account: r.account, parent: r.parent ? sidebarState.rowKey(r.parent) : "", name: r.name, id: -100 - r.ask }))
    onNavChanged: if (landing.length > 0 || waiting.length > 0) Qt.callLater(land)

    // ---- The name.
    function accountOf(id) { return nav.accounts.find(a => a.id === id) ?? null }
    function takes(row) { return (row.menu ?? []).some(command => command.id === "create") }
    // Two signs for one letter are one name; capitals do not count, as for most servers.
    function same(a, b) { return a.normalize("NFC").toLowerCase() === b.normalize("NFC").toLowerCase() }
    function inside(entry, parent) {
        const key = parent ? sidebarState.rowKey(parent) : ""
        return entry.rows.filter(row => String(row.parent ?? "") === key)
    }
    // The folder that `text` means, from the row `base` or from the top level (null): "Clients/Acme" is
    // Acme in Clients. { parent, name, bad, live }: `bad` says what is wrong, and with `live` it shows
    // while the person types.
    function check(account, base, text) {
        const entry = accountOf(account)
        if (!entry) return { parent: base, name: text.trim(), bad: "", live: false }
        const start = base ? entry.rows.find(row => row.id === base.id) ?? null : null
        if (base && !start && entry.listed) return { parent: base, name: text.trim(), bad: goneText(base.label), live: true }
        // The top level of Proton is its folder "Folders".
        const typed = wish(entry, start ?? base ?? entry.rows.find(row => row.id === entry.root) ?? null, text)
        if (typed.bad) return typed
        const problem = problemOf(entry, typed.parent, typed.name)
        // "Clients/" is on its way to "Clients/Acme".
        if (/[\/›]\s*$/.test(text)) problem.live = false
        return Object.assign(typed, problem)
    }
    function wish(entry, base, text) {
        const whole = { parent: base, name: text.trim(), bad: "", live: false }
        const parts = text.split(/[\/›]/).map(part => part.trim())
        if (parts.length < 2) return whole
        // A "/" at the start or the end says nothing.
        if (parts[0] === "") parts.shift()
        if (parts.length && parts[parts.length - 1] === "") parts.pop()
        if (parts.includes("")) return Object.assign(whole, { bad: qsTr("Type a name between the “/” signs.") })
        if (parts.length < 2) return Object.assign(whole, { name: parts[0] ?? "" })
        let parent = base
        for (const part of parts.slice(0, -1)) {
            const rows = inside(entry, parent)
            const row = rows.find(row => same(row.label, part)) ?? rows.find(row => FolderFind.fold(row.label).flat === FolderFind.fold(part).flat)
            if (!row) return Object.assign(whole, { bad: qsTr("There is no folder “%1”. Create it first.").arg(part) })
            if (row.hidden) return Object.assign(whole, { bad: qsTr("“%1” is a hidden folder. Show it first.").arg(row.label) })
            parent = row
        }
        return { parent, name: parts[parts.length - 1], bad: "", live: false }
    }
    function problemOf(entry, parent, name) {
        const no = (bad, live) => ({ bad, live })
        if (parent ? !takes(parent) : !entry.creates)
            return no(qsTr("Hyperbox cannot create a folder in %1. Choose another place.").arg(parent ? parent.label : entry.name), false)
        const problem = nameProblem(entry, parent, name)
        if (problem.bad === "" && waiting.some(r => r.left && r.account === entry.id && r.parent?.id === parent?.id && same(r.name, name)))
            return no(existsText(name), true)
        return problem
    }
    // What is wrong with `name` for a folder in `parent` (a row, or null): { bad, live }. `own` is the row
    // of the folder when it has a name already.
    function nameProblem(entry, parent, name, own = null) {
        const no = (bad, live) => ({ bad, live })
        if (name === "") return no(qsTr("Type a name for the folder."), false)
        // No server refuses the "/" of each name, and a new folder takes it as a path: here it would be one too.
        const sign = entry.separator !== "" ? entry.separator : own ? "/" : ""
        // A label without a label for its first part has the whole path as its name.
        const before = own ? own.label.lastIndexOf(sign) + 1 : 0
        const last = before > 0 && name.startsWith(own.label.slice(0, before)) ? name.slice(before) : name
        if (last.trim() === "") return no(qsTr("Type a name for the folder."), false)
        if (sign === "/" && last.includes(sign) && (own?.menu ?? []).some(command => command.id === "move"))
            return no(qsTr("Use “Move folder…” to change the place of a folder."), true)
        if (sign !== "" && last.includes(sign))
            return no(both(qsTr("%1 does not allow “%2” in a name. Choose another name."), sign === "/" ? "Hyperbox" : entry.provider, sign), true)
        if (name.length > entry.nameLimit)
            return no(both(qsTr("%1 allows %2 characters. Type a shorter name."), entry.provider, entry.nameLimit), true)
        const near = inside(entry, parent).find(row => row.id !== own?.id && same(row.label, name))
        if (near?.hidden) return no(qsTr("“%1” is already a hidden folder. Show it, or choose another name.").arg(near.label), true)
        return near ? no(existsText(near.label), true) : no("", false)
    }
    // A name can hold "%2": the two go in at once.
    function both(words, one, two) { return words.replace(/%[12]/g, n => n === "%1" ? one : two) }
    function existsText(name) { return qsTr("“%1” exists already. Choose another name.").arg(name) }
    function goneText(name) { return qsTr("%1 was deleted on another device. Choose another place.").arg(name) }
    function slowText(account) { return qsTr("%1 is slow to answer. Hyperbox is still waiting.").arg(accountOf(account)?.provider ?? "") }
    // `kind` and `reason` as in MailService.folderCreated.
    function refusal(request, kind, reason) {
        const provider = accountOf(request.account)?.provider ?? ""
        switch (kind) {
        case "exists": return existsText(request.name)
        case "gone": return request.parent ? goneText(request.parent.label) : qsTr("%1 did not create the folder. Try again.").arg(provider)
        case "offline": return sidebarState.offlineText
        case "signIn": return qsTr("%1 did not create the folder. Sign in again.").arg(provider)
        case "refused": return both(qsTr("%1 did not create the folder. %2"), provider, reason)
        }
        return qsTr("%1 did not create the folder. Try again.").arg(provider)
    }

    // ---- The request.
    // `done(folder, reason)` has the id of the new folder, or -1 and why not. It does not run for a
    // place that closed (`leave`): that answer moves nothing.
    function create(account, parent, name, done, says = true) {
        const ask = ++asked
        waiting = waiting.concat({ ask, account, parent, name, done, says, left: false })
        send(ask, account, parent ? parent.id : -1, name)
        return ask
    }
    // The place closed before the answer: the folder shows in the panel with a spinner.
    function leave(ask) {
        const request = waiting.find(r => r.ask === ask)
        if (!request) return
        waiting = waiting.map(r => r === request ? Object.assign({}, r, { left: true }) : r)
        openInside(request)
    }
    function openInside(request) {
        if (!request.parent) return sidebarState.openGroup(request.account)
        sidebarState.openAround(request.account, request.parent.id)
        sidebarState.setBranches(request.account, [sidebarState.rowKey(request.parent)], true)
    }
    function answer(ask, folder, kind, reason) {
        const request = waiting.find(r => r.ask === ask)
        if (!request) return
        if (folder < 0) {
            waiting = waiting.filter(r => r !== request)
            const why = refusal(request, kind, reason)
            if (!request.left) return request.done(-1, why)
            const provider = accountOf(request.account)?.provider ?? ""
            shell.compose.showToast({
                message: both(qsTr("%1 did not create %2"), provider, request.name), tone: "error", action: qsTr("Try again")
            }, () => openWith(request.account, request.parent, request.name, why))
            return
        }
        landing = landing.concat({ account: request.account, folder, name: request.name, left: request.left, says: request.says || request.left, ask })
        // A folder that waits in the panel keeps its row until the real one is there.
        if (!request.left) {
            waiting = waiting.filter(r => r !== request)
            request.done(folder, "")
        }
        land()
    }
    // The new folders whose rows the panel has now: they show, with one soft fill.
    function land() {
        const here = landing.filter(made => accountOf(made.account)?.rows.some(row => row.id === made.folder))
        // The account is gone.
        landing = landing.filter(made => accountOf(made.account) && !here.includes(made))
        waiting = waiting.filter(r => !here.some(made => made.ask === r.ask) && accountOf(r.account))
        for (const made of here) {
            sidebarState.openAround(made.account, made.folder)
            sidebarState.asked = { account: made.account, key: String(made.folder), hidden: false, made: true }
            if (focusNext?.folder === made.folder) focusNext = Object.assign({}, focusNext, { landed: true })
            if (made.says && (made.left || !shell.folderPanel)) say(made)
        }
        giveFocus()
    }
    function say(made) {
        const message = qsTr("%1 created").arg(made.name)
        if (shell.folderPanel) return shell.compose.showToast({ message, icon: "check" })
        shell.compose.showToast({ message, icon: "check", action: qsTr("Open") }, () => {
            const row = accountOf(made.account)?.rows.find(row => row.id === made.folder)
            if (row) shell.go(made.account, "", row, true)
        })
    }
    // A popup gives the focus back when it is gone, so the new row gets it after that.
    function giveFocus() {
        if (!focusNext?.landed || dialogLoader.item?.visible) return
        const { account, folder } = focusNext
        focusNext = null
        shell.folderPanel?.focusOn(account, folder)
    }

    // ---- The dialog and the picker "New folder in".
    // `base`: the row of the folder around the new one, or null for the top level.
    function open(account, base = null) { openWith(account, base, "", "") }
    function openWith(account, base, text, error) {
        if (!accountOf(account)) return
        dialogLoader.active = true
        dialogLoader.item.show(account, base, text, error)
    }
    // The places are in many accounts: which one first.
    function choose() {
        placeLoader.active = true
        placeLoader.item.show()
    }

    Connections {
        target: MailService
        function onFolderCreated(ask, folder, kind, reason) { root.answer(ask, folder, kind, reason) }
    }
    Loader {
        id: dialogLoader
        active: false
        sourceComponent: NewFolderDialog {
            creation: root
            onMade: (account, folder, panel) => { if (panel) root.focusNext = { account, folder, landed: false } }
            onClosed: root.giveFocus()
        }
    }
    Loader {
        id: placeLoader
        active: false
        sourceComponent: NewFolderPlace {
            creation: root
            onShortcutsRequested: { close(); root.shell.openShortcutSheet("palette") }
        }
    }
}
