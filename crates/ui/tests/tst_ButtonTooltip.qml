import QtQuick
import QtTest
import QtQuick.Templates as T
import Hyperbox.Ui
import "support"

// The tooltip of a button closes at the click and stays away until the pointer leaves, also when
// the click changes the button's label. A button that hides or stops working shows none.
Item {
    id: test
    width: 900
    height: 400
    readonly property bool busy: driver.busy
    property int clicks: 0
    property Item button: icon

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) {
            const found = find(child, match)
            if (found) return found
        }
        return null
    }
    function barButton(icon) { return find(bar.contentItem, c => c.tooltipWanted !== undefined && c.icon.name === icon) }
    // The label of the open tooltip: it must have the room for its text.
    function shown(text) { return find(test.T.Overlay.overlay, i => i.lineCount !== undefined && i.text === text && i.visible) }
    function over(item) { test.button = item; events.mouseMove(item, item.width / 2, item.height / 2, -1, Qt.NoButton, Qt.NoModifier) }
    function away() { events.mouseMove(test, 2, 2, -1, Qt.NoButton, Qt.NoModifier) }
    function click() { events.mouseClick(button, button.width / 2, button.height / 2, Qt.LeftButton, Qt.NoModifier, -1) }

    function stepsFor(b) {
        return [
            { what: "the pointer is over the button", then: () => over(b) },
            { what: "its tooltip shows", until: () => b.tooltipWanted && shown(b.text) !== null, then: () => {
                const label = shown(b.text)
                check(label.width > 0 && label.width === label.implicitWidth, "its text shows: " + label.width)
                click()
            } },
            { what: "the click closes it", until: () => test.clicks > 0, then: () => {
                check(b.hovered && !b.tooltipWanted, "the tooltip is gone after the click")
                test.clicks = 0
                events.mouseMove(b, b.width / 2 + 2, b.height / 2, -1, Qt.NoButton, Qt.NoModifier)
                check(!b.tooltipWanted, "a move on the button does not bring it back")
                away()
            } },
            { what: "the pointer left", until: () => !b.hovered, then: () => over(b) },
            { what: "it shows again", until: () => b.tooltipWanted, then: () => {
                b.enabled = false
                check(!b.tooltipWanted, "a button that stops working has no tooltip")
                b.enabled = true
                b.parent.visible = false
                check(!b.tooltipWanted, "a hidden button has no tooltip")
                b.parent.visible = true
                away()
            } },
        ]
    }

    TestEvent { id: events }
    Row {
        x: 40; y: 40; spacing: 40
        IconButton { id: icon; icon.name: "trash"; text: "Delete"; onClicked: test.clicks++ }
        Button { id: wide; text: "Archive"; kbd: "E"; onClicked: test.clicks++ }
    }
    ActionBar {
        id: bar
        parent: test
        count: 2
        onStarClicked: starLabel = "Unstar"
    }

    StepDriver {
        id: driver
        steps: stepsFor(icon).concat(stepsFor(wide), [
            { what: "a tooltip with a long name", then: () => { icon.tooltip = "Clients › " + "Acme ".repeat(40); over(icon) } },
            { what: "it takes more lines", until: () => shown(icon.tooltip) !== null, then: () => {
                const label = shown(icon.tooltip)
                check(label.width === 360 && label.lineCount > 1, "the long name wraps: " + label.width + ", " + label.lineCount)
                icon.tooltip = ""
                away()
            } },
            { what: "the bar opens", then: () => bar.open() },
            { what: "the bar is open", until: () => bar.opened, then: () => over(barButton("star")) },
            { what: "the tooltip of Star", until: () => test.button.tooltipWanted, then: () => click() },
            { what: "Star reads Unstar", until: () => bar.allStarred, then: () => {
                check(barButton("star-fill") === test.button, "the button under the pointer stays")
                check(!test.button.tooltipWanted, "and shows no tooltip")
                bar.close()
            } },
            { what: "the end", until: () => !bar.visible },
        ])
    }
}
