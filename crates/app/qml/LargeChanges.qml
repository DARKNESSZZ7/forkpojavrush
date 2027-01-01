import QtQuick
import Hyperbox
import Hyperbox.Ui

// The changes of whole folders that a server has not finished, for the footer of the list, its
// popover and the rows of the folders (board Folders, states empty-progress to empty-two).
// A short change says nothing here: the list shows it.
Item {
    id: root

    // It has no look of its own, and the layout around it gives it no place.
    visible: false

    required property var shell
    required property MailStatus mailStatus
    required property MailSidebarState sidebarState
    // large_changes.rs. A property for the tests.
    property string changesJson: MailService.largeChangesJson

    property int showAfter: 5000
    property int keepFor: 3000
    // How long the line stays full.
    property int fullFor: 320
    readonly property int leavesFor: (Theme.duration.exit + Theme.duration.base) * Theme.motionScale

    // Each with `seen`, when the app heard of it, and each finished one with `at`.
    property var running: []
    property var finished: []
    // They left `running` just now: the news of the end comes next, or the account is gone.
    property var gone: []
    property real now: Date.now()

    onChangesJsonChanged: take()
    Component.onCompleted: take()
    function take() {
        now = Date.now()
        const before = running, all = JSON.parse(changesJson || "[]").filter(c => words[c.kind])
        running = all.map(c => Object.assign({}, c, { seen: before.find(b => b.id === c.id && b.account === c.account)?.seen ?? (c.beforeStart ? 0 : now) }))
        gone = before.filter(b => !all.some(c => c.id === b.id && c.account === b.account))
        look()
    }
    function ended(change) {
        const was = gone.find(c => c.id === change.id && c.account === change.account)
        gone = gone.filter(c => c !== was)
        now = Date.now()
        if (was && now - was.seen >= showAfter && change.emails > change.refused)
            finished = finished.concat(Object.assign({}, was, change, { at: now }))
        look()
    }
    // What the clock changes, and when it runs next.
    function look() {
        now = Date.now()
        if (finished.some(c => now - c.at >= keepFor)) finished = finished.filter(c => now - c.at < keepFor)
        const next = running.map(c => c.seen + showAfter)
            .concat(...finished.map(c => [c.at + fullFor, c.at + fullFor + leavesFor, c.at + keepFor])).filter(at => at > now)
        clock.stop()
        if (!next.length) return
        clock.interval = Math.max(1, Math.min(...next) - now)
        clock.start()
    }
    Timer { id: clock; onTriggered: root.look() }
    Connections {
        target: MailService
        function onLargeChangeEnded(json) { root.ended(JSON.parse(json)) }
    }

    // ---- The folder of a change.
    function accountOf(id) { return sidebarState.nav.accounts.find(a => a.id === id) ?? null }
    function rowOf(account, folder) {
        const rows = accountOf(account)?.rows ?? []
        return rows.find(row => row.id === folder) ?? rows.find(row => shows(row, folder)) ?? null
    }
    // A mailbox has no id of its own: its commands name the folder that it shows.
    function shows(row, folder) {
        return row.id === folder || [row.reads, row.empties].some(command => command?.folders.includes(folder))
    }
    function onScreen(change) {
        if (shell.scope < 0) return shell.mailbox === "inbox" && rowOf(change.account, change.folder)?.key === "inbox" && accountOf(change.account).unified !== false
        const row = shell.scope === change.account ? shell.rowOnScreen : null
        return row !== null && shows(row, change.folder)
    }
    function deletes(folder) { return running.some(c => c.kind === "delete" && c.folder === folder) }
    // Why the server does not go on with it now, or "".
    function pauseOf(change) {
        if (sidebarState.offline(change.account)) return "offline"
        const state = mailStatus.syncStates.find(s => s.id === change.account)?.state ?? ""
        return ["offline", "signIn", "blocked", "busy"].includes(state) ? state : ""
    }

    // ---- The words.
    function number(n) { return n.toLocaleString(Format.locale, "f", 0) }
    // A folder name can hold "%2": both go in at once.
    function both(text, one, two) { return text.replace(/%[12]/g, n => n === "%1" ? one : two) }
    readonly property var words: ({
        delete: {
            runs: n => n === 1 ? qsTr("Deleting 1 email…") : qsTr("Deleting %1 emails…").arg(number(n)),
            runsIn: (n, name) => n === 1 ? qsTr("Deleting 1 email in %1…").arg(name) : both(qsTr("Deleting %1 emails in %2…"), number(n), name),
            counts: () => qsTr("Deleting emails…"),
            countsIn: name => qsTr("Deleting emails in %1…").arg(name),
            left: n => n === 1 ? qsTr("1 email left to delete") : qsTr("%1 emails left to delete").arg(number(n)),
            ended: n => n === 1 ? qsTr("Deleted 1 email") : qsTr("Deleted %1 emails").arg(number(n)),
            entry: (done, of) => qsTr("Delete: %1 of %2").arg(done).arg(of),
            entryCounts: done => qsTr("Delete: %1 done").arg(done),
            entryEnded: n => qsTr("Deleted: %1").arg(number(n))
        },
        read: {
            runs: n => n === 1 ? qsTr("Marking 1 email as read…") : qsTr("Marking %1 emails as read…").arg(number(n)),
            runsIn: (n, name) => n === 1 ? qsTr("Marking 1 email as read in %1…").arg(name) : both(qsTr("Marking %1 emails as read in %2…"), number(n), name),
            counts: () => qsTr("Marking emails as read…"),
            countsIn: name => qsTr("Marking emails as read in %1…").arg(name),
            left: n => n === 1 ? qsTr("1 email left to mark as read") : qsTr("%1 emails left to mark as read").arg(number(n)),
            ended: n => n === 1 ? qsTr("Marked 1 email as read") : qsTr("Marked %1 emails as read").arg(number(n)),
            entry: (done, of) => qsTr("Mark as read: %1 of %2").arg(done).arg(of),
            entryCounts: done => qsTr("Mark as read: %1 done").arg(done),
            entryEnded: n => qsTr("Marked as read: %1").arg(number(n))
        },
        unread: {
            runs: n => n === 1 ? qsTr("Marking 1 email as unread…") : qsTr("Marking %1 emails as unread…").arg(number(n)),
            runsIn: (n, name) => n === 1 ? qsTr("Marking 1 email as unread in %1…").arg(name) : both(qsTr("Marking %1 emails as unread in %2…"), number(n), name),
            counts: () => qsTr("Marking emails as unread…"),
            countsIn: name => qsTr("Marking emails as unread in %1…").arg(name),
            left: n => n === 1 ? qsTr("1 email left to mark as unread") : qsTr("%1 emails left to mark as unread").arg(number(n)),
            ended: n => n === 1 ? qsTr("Marked 1 email as unread") : qsTr("Marked %1 emails as unread").arg(number(n)),
            entry: (done, of) => qsTr("Mark as unread: %1 of %2").arg(done).arg(of),
            entryCounts: done => qsTr("Mark as unread: %1 done").arg(done),
            entryEnded: n => qsTr("Marked as unread: %1").arg(number(n))
        },
        star: {
            runs: n => n === 1 ? qsTr("Starring 1 email…") : qsTr("Starring %1 emails…").arg(number(n)),
            runsIn: (n, name) => n === 1 ? qsTr("Starring 1 email in %1…").arg(name) : both(qsTr("Starring %1 emails in %2…"), number(n), name),
            counts: () => qsTr("Starring emails…"),
            countsIn: name => qsTr("Starring emails in %1…").arg(name),
            left: n => n === 1 ? qsTr("1 email left to star") : qsTr("%1 emails left to star").arg(number(n)),
            ended: n => n === 1 ? qsTr("Starred 1 email") : qsTr("Starred %1 emails").arg(number(n)),
            entry: (done, of) => qsTr("Star: %1 of %2").arg(done).arg(of),
            entryCounts: done => qsTr("Star: %1 done").arg(done),
            entryEnded: n => qsTr("Starred: %1").arg(number(n))
        },
        unstar: {
            runs: n => n === 1 ? qsTr("Unstarring 1 email…") : qsTr("Unstarring %1 emails…").arg(number(n)),
            runsIn: (n, name) => n === 1 ? qsTr("Unstarring 1 email in %1…").arg(name) : both(qsTr("Unstarring %1 emails in %2…"), number(n), name),
            counts: () => qsTr("Unstarring emails…"),
            countsIn: name => qsTr("Unstarring emails in %1…").arg(name),
            left: n => n === 1 ? qsTr("1 email left to unstar") : qsTr("%1 emails left to unstar").arg(number(n)),
            ended: n => n === 1 ? qsTr("Unstarred 1 email") : qsTr("Unstarred %1 emails").arg(number(n)),
            entry: (done, of) => qsTr("Unstar: %1 of %2").arg(done).arg(of),
            entryCounts: done => qsTr("Unstar: %1 done").arg(done),
            entryEnded: n => qsTr("Unstarred: %1").arg(number(n))
        },
        move: {
            runs: n => n === 1 ? qsTr("Moving 1 email…") : qsTr("Moving %1 emails…").arg(number(n)),
            runsIn: (n, name) => n === 1 ? qsTr("Moving 1 email from %1…").arg(name) : both(qsTr("Moving %1 emails from %2…"), number(n), name),
            counts: () => qsTr("Moving emails…"),
            countsIn: name => qsTr("Moving emails from %1…").arg(name),
            left: n => n === 1 ? qsTr("1 email left to move") : qsTr("%1 emails left to move").arg(number(n)),
            ended: n => n === 1 ? qsTr("Moved 1 email") : qsTr("Moved %1 emails").arg(number(n)),
            entry: (done, of) => qsTr("Move: %1 of %2").arg(done).arg(of),
            entryCounts: done => qsTr("Move: %1 done").arg(done),
            entryEnded: n => qsTr("Moved: %1").arg(number(n))
        },
        archive: {
            runs: n => n === 1 ? qsTr("Archiving 1 email…") : qsTr("Archiving %1 emails…").arg(number(n)),
            runsIn: (n, name) => n === 1 ? qsTr("Archiving 1 email from %1…").arg(name) : both(qsTr("Archiving %1 emails from %2…"), number(n), name),
            counts: () => qsTr("Archiving emails…"),
            countsIn: name => qsTr("Archiving emails from %1…").arg(name),
            left: n => n === 1 ? qsTr("1 email left to archive") : qsTr("%1 emails left to archive").arg(number(n)),
            ended: n => n === 1 ? qsTr("Archived 1 email") : qsTr("Archived %1 emails").arg(number(n)),
            entry: (done, of) => qsTr("Archive: %1 of %2").arg(done).arg(of),
            entryCounts: done => qsTr("Archive: %1 done").arg(done),
            entryEnded: n => qsTr("Archived: %1").arg(number(n))
        },
        trash: {
            runs: n => n === 1 ? qsTr("Moving 1 email to Trash…") : qsTr("Moving %1 emails to Trash…").arg(number(n)),
            runsIn: (n, name) => n === 1 ? qsTr("Moving 1 email to Trash from %1…").arg(name) : both(qsTr("Moving %1 emails to Trash from %2…"), number(n), name),
            counts: () => qsTr("Moving emails to Trash…"),
            countsIn: name => qsTr("Moving emails to Trash from %1…").arg(name),
            left: n => n === 1 ? qsTr("1 email left to move to Trash") : qsTr("%1 emails left to move to Trash").arg(number(n)),
            ended: n => n === 1 ? qsTr("Moved 1 email to Trash") : qsTr("Moved %1 emails to Trash").arg(number(n)),
            entry: (done, of) => qsTr("Move to Trash: %1 of %2").arg(done).arg(of),
            entryCounts: done => qsTr("Move to Trash: %1 done").arg(done),
            entryEnded: n => qsTr("Moved to Trash: %1").arg(number(n))
        }
    })
    readonly property var pauses: ({
        offline: qsTr("Offline"), signIn: qsTr("Sign in needed"), blocked: qsTr("Mail paused"), busy: qsTr("Waiting for the server")
    })
    function textOf(change) {
        const w = words[change.kind], pause = pauseOf(change), known = change.emails > 0
        if (pause) return known ? pauses[pause] + ". " + w.left(change.emails - change.done - change.refused) : pauses[pause]
        const name = onScreen(change) ? "" : rowOf(change.account, change.folder)?.label ?? ""
        if (known) return name ? w.runsIn(change.emails, name) : w.runs(change.emails)
        return name ? w.countsIn(name) : w.counts()
    }
    function share(change) { return change.emails > 0 ? (change.done + change.refused) / change.emails : -1 }

    // ---- The footer. The change of the list on screen is the first one.
    readonly property var shown: running.filter(c => now - c.seen >= showAfter)
    readonly property var front: shown.find(c => onScreen(c)) ?? shown[0] ?? null
    readonly property var last: front ? null : finished[finished.length - 1] ?? null
    readonly property string pause: front ? pauseOf(front) : ""
    // runs | paused | ended, or "" when the footer says something else.
    readonly property string kind: front ? (pause ? "paused" : "runs") : last ? "ended" : ""
    readonly property string text: front
        ? (shown.length > 1 ? both(qsTr("%1 and %2 more"), textOf(front), number(shown.length - 1)) : textOf(front))
        : last ? words[last.kind].ended(last.emails - last.refused) : ""
    readonly property string end: front && !pause ? qsTr("%1 done").arg(number(front.done)) : ""
    readonly property string icon: pause === "" ? "" : pause === "offline" ? "wifi-off" : "alert"
    // -1: no line.
    readonly property real progress: front ? share(front) : last && now - last.at < fullFor ? 1 : -1

    // The popover: one entry for each change, and for a moment the finished ones.
    readonly property var entries: shown.concat(finished.filter(c => now - c.at < fullFor + leavesFor)).map(c => {
        const account = accountOf(c.account), row = rowOf(c.account, c.folder), w = words[c.kind]
        const pause = c.at ? "" : pauseOf(c), done = number(c.done), of = number(c.emails)
        return {
            name: row?.path?.length ? row.path.join(" › ") : row?.label ?? account?.name ?? "",
            tone: account?.tone ?? 1, iconPath: account?.iconPath ?? "", letter: account?.letter ?? "", avatar: account?.avatar ?? "",
            detail: c.at ? w.entryEnded(c.emails - c.refused)
                : pause ? pauses[pause] + (c.emails > 0 ? ": " + qsTr("%1 of %2").arg(done).arg(of) : "")
                : c.emails > 0 ? w.entry(done, of) : w.entryCounts(done),
            progress: c.at ? 1 : share(c), paused: pause !== "", leaving: c.at ? now - c.at >= fullFor : false
        }
    })
    // The rows that turn while the footer is not on screen or has no room: "account:row".
    readonly property var turning: shell.compact ? shown.filter(c => !pauseOf(c)).map(c => {
        const row = rowOf(c.account, c.folder)
        return row ? c.account + ":" + sidebarState.rowKey(row) : ""
    }).filter(key => key !== "") : []
}
