import QtQuick
import Hyperbox.Ui

// The letters [from, to] of a Label that a search found (mark.hb-mark: the highlight fill, radius
// 2 px, 1 px wider at each side). A child of the Label, behind its text:
//     Label { id: name; LabelMark { label: name; range: [0, 3] } }
Rectangle {
    id: root

    required property Text label
    property var range: []

    visible: range.length > 0
    z: -1
    x: before.advanceWidth - 1
    width: found.advanceWidth + 2
    height: label.height
    radius: 2
    color: Theme.highlight

    TextMetrics { id: before; font: root.label.font; text: root.visible ? root.label.text.slice(0, root.range[0]) : "" }
    TextMetrics { id: found; font: root.label.font; text: root.visible ? root.label.text.slice(root.range[0], root.range[1]) : "" }
}
