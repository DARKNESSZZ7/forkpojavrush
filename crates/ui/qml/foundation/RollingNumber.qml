import QtQuick
import Hyperbox.Ui

// A count that rolls to its new value (sidebar.md Motion S8): the old number goes up 6 px and
// fades, the new one comes from below; down when the count falls. Figures are tabular, so the
// width follows the digits only.
//     RollingNumber { value: 3; style: Theme.text.micro; color: Theme.fg }
// With `rolls: false` the new number fades in at its place: from 0.35 when it takes another
// number's place, from 0 when there was none.
Item {
    id: root

    property int value: 0
    readonly property string text: Format.count(value)
    property QtObject style: Theme.text.label
    property color color: Theme.fg
    property bool rolls: true
    // The value belongs to another thing now (a row of a list that is used again): no motion.
    property bool still: false

    implicitWidth: current.implicitWidth
    implicitHeight: current.implicitHeight
    clip: roll.running

    property int shown: value
    property bool rising: true
    onValueChanged: {
        if (value === shown) return
        const none = shown === 0
        rising = value > shown
        previous.text = current.text
        shown = value
        if (still) {
            roll.complete()
            fade.complete()
            return
        }
        if (!rolls) {
            if (value === 0 || current.text === previous.text) return
            fade.from = none ? 0 : 0.35
            fade.restart()
            return
        }
        // "14k+" stays "14k+" when one mail is read: nothing rolls.
        if (Theme.motionScale > 0 && visible && current.text !== previous.text) roll.restart()
    }

    component Figure: Item {
        property alias text: label.text
        implicitWidth: label.implicitWidth
        implicitHeight: label.implicitHeight
        width: root.width
        height: root.height
        Label {
            id: label
            anchors.horizontalCenter: parent.horizontalCenter
            style: root.style
            color: root.color
            font.features: { "tnum": 1 }
        }
    }

    Figure {
        id: previous
        opacity: 0
    }
    Figure {
        id: current
        text: Format.count(root.shown)
    }

    OpacityAnimator {
        id: fade
        target: current
        to: 1
        duration: Theme.fade(Theme.duration.base)
        easing.type: Easing.BezierSpline
        easing.bezierCurve: Theme.easing.enter
    }
    ParallelAnimation {
        id: roll
        readonly property int ms: Theme.duration.base * Theme.motionScale
        readonly property real distance: root.rising ? 6 : -6
        NumberAnimation { target: current; property: "y"; from: roll.distance; to: 0; duration: roll.ms; easing.type: Easing.BezierSpline; easing.bezierCurve: Theme.easing.enter }
        NumberAnimation { target: current; property: "opacity"; from: 0; to: 1; duration: roll.ms; easing.type: Easing.BezierSpline; easing.bezierCurve: Theme.easing.enter }
        NumberAnimation { target: previous; property: "y"; from: 0; to: -roll.distance; duration: roll.ms; easing.type: Easing.BezierSpline; easing.bezierCurve: Theme.easing.enter }
        NumberAnimation { target: previous; property: "opacity"; from: 1; to: 0; duration: roll.ms; easing.type: Easing.BezierSpline; easing.bezierCurve: Theme.easing.enter }
    }
}
