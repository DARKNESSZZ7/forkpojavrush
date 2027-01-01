import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Fast account switches on the demo engine: the Unified Inbox
// grouped by account, then the rail's account choice changes many times, faster than the
// list's rows arrive. Each switch turns the list's group headers on or off. Qt 6.12 crashed
// in QQuickListViewPrivate::updateSections when the list's section.property changed with it.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property var view: shell.listPane.listView
    QtObject { id: fakeWindow; signal closing(var event); function close() {} }
    Component.onCompleted: shell.compose.window = fakeWindow
    AppShell { id: shell; anchors.fill: parent }

    function check(ok, detail) { if (!ok) console.error("FAIL: " + detail) }
    // The group headers on screen: the section delegate's items in the list.
    function headers() {
        return view.contentItem.children.filter(item => item.visible && item.stuck !== undefined).length
    }
    property int round: 0
    function storm(count) {
        for (let i = 0; i < count; ++i) {
            const n = shell.nav.accounts.length
            shell.chooseAccount(((round + i) % (n + 1)) - 1)
        }
        round += count
    }

    // One switch per step: a person who clicks fast lets the window draw between clicks.
    function switches(count) {
        const out = []
        for (let i = 0; i < count; ++i)
            out.push({ what: "switch " + i, layout: false, then: () => storm(1) })
        return out
    }
    StepDriver {
        id: driver
        interval: 1
        timeout: 20000
        steps: [
            { what: "list ready", until: () => shell.threads.threadCount > 0 && view.count > 0 && shell.nav.accounts.length > 1,
              then: () => shell.listOptions.setGroup(Qt.application.arguments.includes("date") ? "date" : "account") },
            { what: "grouped", until: () => shell.listPane.grouped && view.section.property === "group",
              then: () => storm(40) }
        ].concat(switches(120)).concat([
            { what: "back to the Unified Inbox", then: () => shell.chooseAccount(-1) },
            { what: "the grouped list is whole", until: () => shell.scope < 0 && view.count > 0 && headers() > 0,
              then: () => {
                  check(shell.listPane.grouped, "the Unified Inbox keeps its groups")
                  shell.chooseAccount(0)
              } },
            { what: "an ungrouped mailbox shows no group header", until: () => shell.scope >= 0 && view.count > 0,
              then: () => check(!shell.listPane.grouped && headers() === 0, "no group header without grouping, got " + headers()) }
        ])
    }
}
