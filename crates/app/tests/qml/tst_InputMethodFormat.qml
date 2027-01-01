import QtQuick
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Text of an input method (Japanese, an accent) in the composer gets
// the format that typed text gets: a mark that was turned on with no selection, none of a link that it
// comes after, and over a selection the format of the text it replaces.
Item {
    id: test
    width: 400
    height: 200
    readonly property bool busy: driver.busy

    // Puts `html` in the editor and selects from `from` to `to`.
    function start(html, from, to) {
        area.load(html, "")
        area.forceActiveFocus()
        area.select(from, to ?? from)
    }
    function expect(html, what) {
        if (area.format.html() !== html) console.error("FAIL: " + what + ": " + area.format.html())
    }

    RichTextArea {
        id: area
        anchors.fill: parent
    }

    StepDriver {
        id: driver
        steps: [
            { what: "the editor has the focus", until: () => { area.forceActiveFocus(); return area.activeFocus }, then: () => {
                  start("<p>see now</p>", 4)
                  area.format.toggleBold()
                  WheelInput.inputText("´", "")
                  WheelInput.inputText("", "é")
                  WheelInput.inputText("", "t")
                  expect("<p>see <b>ét</b>now</p>", "an accent and the letter after it are bold")
                  area.format.toggleBold()
                  WheelInput.inputText("", "x")
                  expect("<p>see <b>ét</b>xnow</p>", "and plain when bold is off again")
              } },
            { what: "one undo step", then: () => {
                  start("<p>see now</p>", 4)
                  area.format.toggleItalic()
                  WheelInput.inputText("n", "")
                  WheelInput.inputText("に", "")
                  WheelInput.inputText("", "に")
                  expect("<p>see <i>に</i>now</p>", "composed text is italic when it is done")
                  area.undo()
                  expect("<p>see now</p>", "one undo takes it away with its mark")
              } },
            { what: "a link", then: () => {
                  start("<p>see docs</p>", 4, 8)
                  area.cursorPosition = area.format.setLink("docs", "https://example.com")
                  WheelInput.inputText("", "é")
                  expect('<p>see <a href="https://example.com">docs</a>é</p>', "text after a new link is not part of it")
              } },
            { what: "a selection", then: () => {
                  start("<p>see <b>docs</b></p>", 4, 8)
                  WheelInput.inputText("", "é")
                  expect("<p>see <b>é</b></p>", "text over bold text is bold")
                  area.undo()
                  expect("<p>see <b>docs</b></p>", "one undo brings the old text back")
                  start("<p>see <b>docs</b></p>", 4, 8)
                  WheelInput.inputText("n", "")
                  WheelInput.inputText("", "に")
                  expect("<p>see <b>に</b></p>", "composed text over bold text is bold")
                  start("<p><b>see </b>now</p>", 4, 7)
                  WheelInput.inputText("", "é")
                  expect("<p><b>see </b>é</p>", "text over plain text is plain")
              } },
            { what: "a mark that is on, and the cursor goes away", then: () => {
                  start("<p>one</p><p>two</p>", 3)
                  area.format.toggleBold()
                  area.cursorPosition = 7
                  WheelInput.inputText("", "é")
                  expect("<p>one</p><p>twoé</p>", "text at another place is plain")
              } },
        ]
    }
}
