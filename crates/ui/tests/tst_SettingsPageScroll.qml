import QtQuick
import QtTest
import Hyperbox.Ui
import "support"

// The shared Settings page scrolls with the wheel and with the kit's overlay thumb.
// The thumb starts below the window buttons that the app draws over the page's corner.
// A page whose groups fit has no scroll bar.
Item {
    id: test
    width: 720
    height: 480
    readonly property bool busy: driver.busy
    readonly property var view: page.flickable
    property var bar

    TestCase { id: input; when: false }

    SettingsPage {
        id: page
        anchors.fill: parent
        title: "Settings"
        Item { id: group; implicitHeight: 1800 }
    }

    StepDriver {
        id: driver
        steps: [
            { what: "the page overflows", until: () => test.view.contentHeight > test.height, then: () => {
                Theme.motionScale = 0
                test.bar = test.view.children.find(c => c instanceof ScrollBar)
                if (!test.bar || !test.bar.visible) {
                    console.error("FAIL: no scroll bar on a long Settings page")
                    return
                }
                input.mouseWheel(test, 200, 200, 0, -120)
                if (!test.bar.scrolling || !test.bar.shown || test.view.contentY <= 0)
                    console.error("FAIL: scrolling Settings with the wheel did not show the thumb")
                page.scrollTop()
                WindowFrame.buttonsRoom = 120
            } },
            { what: "the thumb starts below the app's window buttons", then: () => {
                if (!test.bar) return
                const top = test.bar.contentItem.mapToItem(page, 0, 0).y
                if (top < 48) console.error("FAIL: the thumb starts under the window buttons, at", top)
                WindowFrame.buttonsRoom = 0
            } },
            { what: "drag the thumb", then: () => {
                if (!test.bar) return
                input.mouseDrag(test.bar, test.bar.width / 2, 12, 0, 120)
                if (test.view.contentY <= 0) console.error("FAIL: dragging the thumb did not move Settings")
                group.implicitHeight = 16
            } },
            { what: "the page fits", until: () => !test.bar || test.view.contentHeight <= test.height, then: () => {
                if (test.bar && test.bar.visible) console.error("FAIL: a short Settings page still shows a scroll bar")
            } },
        ]
    }
}
