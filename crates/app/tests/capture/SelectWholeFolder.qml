import QtCore
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Select all mail of a folder: the offer, the list on its way, the whole folder, and what its actions
// say, over the demo. The out file names the theme and the size:
//   HYPERBOX_DEMO_STATE=old-mail-more hb capture crates/app/tests/capture/SelectWholeFolder.qml dark-1440x900.png 1440 900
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
    readonly property var whole: shell?.wholeSelection ?? null
    readonly property var threads: shell?.threads ?? null
    readonly property var changes: shell?.largeChanges ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) { const hit = find(child, match); if (hit) return hit }
        return null
    }
    function offline(on) { whole.sidebarState.offlineAccounts = on ? shell.nav.accounts.map(a => a.id) : [] }
    function selectAll() { shell.selectAll() }

    // [name, what makes it, what must be true]
    readonly property var states: [
        ["offer", () => { shell.go(-1, "inbox"); selectAll() }, () => {
            if (shell.mailboxTitle !== "Unified Inbox" || threads.threadCount < 50) return false
            if (!whole.offered) selectAll()
            return whole.offered
        }],
        ["offline", () => offline(true), () => whole.off !== ""],
        ["listing", () => { offline(false); whole.signAfter = 0; whole.follow() }, () => whole.signed],
        ["all", () => {}, () => whole.whole !== null],
        ["menu", () => shell.readerActions.showSelection(shell.actionBar.contentItem), () => shell.readerActions.menu.opened],
        ["folder", () => { shell.readerActions.menu.close(); shell.go(work.id, "inbox") }, () => {
            if (shell.mailboxTitle !== "Inbox" || threads.threadCount < 3) return false
            if (!whole.whole && !threads.listingWhole) {
                selectAll()
                whole.follow()
            }
            return whole.whole !== null
        }],
        ["one-out", () => threads.toggleChecked(1), () => true],
        ["archived", () => { changes.showAfter = 0; whole.run("archive") }, () => shell.toast.visible && shell.toast.message.startsWith("Archived")],
        ["forever", () => { shell.toast.dismiss(); shell.go(work.id, "trash") }, () => {
            if (shell.mailboxTitle !== "Trash" || threads.threadCount < 3) return false
            if (!whole.whole && !threads.listingWhole) {
                selectAll()
                whole.follow()
            }
            if (whole.whole && !whole.asks) whole.askForever("selection_bar")
            return whole.asks && whole.reply.emails > 0
        }]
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
                // The server answers after one second, and then the quiet sign is gone.
                test.since = Date.now() - (name === "listing" ? 900 : 300)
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
                console.error(name + " did not come: " + shell.mailboxTitle + " " + threads.threadCount)
                Qt.exit(1)
            }
        }
    }
}
