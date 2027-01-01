// nightly
// serial
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The folder panel with 2,000 folders in six levels: the work of
// the GUI thread for a branch that opens and closes, for everything inside a folder, for a letter
// that finds a folder and for a new count of the server. Each is measured 7 times. The numbers
// print as info lines, which test runs hide; to see them:
//     QT_LOGGING_RULES=qml.info=true dbus-run-session --config-file=tools/dbus/session.conf -- \
//         env HYPERBOX_QML_SOURCE=1 target/debug/hyperbox-capture file://$PWD/crates/app/tests/qml/tst_SidebarSpeed.qml /tmp/s.png 1280 800
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell

    readonly property var stored: JSON.parse(boxes.json)
    readonly property var work: stored.accounts.find(a => a.name === "Work") ?? null
    // Ten folders, and three inside each: 10, 30, 90, 270, 810 and the last 790.
    function folders() {
        const rows = []
        for (let i = 0; i < 2000; i++) {
            const parent = i < 10 ? null : rows[Math.floor((i - 10) / 3)]
            const label = ["Team", "North", "Budget", "Plans"][i % 4] + " " + i
            const path = parent ? parent.path.concat(label) : [label]
            rows.push(Object.assign({}, work.rows.find(r => r.folder === "Clients"), { id: 10000 + i, remoteId: "L" + i,
                folder: path.join("/"), path, label, depth: path.length - 1, parent: parent ? String(parent.id) : "", count: i % 7 ? 0 : 1 }))
        }
        return rows
    }
    property int counts: 0
    property var big: null
    readonly property var nav: !big ? stored : Object.assign({}, stored, { accounts: stored.accounts.map(a => a !== work ? a
        : Object.assign({}, a, { unread: counts, rows: a.rows.filter(r => r.folder === "").concat(big) })) })

    function all(item, match, out = []) {
        if (!item || !item.visible) return out
        if (match(item)) out.push(item)
        for (const child of item.children) all(child, match, out)
        return out
    }
    // Set once: a binding would look through the whole window for each row that hides.
    property var tree: null
    function findTree() { return tree = all(shell, item => item.places !== undefined && item.lines !== undefined)[0] ?? null }
    function row(text) { return all(tree, item => item.line !== undefined && item.turn !== undefined).find(item => item.text === text) }
    function calm() { return !tree.stale && tree.moving === null }

    property var times: ({})
    // The time from the click or key until the panel has its new lines.
    function measure(name, act) {
        const start = Date.now()
        act()
        tree.refresh()
        times[name] = (times[name] ?? []).concat(Date.now() - start)
    }
    function arrow(modifiers = Qt.NoModifier) {
        const hit = all(row("Team 0"), item => item.objectName === "sidebarArrow")[0]
        events.mouseClick(hit, hit.width / 2, 15, Qt.LeftButton, modifiers, -1)
    }
    function median(list) { return list.slice().sort((a, b) => a - b)[Math.floor(list.length / 2)] }
    function report() {
        for (const name of Object.keys(times)) {
            console.info("speed: " + name + ": " + times[name].join(" ") + " ms, median " + median(times[name]) + " ms")
            const limit = name === "open a folder" || name === "close a folder" ? 30 : 120
            if (median(times[name]) > limit) driver.fail(name + " takes " + median(times[name]) + " ms, more than " + limit)
        }
    }

    TestEvent { id: events }
    Mailboxes { id: boxes }
    RailedShell {
        id: workspace
        anchors.fill: parent
        Component.onCompleted: {
            shell.sidebarExpanded = true
            shell.nav = Qt.binding(() => test.nav)
        }
    }

    StepDriver {
        id: driver
        windows: test.shell.readerWindows
        timeout: 8000
        steps: [
            { what: "the accounts", until: () => shell.nav.accounts.length === 3 && test.findTree() !== null, then: () => {
                test.big = test.folders()
                shell.goAccount(test.stored.accounts.indexOf(test.work))
            } },
            { what: "2,000 folders", until: () => calm() && row("Team 0"), then: () => shell.setBranches(test.work.id, Object.keys(shell.openFolders[test.work.id]), false) }
        ].concat(...Array(7).fill(0).map(() => [
            { what: "all closed", until: () => calm() && tree.lines.length < 30, then: () => measure("open a folder", () => arrow()) },
            { what: "one open", until: () => calm(), then: () => measure("close a folder", () => arrow()) },
            { what: "closed", until: () => calm(), then: () => measure("open everything inside", () => arrow(Qt.AltModifier)) },
            { what: "200 lines", until: () => calm() && tree.lines.length > 200, then: () => measure("close everything inside", () => arrow(Qt.AltModifier)) },
            { what: "closed again", until: () => calm(), then: () => {
                shell.setBranches(test.work.id, test.big.slice(0, 1200).map(r => String(r.id)), true)
            } },
            { what: "2,000 lines", until: () => calm() && tree.lines.length > 2000, then: () => measure("close a folder of 2,000 lines", () => arrow()) },
            { what: "it is closed", until: () => calm(), then: () => measure("open a folder of 2,000 lines", () => arrow()) },
            { what: "it is open", until: () => calm(), then: () => {
                tree.focusCurrent(Qt.TabFocusReason)
                measure("the first letter", () => events.keyClickChar("t", Qt.NoModifier, -1))
                measure("the next letter", () => events.keyClickChar("e", Qt.NoModifier, -1))
                measure("the down key", () => events.keyClick(Qt.Key_Down, Qt.NoModifier, -1))
            } },
            { what: "a new count", then: () => measure("a new count", () => { test.counts++ }) },
            { what: "all open", until: () => calm(), then: () => shell.setBranches(test.work.id, Object.keys(shell.openFolders[test.work.id]), false) }
        ])).concat([{ what: "the numbers", until: () => calm(), then: () => report() }])
    }
}
