import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A click in a popup does what it does there, and nothing behind the
// popup: a click on a file of a new message also opened the file of the mail under it. Each part that
// takes a click with a handler is in a modal popup over an item with handlers for a left and a right
// click; that item gets no click.
Item {
    id: test
    width: 1000
    height: 900
    readonly property bool busy: driver.busy
    property int behind: 0
    property int chosen: 0
    TestEvent { id: events }

    TapHandler { onTapped: test.behind++ }
    TapHandler { acceptedButtons: Qt.RightButton; onTapped: test.behind++ }

    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) {
            const hit = find(child, match)
            if (hit) return hit
        }
        return null
    }
    function click(item, x, y, button = Qt.LeftButton) { events.mouseClick(item, x, y, button, Qt.NoModifier, -1) }

    component Case: QtObject {
        property string name
        property Component part
        property var press // clicks in the part it gets
        property var done // the click did its work there
    }

    readonly property list<Case> cases: [
        Case {
            name: "the space beside the people of a message"
            part: Component { RecipientFields { recipients: [{ name: "Ada", email: "ada@example.com" }] } }
            press: item => click(item.toInput.parent, find(item, i => i.removeClicked !== undefined).width + 3, 10)
            done: item => item.toInput.activeFocus
        },
        Case {
            name: "a file of a message"
            part: Component {
                ComposeFileTray {
                    files: [{ id: "1", name: "plan.pdf", size: 2100 }]
                    onOpened: test.chosen++
                }
            }
            press: item => click(item.chipAt(0), 18, item.chipAt(0).height / 2)
            done: () => test.chosen > 0
        },
        Case {
            name: "a file of a message with the right button"
            part: Component { ComposeFileTray { files: [{ id: "1", name: "plan.pdf", size: 2100 }] } }
            press: item => click(item.chipAt(0), 18, item.chipAt(0).height / 2, Qt.RightButton)
            done: item => {
                const menu = item.chipAt(0).contextMenu
                if (!menu?.opened) return false
                menu.close()
                return true
            }
        },
        Case {
            name: "a picture"
            part: Component { PreviewImage { width: 400; height: 300; source: Qt.resolvedUrl("../../../ui/tests/fixtures/wide-image.png") } }
            press: item => click(item, 200, 150)
            done: item => item.status === Image.Ready
        }
    ]
    // Parts with a popup of their own.
    TimeButton { id: time; x: 40; y: 400; minute: 600; clock: m => String(m) }
    CommandPalette { id: palette; shortcutLink: true; onShortcutsRequested: test.chosen++ }
    ComposeSheet { id: message }

    T.Popup {
        id: sheet
        parent: T.Overlay.overlay
        anchors.centerIn: parent
        modal: true
        focus: true
        width: 600
        height: 400
        padding: 20
        // The part has its own height.
        contentItem: Item { Loader { id: slot; width: parent.width } }
    }

    function clean(name) {
        if (test.behind) console.error("FAIL: a click on " + name + " also clicks what is behind the popup")
        test.behind = 0
        test.chosen = 0
    }
    function stepsOf(one) {
        return [
            { what: "the popup with " + one.name, until: () => !sheet.visible, then: () => { slot.sourceComponent = one.part; sheet.open() } },
            { what: one.name, until: () => sheet.opened && slot.item.status !== Image.Loading && (!slot.item.chipAt || slot.item.chipAt(0)?.opacity === 1),
              then: () => one.press(slot.item) },
            { what: "a click on " + one.name, until: () => one.done(slot.item), then: () => { clean(one.name); sheet.close() } },
        ]
    }

    StepDriver {
        id: driver
        steps: [
            { what: "the item behind", then: () => click(test, 10, 10) },
            { what: "it takes a click", until: () => test.behind === 1, then: () => test.behind = 0 },
            ...[].concat(...Array.from(test.cases).map(test.stepsOf)),

            { what: "a time", until: () => !sheet.visible, then: () => time.openWheel() },
            { what: "a click on its row", until: () => time.wheelItem?.opened, then: () => {
                  const wheel = time.wheelItem
                  click(wheel.contentItem, wheel.width / 2, wheel.height / 2)
              } },
            { what: "keeps the time", until: () => !time.wheelItem.visible, then: () => clean("the wheel of a time") },

            { what: "the palette", then: () => palette.open() },
            { what: "its foot", until: () => palette.opened,
              then: () => click(find(palette.contentItem, i => i.Accessible.role === Accessible.Button && i.Accessible.name === "Keyboard shortcuts"), 10, 10) },
            { what: "opens the shortcuts", until: () => test.chosen === 1, then: () => { clean("the foot of the palette"); palette.close() } },

            { what: "a new message", until: () => !palette.visible, then: () => message.open() },
            { what: "the empty part of its text", until: () => message.opened && message.bodyEditor, then: () => {
                  message.toInput?.forceActiveFocus()
                  click(message.bodyEditor.parent, 6, 60)
              } },
            { what: "takes the cursor", until: () => message.bodyEditor.activeFocus, then: () => {
                  clean("the empty part of a message")
                  message.bodyEditor.insert(0, "Some words")
                  click(message.bodyEditor, 20, 8, Qt.RightButton)
                  clean("the text of a message with the right button")
                  message.close()
              } },
            { what: "the message closes", until: () => !message.visible }
        ]
    }
}
