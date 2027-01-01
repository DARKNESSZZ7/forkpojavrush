pragma ComponentBehavior: Bound
import QtQuick
import Hyperbox
import Hyperbox.Ui

// Moves folders for the whole window: the picker of the new place, the row that goes there, and the
// toast with its Undo (board Folders, states move-folder and move-folder-done).
Item {
    id: root

    // It has no look of its own, and the layout around it gives it no place.
    visible: false

    required property var shell
    required property MailSidebarState sidebarState
    // It knows the names and what is inside a folder.
    required property FolderCreation creation
    required property FolderToasts toasts
    readonly property var nav: sidebarState.nav

    // The moves on their way: { ask, account, folder, name, from, to, undoes, opened, done, landed }.
    // `from` and `to` are places: { parent, key, name }, with parent -1 and key "" for the top level.
    // `undoes`: the move that this one takes back. `opened`: the keys of the folders that it opened.
    // `done`: Hyperbox keeps the move. `landed`: the folder list has it.
    property var waiting: []
    property int asked: 0
    // A property for the tests: the demo answers at once.
    property var send: (ask, account, folder, parent) => MailService.moveFolder(ask, account, folder, parent)
    // The moved folder that gets the focus when the picker is gone: { account, folder, landed }.
    property var focusNext: null

    readonly property alias picker: pickerLoader.item

    // At once: the panel takes the new rows after this, and has to know whose they are.
    onNavChanged: if (waiting.length > 0) land()

    // Of this `nav`: in onNavChanged, `creation` can still have the old one.
    function accountOf(id) { return nav.accounts.find(a => a.id === id) ?? null }
    function rowOf(account, folder) { return accountOf(account)?.rows.find(row => row.id === folder && row.folder !== "") ?? null }
    function parentOf(entry, key) { return entry.rows.find(row => sidebarState.rowKey(row) === key) ?? null }
    function placeOf(entry, parent, key) {
        const row = key === "" ? null : parentOf(entry, key)
        return { parent, key, name: row ? toasts.nameOf(entry.id, row) : entry.name }
    }
    // A name can hold "%2": all go in at once.
    function fill(words, ...parts) { return words.replace(/%[1-3]/g, n => parts[n[1] - 1]) }

    function choose(account, row) {
        const entry = accountOf(account)
        if (!entry) return
        const fromPanel = shell.folderPanel?.focusInside === true
        pickerLoader.active = true
        pickerLoader.picked = (parent, key) => {
            if (fromPanel) focusNext = { account, folder: row.id, landed: false }
            start(account, row.id, placeOf(entry, parent, key), null)
        }
        pickerLoader.item.show(entry, row)
    }
    function start(account, folder, to, undoes) {
        const entry = accountOf(account), row = rowOf(account, folder)
        if (!row) return
        const ask = ++asked
        // The last choice counts: an earlier one of this folder says nothing more.
        waiting = waiting.filter(m => m.account !== account || m.folder !== folder).concat({
            ask, account, folder, to, undoes, name: toasts.nameOf(account, row), from: placeOf(entry, -1, String(row.parent ?? "")),
            opened: [], done: false, landed: false
        })
        send(ask, account, folder, to.parent)
    }

    // `parent`, `kind` and `reason` as in MailService.folderMoved.
    function answer(ask, parent, kind) {
        const move = waiting.find(m => m.ask === ask)
        if (!move) return
        if (kind !== "") {
            waiting = waiting.filter(m => m !== move)
            if (focusNext?.folder === move.folder) focusNext = null
            return failed(move, kind)
        }
        move.done = true
        move.from.parent = parent
        land()
        if (move.undoes) return
        toasts.show(move.to.key === "" ? fill(qsTr("%1 moved to the top level"), move.name) : fill(qsTr("%1 moved to %2"), move.name, move.to.name),
                    () => undo(move), true)
    }
    function failed(move, kind) {
        const { account, folder, name, to, undoes } = move
        if (kind === "exists") return sayNo(undoes ? staysText(move) : fill(qsTr("%1 did not move: %2 has a folder with this name already"), name, to.name))
        if (kind === "gone") return sayNo(undoes ? fill(qsTr("%1 stays in its new place: %2 was deleted on another device"), name, to.name)
            : fill(qsTr("%1 did not move: the folder or its new place was deleted on another device"), name))
        sayNo(fill(qsTr("Hyperbox did not move %1"), name), () => start(account, folder, to, undoes))
    }
    function staysText(move) { return fill(qsTr("%1 stays in its new place: %2 has a folder with this name already"), move.name, move.to.name) }
    function sayNo(message, again) {
        shell.compose.showToast(Object.assign({ message, tone: "error" }, again ? { action: qsTr("Try again") } : {}), again)
    }

    function undo(move) {
        const entry = accountOf(move.account), row = rowOf(move.account, move.folder)
        if (!row) return
        const parent = parentOf(entry, move.from.key)
        if ((parent || move.from.key === "") && creation.inside(entry, parent).some(r => r.id !== row.id && !r.category && creation.same(r.label, row.label)))
            // The button of a toast closes its toast after this, so the answer comes after that.
            return Qt.callLater(sayNo, staysText({ name: move.name, to: move.from }))
        start(move.account, move.folder, move.from, move)
    }

    // The moves that the folder list has now: their rows go to their new places.
    function land() {
        const gone = []
        for (const move of waiting) {
            const row = rowOf(move.account, move.folder)
            if (!row && move.done) gone.push(move)
            if (!row || move.landed || String(row.parent ?? "") !== move.to.key) continue
            move.landed = true
            move.opened = sidebarState.reveal(move.account, move.folder) ?? []
            if (move.undoes) closeAgain(move)
            sidebarState.asked = { account: move.account, key: String(move.folder), hidden: row.hidden === true, moved: true }
            if (focusNext?.folder === move.folder) focusNext = Object.assign({}, focusNext, { landed: true })
        }
        const left = waiting.filter(m => !gone.includes(m) && !(m.done && m.landed))
        if (left.length !== waiting.length) waiting = left
        giveFocus()
    }
    // The folders that the move opened close again, but not the ones around the folder now.
    function closeAgain(move) {
        const entry = accountOf(move.account), around = new Set()
        for (let key = move.to.key; key && !around.has(key); key = String(parentOf(entry, key)?.parent ?? "")) around.add(key)
        sidebarState.setBranches(move.account, move.undoes.opened.filter(key => !around.has(key)), false)
    }
    // A popup gives the focus back when it is gone, so the row gets it after that.
    function giveFocus() {
        if (!focusNext?.landed || pickerLoader.item?.visible) return
        const { account, folder } = focusNext
        focusNext = null
        // The panel has the new rows after this.
        Qt.callLater(() => shell.folderPanel?.focusOn(account, folder))
    }

    // `folderMoveRefused` of MailService: the folder is where it was, and the view stays as it is.
    function refused(account, folder, name, parent, provider) {
        waiting = waiting.filter(m => m.account !== account || m.folder !== folder)
        if (focusNext?.folder === folder) focusNext = null
        const row = rowOf(account, folder)
        sayNo(fill(qsTr("%1 did not move %2"), provider, row ? toasts.nameOf(account, row) : name), () => {
            const entry = accountOf(account), place = entry?.rows.find(r => r.place === parent)
            if (entry) start(account, folder, placeOf(entry, parent, place && parent >= 0 ? sidebarState.rowKey(place) : ""), null)
        })
    }

    Connections {
        target: MailService
        function onFolderMoved(ask, parent, kind, reason) { root.answer(ask, parent, kind) }
        function onFolderMoveRefused(json) {
            const { account, folder, name, parent, provider } = JSON.parse(json)
            root.refused(account, folder, name, parent ?? -1, provider)
        }
    }

    Loader {
        id: pickerLoader
        property var picked: null
        active: false
        sourceComponent: FolderPlaces {
            creation: root.creation
            onChosen: (parent, key) => pickerLoader.picked(parent, key)
            onClosed: root.giveFocus()
        }
    }
}
