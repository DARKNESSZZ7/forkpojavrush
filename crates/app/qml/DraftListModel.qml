import QtQuick

// Compose saves are the editable copy. A server message is its mirror only when
// its Account, stable Message-ID and immutable remote location match our journal.
KeyedListModel {
    id: root
    property var local: []
    property var server: []
    property bool hasOlderServerDrafts: false
    property var owned: []
    property var accounts: []
    property real scope: -1
    property bool active: false

    // The checked drafts, by entryKey: the rules and the names of ThreadListModel's selection
    // (thread_list_model/selection.rs). In check order: the last one is the summary's top card.
    property var checkedKeys: []
    readonly property int checkedCount: checkedKeys.length
    // The same keys as a set, changed in place: `entries` reads it without a binding to it, so a
    // check does not make every row again.
    readonly property var marks: new Set()
    // `anchor`: where a Shift range starts. `base`: the checks from before the running range.
    // `drag`: the running drag over the checkboxes, { base, check }.
    property string anchor: ""
    property var base: null
    property var drag: null
    // For the summary: the last three checked, newest first, and who the drafts are to.
    readonly property var selection: {
        const keys = new Set(checkedKeys)
        const rows = entries.filter(row => keys.has(row.entryKey))
        return {
            deck: checkedKeys.slice(-3).reverse().map(key => rows.find(row => row.entryKey === key)).filter(row => !!row)
                .map(row => ({ id: row.entryKey, from: row.from, subject: row.subject, tone: row.account })),
            accounts: Array.from(new Set(rows.map(row => row.accountId))),
            senders: Array.from(new Set(rows.map(row => row.avatarName).filter(name => name !== "?")))
        }
    }
    // The checked rows, in the list's order.
    function checkedRows() { return entries.filter(row => marks.has(row.entryKey)) }
    function rowOf(key) { return entries.findIndex(row => row.entryKey === key) }
    function setChecks(keys) {
        marks.clear()
        for (const key of keys) marks.add(key)
        for (let i = 0; i < count; ++i) {
            const row = get(i)
            if (row.checked !== marks.has(row.entryKey)) setProperty(i, "checked", !row.checked)
        }
        checkedKeys = keys
    }
    function clearChecked() {
        anchor = ""
        base = drag = null
        if (checkedCount) setChecks([])
    }
    function toggleChecked(index) {
        const key = entries[index]?.entryKey
        if (key === undefined) return
        anchor = key
        base = drag = null
        setChecks(marks.has(key) ? checkedKeys.filter(k => k !== key) : checkedKeys.concat([key]))
    }
    function checkAll() {
        base = drag = null
        setChecks(entries.map(row => row.entryKey).reverse())
    }
    // The rows from the anchor toward `to`, so the row the cursor reached is checked last.
    function span(to) {
        const from = rowOf(anchor)
        const keys = entries.slice(Math.min(from, to), Math.max(from, to) + 1).map(row => row.entryKey)
        return from <= to ? keys : keys.reverse()
    }
    function checkRange(from, to) {
        if (!entries.length) return
        const inList = i => Math.max(0, Math.min(entries.length - 1, i))
        drag = null
        if (rowOf(anchor) < 0) {
            anchor = entries[inList(from)].entryKey
            base = null
        }
        if (base === null) base = checkedKeys
        const keys = span(inList(to))
        setChecks(base.filter(key => !keys.includes(key)).concat(keys))
    }
    function beginCheckDrag(index) {
        const key = entries[index]?.entryKey
        if (key === undefined) return
        drag = { base: checkedKeys, check: !marks.has(key) }
        anchor = key
        base = null
    }
    function checkDragTo(index) {
        if (drag === null || rowOf(anchor) < 0) return
        const keys = span(Math.max(0, Math.min(entries.length - 1, index)))
        setChecks(drag.base.filter(key => !keys.includes(key)).concat(drag.check ? keys : []))
    }
    // A draft that left the list is not checked any more.
    onEntriesChanged: {
        if (!checkedCount && anchor === "") return
        const shown = new Set(entries.map(row => row.entryKey))
        const stay = keys => keys.filter(key => shown.has(key))
        if (!shown.has(anchor)) {
            anchor = ""
            base = drag = null
        }
        if (base !== null) base = stay(base)
        if (drag !== null) drag = { base: stay(drag.base), check: drag.check }
        if (checkedKeys.some(key => !shown.has(key))) setChecks(stay(checkedKeys))
    }

    // The drafts of a bulk discard leave the list at once, as ThreadListModel's `hidden` threads do:
    // { key, batch, settled } by entryKey. One stays out until the lists have dropped it.
    property var hidden: []
    // The owned locations from before the discard: a server copy whose local draft is gone is on
    // its way out too, and never shows as a draft of its own meanwhile.
    property var hiddenOwned: []
    function hide(batch, keys) {
        hiddenOwned = hiddenOwned.concat(owned)
        hidden = hidden.concat(keys.map(key => ({ key, batch, settled: false })))
    }
    // The batch is done; `stayed` are the drafts that could not go. They keep their check.
    function settle(batch, stayed) {
        const back = hidden.filter(t => t.batch === batch && stayed.includes(t.key)).map(t => t.key)
        for (const t of hidden) if (t.batch === batch) t.settled = true
        hidden = hidden.filter(t => t.batch !== batch || !back.includes(t.key))
        forget()
        const shown = back.filter(key => rowOf(key) >= 0)
        if (shown.length) setChecks(checkedKeys.concat(shown))
    }
    function giveBack(batch) {
        hidden = hidden.filter(t => t.batch !== batch)
        forget()
    }
    // Forgets the hidden drafts that the lists do not have any more.
    function forget() {
        if (hidden.length) {
            const own = ownedKeys(owned), before = ownedKeys(hiddenOwned)
            if (!server.some(d => isMirror(before, d) && !isMirror(own, d))) {
                const listed = new Set(local.map(d => keyOf(d, true)).concat(server.map(d => keyOf(d, false))))
                const left = hidden.filter(t => !t.settled || listed.has(t.key))
                if (left.length !== hidden.length) hidden = left
            }
        }
        if (!hidden.length && hiddenOwned.length) hiddenOwned = []
    }
    onLocalChanged: forget()
    onServerChanged: forget()
    onOwnedChanged: forget()

    function keyOf(d, isLocal) { return (isLocal ? "local/" : "server/") + d.account + "/" + d.id }
    function mirrorKey(account, messageId, remote) { return JSON.stringify([account, messageId, remote]) }
    function ownedKeys(list) { return new Set(list.map(p => mirrorKey(p.account, p.messageId ?? "", p.location))) }
    // Editing a foreign draft makes a local copy tied to that original location.
    function isMirror(keys, d) {
        return keys.has(mirrorKey(d.account, d.messageId, d.remote)) || keys.has(mirrorKey(d.account, "", d.remote))
    }

    readonly property var replyThreads: {
        const threads = {}
        for (const d of local) {
            if (d.thread > 0 && d.kind !== "new") threads[d.thread] = true
        }
        return threads
    }
    entries: {
        if (!active) return []
        const rows = []
        const mirrors = ownedKeys(owned.concat(hiddenOwned))
        const out = new Set(hidden.map(t => t.key))
        function add(d, isLocal) {
            if (scope >= 0 && scope !== d.account) return
            const key = keyOf(d, isLocal)
            if (out.has(key)) return
            const owner = accounts.find(a => a.id === d.account)
            rows.push({
                entryKey: key,
                draftId: isLocal ? String(d.id) : "", serverMessage: isLocal ? -1 : d.id,
                accountId: d.account, account: owner?.tone ?? 1,
                from: d.to.length ? qsTr("To %1").arg(d.to.join(", ")) : qsTr("No recipients"),
                avatarName: d.to[0] || "?",
                subject: d.subject || qsTr("No subject"), snippet: d.snippet || "",
                date: d.updated, status: "draft", checked: marks.has(key)
            })
        }
        // Page the merged timeline. An old local draft must not sit above an unseen
        // newer server page just because we already have its text on this device.
        const oldest = hasOlderServerDrafts && server.length ? server[server.length - 1].updated : -Infinity
        for (const d of local)
            if (d.updated >= oldest) add(d, true)
        for (const d of server) {
            if (!isMirror(mirrors, d)) add(d, false)
        }
        return rows.sort((a,b) => b.date - a.date || a.entryKey.localeCompare(b.entryKey))
    }
}
