import QtQuick
import QtTest
import Hyperbox.Ui
import "support"

// ScrollPage and ScrollList: the wheel moves them and shows their bar, `barTop` lowers the thumb,
// `bar: false` hides it, and a view whose content fits has none.
Item {
    id: test
    width: 600
    height: 300
    readonly property bool busy: driver.busy
    readonly property var views: [page, list]

    TestCase { id: input; when: false }

    ScrollPage {
        id: page
        width: 300
        height: 300
        contentWidth: width
        contentHeight: block.height
        Item { id: block; width: 300; height: 1500 }
    }
    ScrollList {
        id: list
        x: 300
        width: 300
        height: 300
        model: 50
        delegate: Item { width: ListView.view.width; height: 30 }
    }

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function thumbTop(view) { return view.scrollBar.contentItem.mapToItem(view, 0, 0).y }

    StepDriver {
        id: driver
        steps: [
            { what: "both overflow", until: () => page.scrollBar.visible && list.scrollBar.visible, then: () => {
                for (const view of test.views) {
                    test.check(test.thumbTop(view) === 2, `${view} starts its thumb at ${test.thumbTop(view)}`)
                    input.mouseWheel(view, 100, 100, 0, -120)
                    test.check(view.contentY > 0, `the wheel did not move ${view}`)
                    test.check(view.scroller.scrolling && view.scrollBar.shown, `the wheel did not show the bar of ${view}`)
                    view.contentY = 0
                    view.barTop = 48
                }
            } },
            { what: "the thumb is lower", then: () => {
                for (const view of test.views) {
                    test.check(test.thumbTop(view) === 48, `barTop put the thumb of ${view} at ${test.thumbTop(view)}`)
                    view.bar = false
                    test.check(!view.scrollBar.visible, `${view} shows a bar with bar: false`)
                    view.bar = true
                }
                block.height = 200
                list.model = 3
            } },
            { what: "both fit", until: () => list.contentHeight < list.height, then: () => {
                for (const view of test.views)
                    test.check(!view.scrollBar.visible, `${view} shows a bar and its content fits`)
            } },
        ]
    }
}
