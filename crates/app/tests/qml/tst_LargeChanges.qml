// env: HYPERBOX_DEMO_STATE=old-mail
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. What the footer, its popover and the folder rows say about the
// changes of whole folders: after a while, at once after a restart, with no number, offline, more
// than one, in another folder, in a narrow window, and at the end.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.item?.shell ?? null
    readonly property var changes: shell?.largeChanges ?? null
    readonly property var list: shell?.listPane ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    readonly property var home: shell?.nav.accounts.find(a => a.name !== "Work") ?? null
    function folder(account, key) { return account.rows.find(r => r.key === key).reads.folders[0] }

    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }
    function all(item, match, out = []) {
        if (!item || !item.visible) return out
        if (match(item)) out.push(item)
        for (const child of item.children) all(child, match, out)
        return out
    }
    function line() { return all(list, c => c.objectName === "footerProgress")[0] ?? null }
    function trigger() { return all(list, c => c.activities !== undefined && c.panel !== undefined)[0] }
    function shows(text) { return all(trigger().panel.contentItem, c => c.text === text).length > 0 }
    function job(id, account, key, facts) {
        return Object.assign({ id, account: account.id, folder: folder(account, key), kind: "delete", to: "", emails: 4812, done: 0, refused: 0, beforeStart: false }, facts)
    }
    function tell(...jobs) { changes.changesJson = JSON.stringify(jobs) }
    function end(what) { MailService.largeChangeEnded(JSON.stringify(what)) }

    TestEvent { id: events }
    Loader {
        id: workspace
        anchors.fill: parent
        sourceComponent: RailedShell { Component.onCompleted: shell.sidebarExpanded = true }
    }

    StepDriver {
        id: driver
        timeout: 5000
        steps: [
            { what: "the demo", until: () => work !== null && home !== null, then: () => {
                shell.goAccount(shell.nav.accounts.indexOf(work))
                shell.go(work.id, "trash")
            } },
            { what: "Trash", until: () => shell.mailboxTitle === "Trash" && shell.threads.threadCount > 0 && !shell.threads.folderLoading, then: () => {
                changes.showAfter = 300
                tell(job(1, work, "trash", { done: 500 }))
                is(changes.kind, "", "a short change says nothing")
                is(line(), null, "no line")
            } },
            { what: "after a while", until: () => changes.kind === "runs", then: () => {
                is(list.footerStart, "Deleting 4,812 emails…", "what runs")
                is(list.footerEnd, "500 done", "how far")
                check(Math.abs(line().value - 500 / 4812) < 0.001, "the line")
                tell(job(1, work, "trash", { done: 1250, refused: 50 }))
                is(list.footerEnd, "1,250 done", "further")
                check(Math.abs(line().value - 1300 / 4812) < 0.001, "the line counts what the server refused")

                // After a restart it shows at once.
                changes.showAfter = 60000
                tell()
                tell(job(2, work, "trash", { done: 2000, beforeStart: true }))
                is(list.footerEnd, "2,000 done", "the work of the last run")
                tell(job(2, work, "trash", { emails: 1, beforeStart: true }))
                is(list.footerStart, "Deleting 1 email…", "one email")

                // The server did not say how many there are.
                tell(job(2, work, "trash", { emails: 0, done: 40, beforeStart: true }))
                is(list.footerStart, "Deleting emails…", "no number")
                is(list.footerEnd, "40 done", "only what is done")
                is(line(), null, "and no line")

                // More than one: the folder on screen first.
                tell(job(3, work, "spam", { beforeStart: true }), job(2, work, "trash", { done: 1250, beforeStart: true }))
                is(list.footerStart, "Deleting 4,812 emails… and 1 more", "two")
                events.mouseClick(trigger(), 10, 6, Qt.LeftButton, Qt.NoModifier, -1)
            } },
            { what: "a click opens both", until: () => trigger().panel.opened, then: () => {
                check(shows("Trash") && shows("Delete: 1,250 of 4,812"), "Trash")
                check(shows("Spam") && shows("Delete: 0 of 4,812"), "Spam")
                const panel = trigger().panel.contentItem.mapToItem(list, 0, 0)
                check(panel.y + trigger().panel.height <= trigger().mapToItem(list, 0, 0).y - 8, "over the footer")
                changes.sidebarState.offlineAccounts = [work.id]
                check(shows("Offline: 1,250 of 4,812"), "offline in the popover")
                is(changes.kind, "paused", "offline")
                is(list.footerIcon, "wifi-off", "its icon")
                trigger().panel.close()
                tell(job(2, work, "trash", { done: 1250, beforeStart: true }))
                is(list.footerStart, "Offline. 3,562 emails left to delete", "what is left")
                is(list.footerEnd, "", "no count beside it")
                check(line() !== null, "the line stays")
                changes.sidebarState.offlineAccounts = []
                is(changes.kind, "runs", "online again")

                // Another folder is on screen.
                shell.go(work.id, "inbox")
            } },
            { what: "the inbox", until: () => shell.mailboxTitle === "Inbox" && !trigger().panel.visible, then: () => {
                is(list.footerStart, "Deleting 4,812 emails in Trash…", "the folder has its name")
                tell(job(2, work, "trash", { emails: 1, beforeStart: true }))
                is(list.footerStart, "Deleting 1 email in Trash…", "one email")

                // Mail that becomes read has words of its own.
                tell(job(8, work, "inbox", { kind: "read", done: 1250, beforeStart: true }))
                is(list.footerStart, "Marking 4,812 emails as read…", "read, in the open folder")
                is(list.footerEnd, "1,250 done", "how far")
                changes.sidebarState.offlineAccounts = [work.id]
                is(list.footerStart, "Offline. 3,562 emails left to mark as read", "read, offline")
                changes.sidebarState.offlineAccounts = []
                tell(job(8, work, "spam", { kind: "read", emails: 1, beforeStart: true }))
                is(list.footerStart, "Marking 1 email as read in Spam…", "one email, in another folder")
                const read = job(8, work, "spam", { kind: "read", emails: 1, done: 1, beforeStart: true })
                tell(read)
                tell()
                end(read)
                is(list.footerStart, "Marked 1 email as read", "read, at the end")
                changes.finished = []

                // The end.
                changes.keepFor = 900
                const last = job(2, work, "trash", { done: 4802, refused: 10, beforeStart: true })
                tell(last)
                tell()
                is(changes.kind, "", "the work is over")
                end(last)
                is(changes.kind, "ended", "the words of the end")
                is(list.footerStart, "Deleted 4,802 emails", "what is done")
                is(line()?.value, 1, "the line is full")
                check(!list.footerEnd.endsWith("done"), "the count of threads is back: " + list.footerEnd)
            } },
            { what: "the line leaves", until: () => line() === null, then: () => is(changes.kind, "ended", "the words stay") },
            { what: "then the words", until: () => changes.kind === "", then: () => {
                check(!list.footerStart.includes("Deleted"), "the footer: " + list.footerStart)

                // An account that is gone leaves no words.
                tell(job(4, work, "trash", { beforeStart: true }))
                is(changes.kind, "runs", "one more")
                tell()
                is(changes.kind, "", "the account went")
                // One that nobody saw ends with no words.
                tell(job(5, work, "trash", {}))
                tell()
                end(job(5, work, "trash", { done: 4812 }))
                is(changes.kind, "", "a short one")

                tell(job(6, work, "trash", { beforeStart: true }), job(7, home, "trash", { beforeStart: true }))
                is(changes.turning.length, 0, "no folder row turns in a wide window")
                test.width = 480
            } },
            { what: "a narrow window", until: () => shell.compact, then: () => {
                is(changes.turning.length, 2, "both folder rows turn")
                check(shell.folderEmptying.work[work.id + ":trash"].turns, "the row of Trash: " + Object.keys(shell.folderEmptying.work).join())
                changes.sidebarState.offlineAccounts = [work.id]
                is(changes.turning.length, 1, "nothing turns offline")
            } }
        ]
    }
}
