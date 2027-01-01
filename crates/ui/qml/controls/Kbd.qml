import QtQuick
import QtQuick.Templates as T
import Hyperbox.Ui

// Keyboard keys, written as the design writes them: Kbd { keys: "Ctrl K" }. Each cap shows the
// platform's own word or symbol for the key (KeyLabel: ⌘ K on macOS). Shown only in tooltips,
// menus, the palette and the shortcut sheet.
// `size: 20` is a key in a row of keys (Settings › Keyboard): mono 12/16 in fg, and one press per
// cap where the platform writes a press as one word (macOS: "⇧⌘L"). 18 is a key in a sentence.
Row {
    id: root

    // Space-separated keys, the modifiers first ("Ctrl Shift L").
    property string keys
    // 18 (a key in a sentence, a tooltip, a menu) | 20 (a key in a row of keys).
    property int size: 18
    // The key face. Inside floating layers (tooltip, menu, palette) use Theme.surfaceRaisedHover.
    property color keyColor: Theme.surface
    // fg-disabled on a disabled menu item; fg in a row of keys.
    property color textColor: size === 20 ? Theme.fg : Theme.fgMuted
    // The cap's edge: danger on a refused key, fg on a key a search found.
    property color edgeColor: Theme.lineStrong
    // A flat 1 px edge all round (a found key), not the key's thicker bottom.
    property bool flat: false
    // "+" between the caps of one press (Settings › Keyboard, as VS Code writes them), so a
    // press never reads as two presses: [Ctrl]+[3], and [G] [G] for two presses.
    property bool joined: false

    spacing: joined ? 0 : 3
    Accessible.role: Accessible.StaticText
    Accessible.name: KeyLabel.text(keys)

    // Made the first time the hint shows, then kept (as Icon): menus and rows hold hidden key
    // hints from the start, and a page that hides and shows again does not build them again.
    property bool shown: false
    onVisibleChanged: if (visible) shown = true
    Component.onCompleted: if (visible) shown = true
    Repeater {
        model: !root.shown ? [] : root.size === 20 ? KeyLabel.pressCaps(root.keys) : KeyLabel.caps(root.keys)
        delegate: T.Control {
            id: cap

            required property string modelData
            required property int index
            // The "+" before a cap of a joined press: in the cap's left inset, so it takes room
            // and the key face starts after it.
            readonly property real plusRoom: root.joined && index > 0 ? Math.ceil(plus.implicitWidth) : 0

            // .hb-kbd: min-width 18, height 18, padding 0 5px, border 1 px (2 px at the bottom).
            // In a row of keys: 20 × 20 at least.
            implicitWidth: plusRoom + Math.max(root.size, Math.round(Math.max(implicitBackgroundWidth, implicitContentWidth + (root.size === 20 ? 10 : 12))))
            implicitHeight: Math.round(Math.max(implicitBackgroundHeight + topInset + bottomInset, implicitContentHeight + topPadding + bottomPadding))
            leftInset: plusRoom
            leftPadding: plusRoom + (root.size === 20 ? 5 : 6)
            rightPadding: root.size === 20 ? 5 : 6
            topPadding: root.size === 20 ? 2 : 1
            bottomPadding: 2

            Label {
                id: plus
                visible: cap.plusRoom > 0
                anchors.verticalCenter: parent.verticalCenter
                leftPadding: 2
                rightPadding: 2
                style: Theme.text.caption
                color: Theme.fgSubtle
                text: "+"
            }

            background: Rectangle {
                implicitHeight: root.size
                radius: Theme.radiusXs
                color: root.edgeColor
                // The face inside the border.
                Rectangle {
                    anchors { fill: parent; leftMargin: 1; rightMargin: 1; topMargin: 1; bottomMargin: root.flat ? 1 : 2 }
                    radius: Theme.radiusXs - 1
                    color: root.keyColor
                }
            }

            contentItem: Label {
                horizontalAlignment: Text.AlignHCenter
                verticalAlignment: Text.AlignVCenter
                style: root.size === 20 ? Theme.text.monoQuery : Theme.text.monoKey
                color: root.textColor
                text: cap.modelData
            }
        }
    }
}
