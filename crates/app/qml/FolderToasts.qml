import QtQml
import Hyperbox
import Hyperbox.Ui

// The toasts of a thread that got a folder or left one, and of a folder that is hidden or shows
// again (board Folders, states add-done, remove-done, hide and show).
QtObject {
    id: root

    required property var shell
    required property var compose

    // The removals that the toast on screen is about, { name, undo }, all of `thread`. Removals of
    // one thread one after the other share one toast and one Undo.
    property var left: []
    property real thread: -1
    property var undoLeft: null

    // `threadsFiled` of ThreadListModel. A second press on a remove button changes nothing.
    function filed(filing, changed, undo, refused) {
        const fresh = shell.folderCreation.takeNew(filing.folder)
        if (changed === 0 && !filing.added) return
        if (filing.added) {
            const message = changed === 0 ? qsTr("Already in %1").arg(filing.name)
                : (fresh ? qsTr("Added %1 to the new folder %2") : qsTr("Added %1 to %2")).arg(shell.threadCount(changed)).arg(filing.name)
            if (changed === 0) compose.showToast({ message, icon: "check" })
            else show(message, () => MailService.undoAction(undo), !refused)
            return
        }
        const shared = undoLeft !== null && compose.undoAction === undoLeft && thread === filing.threads[0]
        left = (shared ? left : []).concat({ name: filing.name, undo })
        thread = filing.threads[0]
        const items = left
        undoLeft = () => items.slice().reverse().forEach(item => MailService.undoAction(item.undo))
        show(words(items), undoLeft, !refused)
    }
    // A name can hold "%3": the two names go in at once.
    function words(items) {
        const one = shell.threadCount(1)
        return items.length === 1 ? qsTr("Removed %1 from %2").arg(one).arg(items[0].name)
            : items.length === 2 ? qsTr("Removed %1 from %2 and %3").arg(one).replace(/%[23]/g, n => items[n[1] - 2].name)
            : qsTr("Removed %1 from %2 folders").arg(one).arg(items.length)
    }
    // A folder's own name, with the folders around it while another one of the account has that name.
    function nameOf(account, row) {
        const same = (shell.nav.accounts.find(a => a.id === account)?.rows ?? [])
            .filter(other => other.folder !== "" && other.label.toLowerCase() === row.label.toLowerCase())
        const path = row.path ?? []
        if (same.length < 2 || path.length < 2) return row.label
        return (path.length > 3 ? [path[0], "…", path[path.length - 1]] : path).join(" › ")
    }
    // The person hid these folders, or they show again: `row` and the ones that went with it.
    function hidden(account, row, folders, hidden) {
        show((hidden ? qsTr("%1 is hidden. Other mail apps can hide it too.") : qsTr("%1 is back in the list")).arg(nameOf(account, row)),
             () => shell.hideFolders(account, row, folders, !hidden), true)
    }
    // `folderRefused` of MailService: the folder is where it was.
    function hideRefused(account, row, hidden, provider) {
        const names = [provider, nameOf(account, row)]
        compose.showToast({
            message: (hidden ? qsTr("%1 did not hide %2") : qsTr("%1 did not show %2")).replace(/%[12]/g, n => names[n[1] - 1]),
            tone: "error", action: qsTr("Try again")
        }, () => shell.hideFolders(account, row, [row.id], hidden))
    }
    function show(message, undo, replaces) {
        compose.showToast({ message, icon: "check", action: qsTr("Undo"), kbd: Keymap.hint("app.undo"), undo: true, replaces }, undo)
    }
    // `filingRefused` of MailService: the threads are where they were.
    function refused(filing) {
        undoLeft = null
        const message = filing.added ? qsTr("%1 did not add %2 to %3") : qsTr("%1 did not remove %2 from %3")
        compose.showToast({
            message: message.arg(filing.provider).arg(shell.threadCount(filing.threads.length)).arg(filing.name),
            tone: "error", action: qsTr("Try again")
        }, () => shell.threads.fileThreads(JSON.stringify({
            threads: filing.threads, account: filing.account, folder: filing.folder, name: filing.name,
            added: filing.added, leaves: false
        })))
    }
}
