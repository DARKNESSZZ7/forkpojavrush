import QtQuick
import QtTest
import Hyperbox
import "../../../ui/tests/support"

// A drag that selects past the reader's bottom edge scrolls the reader, and the selection follows
// the text that comes under the pointer.
Item {
    id: test
    width: 600
    height: 400
    readonly property bool busy: driver.busy
    TestEvent { id: input }
    function check(ok, msg) { if (!ok) console.error("FAIL: " + msg) }
    readonly property string page: "<!doctype html><style>body{margin:0;font:16px/24px sans-serif}</style>"
        + Array.from({ length: 60 }, (_, i) => "<p>Line number " + i + " of the long message.</p>").join("")

    Flickable {
        id: reader
        width: 500
        height: 200
        contentHeight: body.height
        clip: true
        HtmlBody {
            id: body
            width: 500
            html: test.page
        }
    }
    property real startY: 0
    property real stopped: 0
    property int before: 0
    StepDriver {
        id: driver
        timeout: 10000
        steps: [
            { what: "the page shows", until: () => body.ready && body.page, then: () => {
                  const first = body.page.probe("Line number 1 ")
                  input.mousePress(body.page, first.x + 2, first.y + first.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
                  input.mouseMove(body.page, first.x + 40, first.y + first.height / 2, -1, Qt.LeftButton, Qt.NoModifier)
                  // 40 px below the reader's bottom edge.
                  input.mouseMove(body.page, first.x + 40, reader.height + 40, -1, Qt.LeftButton, Qt.NoModifier)
                  test.startY = reader.contentY
                  test.before = body.page.selection().length
              } },
            { what: "the reader scrolls while the pointer stays past its edge", until: () => reader.contentY > test.startY + 100, then: () => {
                  const text = body.page.selection()
                  check(text.startsWith("ine number 1 ") || text.startsWith("Line number 1 ") || text.startsWith("number 1"), "the selection starts at the press: " + JSON.stringify(text.slice(0, 30)))
                  check(text.length > test.before + 70, "the selection follows the text under the pointer as the reader scrolls: " + test.before + " then " + text.length + " letters")
                  const pointer = body.page.mapFromItem(reader, 40, reader.height + 40)
                  input.mouseRelease(body.page, pointer.x, pointer.y, Qt.LeftButton, Qt.NoModifier, -1)
              } },
            { what: "the scroll stops with the drag", until: () => !body.page.selecting, then: () => {
                  test.startY = reader.contentY
                  test.stopped = Date.now()
              } },
            { what: "and stays", until: () => Date.now() - test.stopped > 200, then: () => check(reader.contentY === test.startY, "the reader stops when the button is up: " + reader.contentY + " was " + test.startY) },
        ]
    }
}
