import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A part that takes a click with a handler leaves a drag to what
// scrolls: a zoomed picture pans, the text of a message and a list with files or people scroll, and
// the wheel of a time turns. The drag is no click there.
Item {
    id: test
    width: 1000
    height: 900
    readonly property bool busy: driver.busy
    property int clicks: 0
    TestEvent { id: events }

    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) {
            const hit = find(child, match)
            if (hit) return hit
        }
        return null
    }
    // Up by `by` px from a point of the item, in steps as a mouse sends them.
    function drag(item, x, y, by) {
        const from = item.mapToItem(test, x, y)
        events.mousePress(test, from.x, from.y, Qt.LeftButton, Qt.NoModifier, -1)
        for (let done = 10; done <= by; done += 10)
            events.mouseMove(test, from.x, from.y - done, -1, Qt.LeftButton, Qt.NoModifier)
        events.mouseRelease(test, from.x, from.y - by, Qt.LeftButton, Qt.NoModifier, -1)
    }
    function check(ok, what) {
        if (!ok) console.error("FAIL: " + what)
        if (test.clicks) console.error("FAIL: a drag is also a click: " + what)
        test.clicks = 0
    }

    PreviewImage {
        id: picture
        width: 400
        height: 200
        source: Qt.resolvedUrl("../../../ui/tests/fixtures/wide-image.png")
    }
    Flickable {
        id: files
        y: 220
        width: 400
        height: 100
        contentHeight: 600
        clip: true
        ComposeFileTray {
            id: tray
            width: parent.width
            files: [{ id: "1", name: "plan.pdf", size: 2100 }]
            onOpened: test.clicks++
        }
    }
    Flickable {
        id: people
        y: 340
        width: 400
        height: 100
        contentHeight: 600
        clip: true
        RecipientFields { id: fields; width: parent.width; recipients: [{ name: "Ada", email: "ada@example.com" }] }
    }
    TimeButton { id: time; x: 40; y: 480; minute: 600; clock: m => String(m) }
    ComposeSheet { id: message }
    property Flickable text: null
    property real before: 0

    StepDriver {
        id: driver
        steps: [
            { what: "the picture", until: () => picture.status === Image.Ready, then: () => picture.setZoom(4, 200, 100) },
            { what: "a drag on the zoomed picture", until: () => picture.zoomed, then: () => {
                  const view = find(picture, i => i.contentY !== undefined && i.flick)
                  const from = view.contentY
                  drag(picture, 200, 150, 100)
                  check(view.contentY > from + 40, "the zoomed picture pans, " + from + " to " + view.contentY)
              } },
            { what: "a drag on a file", until: () => tray.chipAt(0)?.opacity === 1, then: () => {
                  drag(tray.chipAt(0), 18, 30, 60)
                  check(files.contentY > 20, "the list with the file scrolls, " + files.contentY)
              } },
            { what: "a drag beside the people", then: () => {
                  drag(fields.toInput.parent, find(fields.toInput.parent, i => i.removeClicked !== undefined).width + 3, 15, 60)
                  check(people.contentY > 20, "the list with the people scrolls, " + people.contentY)
                  check(!fields.toInput.activeFocus, "a drag puts no cursor in the field")
              } },

            { what: "a time", then: () => time.openWheel() },
            { what: "a drag on its wheel", until: () => time.wheelItem?.opened, then: () => {
                  const wheel = time.wheelItem
                  test.before = wheel.position
                  drag(wheel.contentItem, wheel.width / 2, wheel.height / 2, 60)
                  check(wheel.position !== test.before && wheel.visible, "the wheel turns, " + test.before + " to " + wheel.position)
                  wheel.close()
              } },

            { what: "a new message", until: () => !time.wheelItem.visible, then: () => message.open() },
            { what: "a long text", until: () => message.opened && message.bodyEditor, then: () => {
                  message.bodyEditor.insert(0, "Some words<br>".repeat(80))
                  message.toInput.forceActiveFocus()
                  test.text = message.bodyEditor.parent.parent.parent
              } },
            { what: "a drag beside the text", until: () => !message.bodyEditor.activeFocus && test.text.contentHeight > test.text.height + 200, then: () => {
                  test.text.contentY = 0
                  drag(test.text, 6, 90, 60)
                  check(test.text.contentY > 20, "the text of the message scrolls, " + test.text.contentY)
                  check(!message.bodyEditor.activeFocus, "a drag puts no cursor in the text")
                  message.close()
              } },
            { what: "the message closes", until: () => !message.visible }
        ]
    }
}
