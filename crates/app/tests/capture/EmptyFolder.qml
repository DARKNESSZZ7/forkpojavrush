import QtCore
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Empty Trash and Empty Spam, and what the footer says while the server works: each state over the
// demo. The out file names the theme and the size, and HYPERBOX_DEMO_STATE=old-mail gives the two
// folders their mail:
//   HYPERBOX_DEMO_STATE=old-mail hb capture crates/app/tests/capture/EmptyFolder.qml dark-1440x900.png 1440 900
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
    readonly property var emptying: shell?.folderEmptying ?? null
    readonly property var changes: shell?.largeChanges ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    property int asked: -1

    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) { const hit = find(child, match); if (hit) return hit }
        return null
    }
    function row(key) { return work.rows.find(r => r.key === key) }
    function job(id, key, facts) {
        return Object.assign({ id, account: work.id, folder: row(key).empties.folders[0], kind: "delete", to: "", emails: 4812, done: 1250, refused: 0, beforeStart: true }, facts)
    }
    function tell(...jobs) { changes.changesJson = JSON.stringify(jobs) }
    function answer(emails, kind = "", reason = "") { MailService.emailsCounted(asked, emails, kind, reason) }
    function folder(key) { return emptying.starting.find(job => job.row.key === key).folder }
    function offline(on) { emptying.sidebarState.offlineAccounts = on ? [work.id] : [] }
    readonly property var footer: find(shell?.listPane, i => i.activities !== undefined && i.panel !== undefined)

    // [name, what makes it, what must be true]
    readonly property var states: [
        ["bar", () => {
            emptying.count = ask => asked = ask
            emptying.send = () => {}
            shell.go(work.id, "trash")
        }, () => shell.threads.threadCount > 0 && shell.mailboxTitle === "Trash"],
        ["ask", () => emptying.open(work.id, row("trash"), "button"), () => emptying.dialog.opened],
        ["confirm", () => answer(4812), () => true],
        ["ask-refused", () => answer(-1, "refused", "Too many requests."), () => true],
        ["ask-offline", () => offline(true), () => true],
        ["ask-empty", () => { offline(false); answer(0) }, () => true],
        ["run", () => { emptying.request(); answer(4812); emptying.dialog.confirm(); tell(job(1, "trash")) }, () => shell.listPane.rowsSeen === 0],
        ["paused", () => offline(true), () => changes.kind === "paused"],
        ["two", () => { offline(false); tell(job(1, "trash"), job(2, "spam", { done: 300, emails: 0 })); footer.clicked() }, () => footer.panel.opened],
        ["elsewhere", () => { footer.panel.close(); tell(job(1, "trash")); shell.go(work.id, "inbox"); if (shell.compact) shell.showPage(0) }, () => shell.threads.threadCount > 0],
        ["ended", () => {
            const last = job(1, "trash", { done: 4812 })
            changes.keepFor = 60000
            if (shell.compact) shell.showPage(1)
            tell()
            MailService.folderEmptied(folder("trash"), 4812, "", "", "[]")
            MailService.largeChangeEnded(JSON.stringify(last))
        }, () => shell.toast.visible],
        ["refused", () => {
            shell.toast.dismiss()
            tell(job(3, "trash", { refused: 312, done: 4500 }))
            tell()
            MailService.largeChangeEnded(JSON.stringify(job(3, "trash", { refused: 312, done: 4500 })))
            shell.go(work.id, "trash")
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
                console.error(name + " did not come")
                Qt.exit(1)
            }
        }
    }
}
