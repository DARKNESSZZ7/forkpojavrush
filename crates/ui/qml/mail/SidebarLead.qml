import QtQuick
import Hyperbox.Ui

// The folders before the name in a row of the folder tree: "Clients › Acme ›", quiet. It gets
// short before the name does, down to `least`. While a branch around the row opens or closes, it
// goes from the folders `from` to the folders `to`, cut at its start, as `mix` goes from 0 to 1.
Item {
    id: root

    property var from: []
    property var to: []
    property real mix: 0
    // The room beside the name.
    property real room: wanted

    // The longer of the two is on screen during the way, and its end is next to the name. At the
    // end of the way only `to` counts.
    readonly property bool longFrom: mix < 1 && from.length >= to.length
    readonly property var parts: longFrom ? from : to
    readonly property var brief: longFrom ? to : from
    // 0: the long one; 1: the short one.
    readonly property real share: from.length === to.length ? 0 : longFrom ? mix : 1 - mix
    readonly property real full: widthOf(parts)
    readonly property real wanted: full + (widthOf(brief) - full) * share
    // A way of fewer than four letters shows whole; a longer one keeps 44 px.
    readonly property real least: parts.join("").length < 4 ? wanted : 44
    readonly property real given: Math.max(Math.min(least, wanted), Math.min(wanted, room))

    // A way that lost folders needs less than its room: the name follows it at once.
    readonly property real used: path.pieces.reduce((sum, piece) => sum + piece.width, 0) + (path.pieces.length - 1) * step
    implicitWidth: share > 0 ? given : used + step
    implicitHeight: path.implicitHeight
    clip: share > 0
    opacity: brief.length ? 1 : 1 - share

    function widthOf(parts) {
        if (!parts.length) return 0
        return parts.reduce((sum, part) => sum + Math.ceil(metrics.advanceWidth(part)), 0) + parts.length * step
    }
    // The "›" and the space beside it, as FolderPath draws it.
    readonly property real step: path.gap

    FontMetrics {
        id: metrics
        font: sign.font
    }
    FolderPath {
        id: path
        anchors { right: sign.left; rightMargin: root.share > 0 ? 0 : root.used - width; top: sign.top }
        width: Math.max(0, (root.share > 0 ? root.full : root.given) - root.step)
        // A path with a sign is as high as the sign: its words stay on the line of the name.
        height: pieces.length > 1 ? sign.height : implicitHeight
        quietColor: Theme.fgSubtle
        color: Theme.fgSubtle
        parts: root.parts
    }
    Label {
        id: sign
        anchors { right: parent.right; top: parent.top }
        width: root.step
        horizontalAlignment: Text.AlignHCenter
        style: Theme.text.control
        color: Theme.fgSubtle
        text: "›"
    }
}
