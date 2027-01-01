import QtQuick
import Hyperbox.Ui

// The lines of the mail panel, top to bottom, as SidebarTree draws them: the mailboxes, the label
// "Folders", the groups of the accounts, and each folder whose parents are all open. It walks only
// the open folders, so its cost is the lines on the way, not all the folders.
//
// A line is { id, kind, size, … } with kind "row", "group", "label", "wait" (the folder list is not
// here yet) or "gap". The `id` stays the same while the line is about the same thing, so the tree
// can move it from its old place to its new one. A "row" has:
//     account, key (its place in `openFolders`), row (as in `Mailboxes.json`), icon, name, path
//     up: the id of the line around it, for the Left key
//     level, pad: how deep it is, and the px before its icon
//     lead: the folders shown before its name
//     branch, open: it has folders inside, and they show
//     kept: it is the open folder behind a closed one
//     count, sum, strong, words: its number, and how the name and a screen reader say it
//     cut: its guide lines from this level on end here
//     making: the folder is on its way to the server (`row.making`), and nothing opens it
//     naming: its new name is on its way to the server (`row.naming` is "waits"; "done" when only the folder list has to come)
// An account without folders of its own has the row "new" in their place, which creates one.
// Hidden folders are not in the tree: a quiet line after the folders of the account has them, in the
// order of the list, each with the folders around it before its name. That line is a "row" with the
// key "hidden", and so are its rows, with the id "x:…". A hidden folder around one that shows also
// keeps its place in the tree, as a folder without mail. A "group" has `hidden`, how many there are,
// and `hiddenOpen`.
QtObject {
    id: root

    required property var sidebar
    // The accounts as the tree shows them: `sidebar.accounts`, or older rows while it holds them.
    property var accounts: []
    readonly property var account: sidebar.account ? accounts.find(a => a.id === sidebar.account.id) ?? null : null
    // The folders that keep their row behind a closed folder though another one opened: the
    // pointer is in the panel, and the rows under it must not move.
    property var staying: []

    // Rows deeper than this stand at this level and show the folder around them before the name.
    readonly property int deepest: 3
    readonly property int step: 16
    // A row is 30 px and a group's head 28, with 1 px after it.
    readonly property int rowSize: 31
    readonly property int headSize: 29
    readonly property int edge: 10
    // In a group: 12 px in from the head.
    readonly property int groupEdge: 22
    // .hb-sidebar__label: 14 px above, 4 below and the 1 px gap.
    readonly property int labelSize: 35
    readonly property int waitRows: 5

    // ---- The folders of an account as a tree, made once for each list of rows.
    property var trees: ({})

    // { nodes: [node], byKey: Map, top: [node], own: the unread mail in the account's own folders,
    // hidden: [node] }. `top` and a node's `kids` have only the folders that the tree shows.
    function tree(account) {
        const rows = account.rows ?? []
        const made = trees[account.id]
        if (made && (made.rows === rows || newCounts(made, rows))) return made
        const byKey = new Map()
        const nodes = rows.map(row => {
            const folder = row.folder !== "", hidden = row.hidden === true
            const place = account.id + ":" + (folder ? row.id : row.key)
            const node = {
                // The line to choose it from, and its line in the tree.
                id: (hidden ? "x:" : "f:") + place, line: "f:" + place, key: folder ? String(row.id) : row.key,
                account: account.id, row, folder, parent: null, kids: [], level: row.depth ?? 0,
                // Mail that nobody has to read: its unread number is not shown.
                calm: !folder && row.key !== "inbox",
                // Trash and Spam, and what is inside them.
                thrown: !folder && (row.key === "trash" || row.key === "spam"),
                hidden, shows: !hidden, own: unreadOf(row), inside: 0
            }
            byKey.set(node.key, node)
            return node
        })
        for (const node of nodes) {
            node.parent = byKey.get(String(node.row.parent ?? "")) ?? null
            node.thrown = node.thrown || (node.parent?.thrown ?? false)
        }
        // A folder is after the ones around it.
        for (let i = nodes.length - 1; i >= 0; i--) if (nodes[i].shows && nodes[i].parent) nodes[i].parent.shows = true
        const shown = nodes.filter(node => node.shows)
        for (const node of shown) node.parent?.kids.push(node)
        return trees[account.id] = sum({
            rows, nodes, byKey, own: 0, top: shown.filter(node => !node.parent),
            // One without mail has nothing to open.
            hidden: nodes.filter(node => node.hidden && node.row.holdsMail !== false)
        })
    }
    // The number of a mailbox is the account's, and a hidden folder has none.
    function unreadOf(row) { return row.folder !== "" && !row.hidden ? Math.max(0, row.count) : 0 }
    // The unread mail inside each folder, and in the account's own folders.
    function sum(tree) {
        tree.own = 0
        for (let i = tree.nodes.length - 1; i >= 0; i--) {
            const node = tree.nodes[i]
            if (node.parent) node.parent.inside += node.own + node.inside
            if (!node.thrown) tree.own += node.own
        }
        return tree
    }
    // Puts the numbers of `rows` in the tree. False when its folders are not the same ones.
    function newCounts(tree, rows) {
        const nodes = tree.nodes
        if (nodes.length !== rows.length) return false
        for (let i = 0; i < rows.length; i++) {
            const row = rows[i], old = nodes[i].row
            if (row.id !== old.id || row.key !== old.key || row.parent !== old.parent || row.label !== old.label
                || row.making !== old.making || row.naming !== old.naming || row.holdsMail !== old.holdsMail || row.icon !== old.icon || row.folder !== old.folder
                || (row.hidden === true) !== nodes[i].hidden) return false
        }
        rows.forEach((row, i) => {
            const node = nodes[i]
            node.row = row
            node.own = unreadOf(row)
            node.inside = 0
        })
        tree.rows = rows
        sum(tree)
        return true
    }
    function node(account, key) { return account ? tree(account).byKey.get(String(key)) ?? null : null }
    function hasFolders(account) { return (account.rows ?? []).some(row => row.folder !== "") }
    // The hidden folders that the account's line has. In a group not those in Trash and Spam, which
    // are not there at all.
    function hiddenOf(account) { return tree(account).hidden.filter(node => root.account || !node.thrown) }
    // The keys of a node and of all the folders inside it that have folders inside.
    function branchesOf(node, keys = []) {
        if (node.kids.length) keys.push(node.key)
        for (const kid of node.kids) branchesOf(kid, keys)
        return keys
    }
    // What a group shows: the account's own folders, and a mailbox that has folders inside, but
    // never Trash or Spam (the mailboxes themselves are above, for all accounts).
    function groupTop(account) {
        return tree(account).top.filter(node => node.folder || node.kids.length && !node.thrown)
    }

    // ---- The lines.
    function build() {
        const s = sidebar, lines = []
        if (account) {
            const top = tree(account).top
            for (const node of top) if (!node.folder) walk(lines, account, node, 0, edge, "")
            const own = top.filter(node => node.folder)
            // `listed` is false until the server has sent the folder list once.
            const waits = account.listed === false && !own.length
            const none = !waits && !own.length && account.creates === true
            if (own.length || waits || none || hiddenOf(account).length) lines.push({ id: "label", kind: "label", size: labelSize })
            if (waits) lines.push({ id: "wait", kind: "wait", size: waitRows * rowSize })
            walkOwn(lines, account, own, edge, "")
            if (none) mailbox(lines, account.id, "new", qsTr("New folder…"), "folder-plus", { id: "new:" + account.id, mailbox: "", quiet: true })
            hiddenRows(lines, account, edge, "")
            outboxRows(lines, s.scopeAccount)
        } else {
            const inbox = accounts.reduce((n, a) => n + (a.unified === false ? 0 : a.unread ?? 0), 0)
            mailbox(lines, -1, "inbox", qsTr("Unified Inbox"), "inbox", { count: s.unified, strong: inbox > 0 })
            mailbox(lines, -1, "starred", qsTr("Starred"), "star")
            mailbox(lines, -1, "sent", qsTr("Sent"), "send")
            mailbox(lines, -1, "drafts", qsTr("Drafts"), "file")
            outboxRows(lines, -1)
            let first = true
            accounts.forEach((entry, index) => {
                if (!hasFolders(entry)) return
                if (first) lines.push({ id: "label", kind: "label", size: labelSize })
                first = false
                group(lines, entry, index)
            })
        }
        // A guide line ends at the last row under its folder.
        for (let i = 0; i < lines.length; i++) if (lines[i].level > 0) lines[i].cut = Math.min(lines[i].level, lines[i + 1]?.level ?? 0)
        return lines
    }
    function group(lines, account, index) {
        const id = "g:" + account.id, open = account.open ?? false, unread = tree(account).own
        const count = sidebar.countUnread ? unread : 0
        lines.push({ id, kind: "group", size: headSize, account: account.id, index, name: account.name, up: "", branch: true, open, strong: unread > 0, count,
            hidden: hiddenOf(account).length, hiddenOpen: isOpen(account.id, "hidden") })
        const from = lines.length
        lines.push({ id: "p:" + id, kind: "gap", size: 1 })
        if (open) {
            walkOwn(lines, account, groupTop(account), groupEdge, id)
            hiddenRows(lines, account, groupEdge, id)
        } else {
            const kept = keptIn(node => node.account === account.id && !node.thrown)
            // A mailbox without folders inside has no row in a group.
            if (kept && (kept.folder || kept.kids.length)) lines.push(line(account, kept, 0, groupEdge, id, { kept: true, lead: kept.row.path.slice(0, -1) }))
        }
        if (lines.length > from + 1) lines.push({ id: "q:" + id, kind: "gap", size: 6 })
        else lines.pop()
    }
    function walkOwn(lines, account, nodes, base, up) {
        nodes.forEach((node, i) => {
            walk(lines, account, node, 0, base, up)
            // Gmail's categories are one block: 8 px after the last one.
            if (node.row.category && nodes[i + 1] && !nodes[i + 1].row.category) lines.push({ id: "c:" + account.id, kind: "gap", size: 7 })
        })
    }
    // The quiet line of the hidden folders, and the folders under it while it is open. Closed, only
    // the open folder keeps its row.
    function hiddenRows(lines, account, base, up) {
        const nodes = hiddenOf(account), n = nodes.length
        if (!n) return
        const id = "h:" + account.id, open = isOpen(account.id, "hidden")
        const name = open ? qsTr("Hidden folders") : n === 1 ? qsTr("Show 1 hidden folder") : qsTr("Show %1 hidden folders").arg(n)
        mailbox(lines, account.id, "hidden", name, "eye-off", { id, mailbox: "", up, pad: base, base, branch: true, open, bare: true })
        const kept = open ? null : keptIn(node => nodes.includes(node))
        for (const node of open ? nodes : kept ? [kept] : [])
            lines.push(line(account, node, 1, base, id, { kept: !open, bare: false, alone: true, lead: node.row.path.slice(0, -1) }))
    }
    function walk(lines, account, node, level, base, up) {
        const branch = node.kids.length > 0, open = branch && isOpen(account.id, node.key)
        const lead = level > deepest ? node.row.path.slice(-2, -1) : []
        lines.push(line(account, node, level, base, up, Object.assign({ branch, open, lead },
            // It is chosen from its row among the hidden ones.
            node.hidden ? { id: node.line, folder: -1, bare: true } : {})))
        if (open) {
            for (const kid of node.kids) walk(lines, account, kid, level + 1, base, node.line)
        } else if (branch) {
            const kept = keptIn(other => !other.hidden && within(other, node))
            if (!kept) return
            const way = kept.row.path.slice(node.row.path.length, -1)
            lines.push(line(account, kept, level + 1, base, node.line, {
                kept: true, lead: way.length || level + 1 <= deepest ? way : kept.row.path.slice(-2, -1) }))
        }
    }
    function line(account, node, level, base, up, more) {
        const s = sidebar, row = node.row, closed = node.kids.length > 0 && !more.open && !more.kept && !more.alone
        const own = !node.folder && row.key === "inbox" ? account.unread ?? 0 : node.own
        const inside = closed ? node.inside : 0
        let count = 0
        if (!s.countUnread) count = !node.folder && row.key === "inbox" ? s.inboxCount(account) : 0
        else if (!node.thrown || node.folder) count = (node.calm ? 0 : own) + inside
        if (node.thrown && !node.folder) count = 0
        const words = []
        if (s.countUnread || node.folder) {
            if (own > 0) words.push(qsTr("%n unread", "", own))
        } else if (count > 0) {
            words.push(qsTr("%n new", "", count))
        }
        if (inside > 0) words.push(qsTr("%n unread inside", "", inside))
        return Object.assign({
            id: node.id, kind: "row", size: rowSize, account: account.id, key: node.key, row, node,
            mailbox: node.folder ? "" : row.key, folder: node.folder ? row.id : -1,
            icon: row.icon, name: row.label, path: row.path ?? [row.label], up, level,
            pad: base + step * Math.min(level, deepest), base, lead: [], branch: false, open: false, kept: false,
            // It holds only folders: a click opens and closes it.
            bare: node.folder && row.holdsMail === false,
            making: row.making === true, quiet: row.making === true, naming: row.naming === "waits",
            // The provider did not open it.
            problem: row.problem ?? "",
            count, sum: inside > 0 && s.countUnread, unread: s.countUnread || node.folder,
            strong: !node.calm && own > 0 || inside > 0 && (!node.calm || row.key === "trash"),
            words: words.join(", ")
        }, more)
    }
    // A mailbox that is not a row of an account.
    function mailbox(lines, account, key, name, icon, more = {}) {
        lines.push(Object.assign({
            id: "m:" + key, kind: "row", size: rowSize, account, key, row: null, node: null, mailbox: key, folder: -1,
            icon, name, path: [name], up: "", level: 0, pad: edge, base: edge, lead: [], branch: false, open: false, kept: false,
            bare: false, making: false, quiet: false, naming: false, problem: "", count: 0, sum: false, unread: sidebar.countUnread && key === "inbox", strong: false, words: ""
        }, more))
    }
    // The Outbox while it has mail, Scheduled while mail waits for its time.
    function outboxRows(lines, account) {
        const box = sidebar.outbox
        if (box.count > 0) mailbox(lines, account, "outbox", qsTr("Outbox"), "clock", { count: box.count, danger: box.failed })
        if (box.scheduled > 0) mailbox(lines, account, "scheduled", qsTr("Scheduled"), "calendar", { count: box.scheduled })
    }

    function isOpen(account, key) { return sidebar.openFolders[account]?.[key] === true }
    function within(node, around) {
        for (let up = node.parent; up; up = up.parent) if (up === around) return true
        return false
    }
    // The open folder's node, or null for a mailbox of all accounts.
    function selected() {
        const s = sidebar, entry = accounts.find(a => a.id === s.selectedAccount)
        return entry ? node(entry, s.selectedFolder >= 0 ? s.selectedFolder : s.selectedKey) : null
    }
    // The id of the open mailbox's line.
    function choice() { return selected()?.id ?? "m:" + sidebar.selectedKey }
    // Every folder that the panel can show, top to bottom, also in the closed ones.
    function nodes() {
        const inside = nodes => [].concat(...nodes.map(node => [node].concat(inside(node.kids))))
        return [].concat(...(account ? [account] : accounts).map(entry =>
            inside(account ? tree(entry).top : groupTop(entry)).filter(node => !node.hidden).concat(hiddenOf(entry))))
    }
    function nodeCount() { return account ? tree(account).nodes.length : accounts.reduce((n, entry) => n + tree(entry).nodes.length, 4) }

    // The folder that keeps its row among those that `test` takes: the open one, else one that stays.
    function keptIn(test) {
        const now = selected()
        if (now && test(now)) return now
        for (const { account, key } of staying) {
            const entry = accounts.find(a => a.id === account)
            const old = entry ? node(entry, key) : null
            if (old && test(old)) return old
        }
        return null
    }
}
