import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Selecting a calendar by name shows it alone, even when hidden. Its checkbox must
// still be able to hide it without changing the account on the rail.
Item {
    id: test
    readonly property bool busy: driver.busy
    TestEvent { id: input }
    CalendarWeekPage {
        id: week
        anchors.fill: parent
        onAccountScopeRequested: account => accountScope = account
    }

    function find(item, match) {
        if (!item || !item.visible) return null
        if (match(item)) return item
        for (const child of item.children) {
            const hit = find(child, match)
            if (hit) return hit
        }
        return null
    }
    function name() { return find(week, i => i.text === "Family" && i.selected !== undefined) }
    function box() { return find(week, i => i.text === "Show Family in the calendar") }
    function brunch() { return week.events.some(e => e.title === "Brunch with the family") }
    function click(item) {
        input.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
    }

    StepDriver {
        id: driver
        steps: [
            { what: "open the demo week", until: () => week.ready, then: () => {
                week.selectDate(new Date(2026, 10, 14, 12))
                week.openGroups = ["a:1"]
            } },
            { what: "select Family", until: () => name() && box()?.checked && brunch(),
              then: () => click(name()) },
            { what: "untick Family", until: () => name()?.selected && week.accountScope === 1 && brunch(),
              then: () => click(box()) },
            { what: "the account stays, the event goes", until: () => week.scope === "a:1" && week.accountScope === 1
                  && box() && !box().checked && !brunch(), then: () => click(box()) },
            { what: "tick brings the event back", until: () => box()?.checked && brunch(),
              then: () => click(box()) },
            { what: "hide in the account", until: () => !brunch() && name(), then: () => click(name()) },
            { what: "selecting by name can still show a hidden calendar",
              until: () => name()?.selected && box() && !box().checked && brunch() },
        ]
    }
}
