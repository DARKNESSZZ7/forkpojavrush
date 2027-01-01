// nightly
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A large picture on the clipboard (a screenshot) goes into the text
// with real keys. The window does not stand still while the file of the picture is written, the words
// typed right after it stay behind it, and the draft has the picture. The decoded picture then leaves
// the memory.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property var compose: shell.compose
    readonly property var sheet: compose.sheet
    readonly property var body: sheet.bodyEditor
    // The longest time between two ticks since the paste, in ms.
    property double lastTick: 0
    property double longest: 0

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    TestEvent { id: events }
    function type(text) { for (const c of text) events.keyClickChar(c, Qt.NoModifier, -1) }
    function picture() { return compose.sheetState?.inlineFiles?.[0] }
    Timer {
        id: ticks
        interval: 1
        repeat: true
        onTriggered: {
            const now = Date.now()
            test.longest = Math.max(test.longest, now - test.lastTick)
            test.lastTick = now
        }
    }

    Item {
        width: 1280
        height: 800
        AppShell { id: shell; anchors.fill: parent }
    }

    StepDriver {
        id: driver
        timeout: 15000
        steps: [
            { what: "the first thread is open", until: () => shell.thread !== null && compose.message >= 0, then: () => events.keyClick(Qt.Key_C, Qt.NoModifier, -1) },
            { what: "C opens the sheet", until: () => sheet.opened, then: () => {
                  check(WheelInput.copyNoise(3000, 2000), "a picture on the clipboard")
                  test.body.forceActiveFocus()
                  type("Look: ")
              } },
            { what: "the window rests", until: () => driver.waited > 500, then: () => {
                  test.lastTick = Date.now()
                  ticks.start()
                  events.keyClick(Qt.Key_V, Qt.ControlModifier, -1)
              } },
            { what: "the picture has its place", until: () => test.body.format.imageIds().length === 1 && test.longest > 0, then: () => type("nice") },
            { what: "the draft has the picture", until: () => test.picture()?.state === "ready", then: () => {
                  check(test.picture().size > 1000000, "the whole file: " + test.picture().size)
              } },
            { what: "the text shows it", until: () => test.body.format.imageAt(6).width > 100, then: () => {
                  ticks.stop()
                  check(test.longest < 100, "the window stood still for " + test.longest + " ms")
                  const html = test.body.format.html()
                  check(html.indexOf("Look: <img") >= 0 && html.indexOf("nice") > html.indexOf("<img"), "the words stay around it: " + html)
                  check(WheelInput.copyNoise(0, 0), "an empty clipboard")
              } },
            { what: "nothing holds the decoded picture", until: () => WheelInput.noisePictures() === 0, then: () => {
                  sheet.discardClicked()
              } },
            { what: "the sheet goes", until: () => !sheet.visible, then: () => compose.toast.close() },
        ]
    }
}
