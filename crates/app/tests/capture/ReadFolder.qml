import QtCore
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Mark all as read, and what the toast and the footer say while the server works: each state over the
// demo. The out file names the theme and the size:
//   HYPERBOX_DEMO_STATE=old-mail hb capture crates/app/tests/capture/ReadFolder.qml dark-1440x900.png 1440 900
// Each state is a picture beside it, <theme>-<size>-<state>.png: the app has a window of its own.
Item {
    id: test
    // It ends by itself.
    readonly property bool busy: true
    readonly property int timeout: 90000
    readonly property string out: Qt.application.arguments.filter(a => !a.startsWith("-qmljsdebugger="))[2].replace(/\.png$/, "")
    readonly property var parts: out.split("/").pop().split("-")
    readonly property var size: parts[1].split("x").map(Number)

    Settings { id: look; location: AppInfo.settingsFile; category: "appearance" }
    Component.onCompleted: {
        look.setValue("mode", parts[0])
        look.setValue("theme", "hyperbox")
        look.setValue("motion", "full")
        look.sync()
        mainLoader.active = true
    }
    Loader {
        id: mainLoader
        active: false
        sourceComponent: Main { width: test.size[0]; height: test.size[1] }
    }
    TestEvent { id: events }

    readonly property var main: mainLoader.item
    readonly property var shell: main ? find(main.contentItem, i => i.compose !== undefined && i.readingVisible !== undefined) : null
    readonly property var reading: shell?.folderReading ?? null
    readonly property var changes: shell?.largeChanges ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    property var asked: []
    property bool marked: false

    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) { const hit = find(child, match); if (hit) return hit }
        return null
    }
    function row(key) { return work.rows.find(r => r.key === key) }
    function job(id, key, facts) {
        return Object.assign({ id, account: work.id, folder: row(key).reads.folders[0], kind: "read", to: "", emails: 4812, done: 1250, refused: 0, beforeStart: true }, facts)
    }
    function tell(...jobs) { changes.changesJson = JSON.stringify(jobs) }
    function answer(undo, ...ends) {
        MailService.foldersRead(asked[0], JSON.stringify(asked[1].map(([account, folder], i) =>
            ({ account, folder, emails: ends[i][0], kind: ends[i][1] ?? "", reason: "" }))), undo)
    }
    function offline(on) { reading.sidebarState.offlineAccounts = on ? [work.id] : [] }
    readonly property var footer: find(shell?.listPane, i => i.activities !== undefined && i.panel !== undefined)

    // [name, what makes it, what must be true]
    readonly property var states: [
        ["menu", () => {
            reading.send = (ask, folders) => asked = [ask, folders]
            shell.go(work.id, "inbox")
        }, () => {
            // The demo's Inbox of Work has no unread mail.
            if (shell.mailboxTitle !== "Inbox" || shell.threads.threadCount < 3) return false
            if (!marked) MailService.markThreads(JSON.stringify([0, 2].map(row => shell.threads.threadId(row))), "unread")
            marked = true
            const line = find(shell, i => i.line !== undefined && i.turn !== undefined && i.parent.run >= 0 && i.text === "Inbox" && i.visible)
            if (!line) return true
            if (row("inbox").unread !== 2) return false
            shell.toast.dismiss()
            events.mouseClick(line, 60, 15, Qt.RightButton, Qt.NoModifier, -1)
            return true
        }],
        ["start", () => { events.keyClick(Qt.Key_Escape, Qt.NoModifier, -1); reading.start(work.id, row("inbox")) }, () => shell.toast.visible],
        ["done", () => answer(7, [4812]), () => true],
        ["line", () => { shell.toast.dismiss(); tell(job(1, "inbox")) }, () => changes.kind === "runs"],
        ["offline", () => offline(true), () => changes.kind === "paused"],
        ["two", () => { offline(false); tell(job(1, "inbox"), job(2, "spam", { done: 300, emails: 0 })); footer.clicked() }, () => footer.panel.opened],
        ["other", () => { footer.panel.close(); tell(job(1, "inbox")); shell.go(work.id, "spam") }, () => shell.threads.threadCount > 0],
        ["ended", () => {
            const last = job(1, "inbox", { done: 4812 })
            changes.keepFor = 60000
            shell.go(work.id, "inbox")
            tell()
            MailService.largeChangeEnded(JSON.stringify(last))
        }, () => shell.threads.threadCount > 0],
        ["refused", () => MailService.largeChangeEnded(JSON.stringify(job(3, "inbox", { refused: 214, done: 4598 }))), () => shell.toast.visible],
        ["unified", () => {
            shell.toast.dismiss()
            shell.go(-1, "inbox")
            reading.start(-1, null)
            answer(8, ...asked[1].map((_, i) => i ? [5] : [-1, "offline"]))
        }, () => shell.toast.visible && shell.threads.threadCount > 0]
    ]

    property int at: 0
    property real since: 0
    property bool made: false
    property bool settled: false
    Timer {
        interval: 50; repeat: true
        running: test.work !== null && test.shell.threads.threadCount > 0 || test.at > 0 || test.made
        property bool started: false
        onTriggered: {
            if (!started) {
                started = true
                test.main.width = test.size[0]
                test.main.height = test.size[1]
                test.shell.goAccount(test.shell.nav.accounts.indexOf(test.work))
                test.since = Date.now()
                return
            }
            if (Date.now() - test.since < 900) return
            const [name, make, ready] = test.states[test.at]
            if (!test.made) {
                make()
                test.made = true
                test.since = Date.now() - 300
            } else if (ready() && !test.settled) {
                test.settled = true
                test.since = Date.now() - 300
            } else if (test.settled) {
                test.settled = false
                test.since = Date.now() + 1e6
                test.main.contentItem.grabToImage(r => {
                    r.saveToFile(test.out + "-" + name + ".png")
                    test.made = false
                    test.since = 0
                    if (++test.at === test.states.length) Qt.exit(0)
                })
            } else if (Date.now() - test.since > 9000) {
                console.error(name + " did not come: " + shell.mailboxTitle + " " + shell.threads.threadCount + " " + row("inbox").unread)
                Qt.exit(1)
            }
        }
    }
}
