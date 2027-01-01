import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// The selection is painted over exactly the letters it holds: one that starts inside a run of
// text is colored to its last letter, not short of it by the letters before its start.
Item {
    id: test
    width: 600
    height: 200
    readonly property bool busy: driver.busy
    TestResult { id: result }
    function check(ok, msg) { if (!ok) console.error("FAIL: " + msg) }
    readonly property string body: "Some words before the selection starts here"

    Rectangle { anchors.fill: parent; color: "#000000" }
    MailPage {
        id: page
        width: 600
        html: "<!doctype html><style>body{margin:0;color:#ffffff;font:16px/24px sans-serif}</style><p style='margin:0'>" + test.body + "</p>"
    }
    // The letters' own box is colored behind them: the share of the row above the baseline that is
    // not the black page.
    function painted(from, to, y) {
        const image = result.grabImage(test)
        let n = 0
        for (let x = Math.ceil(from); x < Math.floor(to); ++x)
            if (image.red(x, y) + image.green(x, y) + image.blue(x, y) > 20) ++n
        return n / (Math.floor(to) - Math.ceil(from))
    }
    // The first and the last colored pixel of a row.
    function edges(y) {
        const image = result.grabImage(test)
        let first = -1, last = -1
        for (let x = 0; x < test.width; ++x)
            if (image.red(x, y) + image.green(x, y) + image.blue(x, y) > 20) {
                if (first < 0) first = x
                last = x
            }
        return [first, last]
    }
    property int edge: -1
    StepDriver {
        id: driver
        timeout: 10000
        steps: [
            { what: "the page shows", until: () => page.measured, then: () => {
                  check(page.selectText("selection starts here"), "the text selects")
              } },
            { what: "a frame", wait: 100, then: () => {
                  const op = page.ops().find(o => o.op === "text")
                  const y = Math.round(op.y + 1), end = op.x + op.width
                  check(page.selection() === "selection starts here", "the selection: " + page.selection())
                  check(painted(end - 40, end - 1, y) > 0.95, "the highlight reaches the last letter: " + painted(end - 40, end - 1, y))
                  check(painted(op.x, op.x + 100, y) < 0.05, "and leaves the letters before it: " + painted(op.x, op.x + 100, y))
                  check(page.selectText("Some words"), "the first words select")
              } },
            { what: "a frame", wait: 100, then: () => {
                  const op = page.ops().find(o => o.op === "text")
                  const y = Math.round(op.y + 1)
                  test.edge = edges(y)[1]
                  check(test.edge > 0 && page.selectText(" before the"), "the next words select")
              } },
            { what: "a frame", wait: 100, then: () => {
                  const op = page.ops().find(o => o.op === "text")
                  const next = edges(Math.round(op.y + 1))[0]
                  check(Math.abs(next - test.edge - 1) <= 1, "a highlight stops where the next letter's starts: " + test.edge + ", " + next)
              } }
        ]
    }
}
