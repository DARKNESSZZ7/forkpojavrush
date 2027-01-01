import QtCore
import QtQuick
import Hyperbox

// The sidebar's accounts and counts: each account's entry with its open state, its health and its
// new mail, the folders that are open in each account, and the marks of the mail the person already
// looked at (notifications.md C2). AppShell makes one and keeps its inputs.
QtObject {
    id: sidebarState

    // The mail sync status, for each account's health (S6).
    required property MailStatus mailStatus
    required property real scope
    // An Inbox of `scope`, or the Unified Inbox, is on screen and the window has focus.
    required property bool looking

    // Not read-only for tst_SameNameFolders.qml: every folder of the demo has its own name.
    property var nav: withProblems(JSON.parse(boxes.json))
    // Mail that comes while you look at its Inbox is not new (C2).
    onNavChanged: {
        markNow(lookedAt.filter(id => nav.accounts.find(a => a.id === id)?.new > 0))
        forgetGone()
    }
    // Each account's sidebar entry with its open state, its health (S6) and its new mail. An Inbox
    // on screen shows no new mail (notifications.md C2).
    property var openAccounts: ({})
    readonly property var sidebarAccounts: nav.accounts.map(a => Object.assign({}, a, mailStatus.health(a), {
        open: openAccounts[a.id] === true, new: lookedAt.includes(a.id) ? 0 : a.new ?? 0,
        createOff: offline(a.id) ? offlineText : "", renameOff: offline(a.id) ? renameOfflineText : "",
        removeOff: offline(a.id) ? removeOfflineText : "", rows: withNaming(a.id, withMaking(withoutRemoved(a))) }))
    readonly property string offlineText: qsTr("Connect to the internet to create a folder.")
    readonly property string renameOfflineText: qsTr("Connect to the internet to rename a folder.")
    readonly property string removeOfflineText: qsTr("Connect to the internet to delete a folder forever.")
    property var offlineAccounts: mailStatus.syncStates.filter(s => s.state === "offline").map(s => s.id)
    function offline(account) { return offlineAccounts.includes(account) }

    // The folders in Trash that go for good, before `nav` is without them: { account, folder, keys },
    // with the keys of the rows that go.
    property var removed: []
    function withoutRemoved(account) {
        const keys = [].concat(...removed.filter(r => r.account === account.id).map(r => r.keys))
        return keys.length ? Object.assign({}, account, { rows: account.rows.filter(row => !keys.includes(rowKey(row))) }) : account
    }

    // The new folders that wait for the server with no dialog open: { account, parent (the key of a
    // row, or ""), name, id }. Each one has a row until the folder itself is in `nav`.
    property var making: []
    function withMaking(account) {
        return making.filter(made => made.account === account.id).reduce((rows, made) => {
            const at = rows.findIndex(row => rowKey(row) === made.parent), parent = rows[at] ?? null
            if (made.parent !== "" && !parent) return rows
            const beside = rows.filter(row => String(row.parent ?? "") === made.parent && row.folder !== "" && !row.category && !row.hidden)
            if (beside.some(row => row.label === made.name)) return rows
            // Before the next name; else after all that is inside the parent.
            const next = beside.find(row => row.label.localeCompare(made.name) > 0)
            let place = next ? rows.indexOf(next) : parent ? at + 1 : rows.length
            if (!next && parent) while (place < rows.length && rows[place].depth > parent.depth) ++place
            return rows.slice(0, place).concat({
                key: "", id: made.id, folder: made.name, label: made.name, icon: "folder", depth: parent ? parent.depth + 1 : 0,
                parent: made.parent, path: (parent?.path ?? []).concat(made.name), holdsMail: true, hidden: false, menu: [],
                category: false, count: 0, making: true
            }, rows.slice(place))
        }, account.rows)
    }
    // The new names that wait for the server with no field open: { account, folder, name, done }. Their
    // rows show them until `nav` has them. `done`: the server has the name, so no spinner.
    property var naming: []
    function withNaming(account, rows) {
        const names = naming.filter(n => n.account === account)
        if (!names.length) return rows
        return rows.map(row => {
            const now = names.find(n => n.folder === row.id)
            return now ? Object.assign({}, row, { label: now.name, path: row.path.slice(0, -1).concat(now.name), naming: now.done ? "done" : "waits" }) : row
        })
    }

    // The folders that are open: { account id: { a row's key: true } }, where the key of a row is
    // its folder's id or its mailbox's key (`rowKey`), and "hidden" is the block of the hidden ones. Kept between runs in the settings file, with
    // the account's address as the marks are, because it is a choice of this computer's window. An
    // account without a choice shows what is inside its Inbox. Apart from `sidebarAccounts`, so a
    // folder that opens makes no account entry again.
    readonly property var openFolders: {
        const saved = JSON.parse(branches.open)
        const open = {}
        for (const [id, mark] of JSON.parse(accountMarks)) {
            open[id] = {}
            for (const key of saved[mark] ?? ["inbox"]) open[id][key] = true
        }
        return open
    }
    // Text, so a new count in `nav` does not make `openFolders` again.
    readonly property string accountMarks: JSON.stringify(nav.accounts.map(a => [a.id, markKey(a)]))
    // Gives each row whose folder did not open the words for its sign and for the note over its list.
    function withProblems(nav) {
        for (const a of nav.accounts)
            for (const row of a.rows)
                if (row.unopened) row.problem = qsTr("%1 did not open this folder").arg(a.provider)
        return nav
    }
    // The words for the folder on screen, "" when it opens: `folder` is its row, or null for a mailbox.
    function problemOf(account, mailbox, folder) {
        const rows = nav.accounts.find(a => a.id === account)?.rows ?? []
        return (folder ?? rows.find(row => row.folder === "" && row.key === mailbox))?.problem ?? ""
    }
    function rowKey(row) { return row.folder !== "" ? String(row.id) : row.key }
    // Opens or closes the rows with these keys.
    function setBranches(account, keys, open) {
        const entry = nav.accounts.find(a => a.id === account)
        if (!entry || !keys.length) return
        const now = Object.assign({}, openFolders[account])
        for (const key of keys) {
            if (open) now[key] = true
            else delete now[key]
        }
        const saved = JSON.parse(branches.open)
        saved[markKey(entry)] = Object.keys(now)
        branches.open = JSON.stringify(saved)
    }
    // The folder that the person hides, shows, creates, renames, moves or deletes, for the panel (`Sidebar.asked`).
    property var asked: null
    // Opens what this folder is in, so its row shows: a hidden one is in the block of the hidden ones.
    function reveal(account, folder) {
        const hidden = nav.accounts.find(a => a.id === account)?.rows.some(row => row.id === folder && row.hidden)
        if (!hidden) return openAround(account, folder)
        openGroup(account)
        if (!openFolders[account]?.hidden) setBranches(account, ["hidden"], true)
    }
    function openGroup(account) {
        if (!openAccounts[account]) openAccounts = Object.assign({}, openAccounts, { [account]: true })
    }
    // Opens the account's group and each folder around this one. Gives the keys of the ones that it opened.
    function openAround(account, folder) {
        const rows = new Map((nav.accounts.find(a => a.id === account)?.rows ?? []).map(row => [rowKey(row), row]))
        if (!rows.has(String(folder))) return []
        openGroup(account)
        const around = []
        for (let key = rows.get(String(folder)).parent; key && !around.includes(key); key = rows.get(key)?.parent)
            around.push(key)
        const closed = around.filter(key => !openFolders[account]?.[key])
        setBranches(account, closed, true)
        return closed
    }
    // Drops the folders and the accounts that are gone. The rows of an account
    // whose folder list is not known are only its mailboxes, so it keeps every key.
    function forgetGone() {
        if (!nav.accounts.length) return
        const saved = JSON.parse(branches.open)
        const kept = {}
        for (const a of nav.accounts) {
            const keys = saved[markKey(a)]
            if (!keys) continue
            const rows = new Set((a.rows ?? []).map(rowKey))
            kept[markKey(a)] = a.listed ? keys.filter(key => key === "hidden" || rows.has(key)) : keys
        }
        const text = JSON.stringify(kept)
        if (text !== branches.open) branches.open = text
    }
    // The Unified Inbox row: the total of the counts of the accounts in it (C4).
    readonly property int newTotal: sidebarAccounts.reduce((n, a) => a.unified === false ? n : n + a.new, 0)
    // The Unified Inbox's unread threads, read or not since you looked: the Dock badge's other count.
    readonly property int unreadTotal: nav.unified ?? 0

    // C2: you look at an account while its Inbox, or the Unified Inbox, is on screen and the
    // window has focus. Its mark moves to now when you start and when you stop looking, and when
    // mail comes while you look. An account without a mark gets one, so its first sync is not new.
    // The marks are kept between runs with the account's address, as the notification settings.
    readonly property var lookedAt: looking ? (scope < 0 ? nav.accounts.filter(a => a.unified !== false).map(a => a.id) : [scope]) : []
    property var lastLooked: []
    // For tst_Sidebar.qml: the marks of notifications.md C2, by markKey().
    property alias countMarks: lookMarks.marks
    function markKey(account) { return JSON.stringify([account.id, account.address]) }
    // Moves the marks of `ids` to now, gives a mark to each account without one and drops the
    // marks of removed accounts.
    function markNow(ids) {
        const now = Math.floor(Date.now() / 1000)
        const marks = {}
        for (const a of nav.accounts) {
            const old = lookMarks.marks[markKey(a)]
            marks[markKey(a)] = old === undefined || ids.includes(a.id) ? now : old
        }
        if (JSON.stringify(marks) !== JSON.stringify(lookMarks.marks)) lookMarks.marks = marks
    }
    onLookedAtChanged: {
        markNow(lookedAt.concat(lastLooked))
        lastLooked = lookedAt
    }
    readonly property string markIds: JSON.stringify(nav.accounts.reduce((ids, a) => {
        const mark = lookMarks.marks[markKey(a)]
        if (mark !== undefined) ids[a.id] = mark
        return ids
    }, {}))
    onMarkIdsChanged: boxes.setMarks(markIds)
    Component.onCompleted: boxes.setMarks(markIds)

    property list<QtObject> parts: [
        // The sidebar and its counts.
        Mailboxes { id: boxes },
        Settings {
            id: lookMarks
            location: AppInfo.settingsFile
            category: "counts"
            property var marks: ({})
        },
        Settings {
            id: branches
            location: AppInfo.settingsFile
            category: "folders"
            property string open: "{}"
        }
    ]
}
