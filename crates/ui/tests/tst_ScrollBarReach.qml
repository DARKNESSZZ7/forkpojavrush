import QtQuick
import QtQuick.Templates as T
import QtTest
import Hyperbox.Ui
import "support"

// Run by crates/app/tests/qml.rs. The overlay scroll bar is easy to find in a long view: it shows
// when the pointer comes near the edge (the content there keeps its clicks), its thumb widens and
// darkens under the pointer, `peek()` shows it for a moment, and a press on the track jumps there.
Item {
    id: root
    width: 400
    height: 400

    readonly property bool busy: driver.busy

    function check(ok, what) {
        if (!ok) console.error("FAIL: " + what)
    }

    TestCase { id: input; when: false }

    property int clicks: 0

    Flickable {
        id: view
        anchors.fill: parent
        contentHeight: 4000
        interactive: false
        // Content under the bar's reach, as a card's button at the reader's right edge.
        MouseArea {
            width: view.width
            height: view.contentHeight
            onClicked: root.clicks++
        }
        T.ScrollBar.vertical: ScrollBar { id: bar }
    }

    readonly property real thumbWidth: bar.contentItem.children[0].width

    StepDriver {
        id: driver
        steps: [
            { what: "at rest", then: () => {
                Theme.motionScale = 0
                check(!bar.shown, "the bar is hidden at rest")
                check(bar.width === 12, `the bar takes a 12 px strip over the content, got ${bar.width}`)
                input.mouseMove(root, root.width - 22, 200)
            } },
            { what: "the pointer near the edge", then: () => {
                check(bar.near && bar.shown, "the bar shows when the pointer comes within reach")
                // A still grab and the GUI thread see this value (an animator's never came back).
                check(bar.contentItem.opacity === 1, `the thumb is drawn, opacity ${bar.contentItem.opacity}`)
                check(!bar.hot && root.thumbWidth === 6, `the thumb stays thin off the bar, got ${root.thumbWidth}`)
                input.mouseClick(root, root.width - 22, 200)
                check(root.clicks === 1, "the content under the reach keeps its clicks")
                input.mouseMove(root, root.width - 4, 200)
            } },
            { what: "the pointer on the bar", until: () => root.thumbWidth === 8, then: () => {
                check(bar.hot, "the bar is hot under the pointer")
                input.mouseMove(root, 100, 200)
            } },
            { what: "the pointer away", then: () => {
                check(!bar.near && !bar.shown, "the bar hides when the pointer leaves")
                bar.peek()
                check(bar.shown, "peek() shows the bar")
            } },
            { what: "the peek ends", until: () => !bar.shown, timeout: 2500, then: () => {
                input.mouseClick(root, root.width - 4, root.height - 8)
            } },
            { what: "a press on the track", then: () => {
                const bottom = view.contentHeight - view.height
                check(view.contentY > bottom * 0.9, `a press near the track's end jumps there, contentY ${view.contentY} of ${bottom}`)
                check(root.clicks === 1, "a press on the bar does not reach the content")
            } },
        ]
    }
}
