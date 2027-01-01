import QtQuick
import QtQuick.Templates as T
import Hyperbox.Ui

// A thin overlay scroll bar, as the design's scrolling lists (bundle.css .hb-listbox:
// scrollbar-width thin, a thumb on transparent). It shows while the view scrolls,
// while the pointer is near it or drags it, for a moment after `peek()`, and fades out after.
// It takes no width from the view. A press on the track jumps there; the thumb can be dragged.
// ScrollPage and ScrollList bring it.
T.ScrollBar {
    id: control

    // The view scrolls by wheel or touchpad (WheelScroller.scrolling); `active` covers flicks,
    // hover and drags.
    property bool scrolling: false
    // The pointer is within `reach` of the bar: it shows before the pointer finds its thin strip.
    readonly property bool near: reachHover.hovered
    readonly property bool hot: control.pressed || control.hovered
    readonly property bool shown: active || scrolling || near || peekTime.running

    // Shows the bar for a moment, so the person sees how long the view is (a thread that opens).
    function peek() { peekTime.restart() }

    // A 12 px strip with a 6 px thumb that widens to 8 px under the pointer: thin, as
    // `scrollbar-width: thin`, and easy to hit.
    implicitWidth: 12
    implicitHeight: 12
    padding: 2
    visible: size < 1
    hoverEnabled: true
    minimumSize: 32 / Math.max(1, vertical ? height : width)

    Timer { id: peekTime; interval: 1200 }

    // Passive, and on an item that takes no presses: a handler's margin widens its item's area,
    // and on the bar itself a press in the reach jumped the view instead of reaching the content.
    Item {
        anchors.fill: parent
        HoverHandler {
            id: reachHover
            margin: 16
        }
    }

    contentItem: Item {
        implicitWidth: 6
        implicitHeight: 6
        opacity: control.shown ? 1 : 0
        // In at once; out over duration-slow. A NumberAnimation, not an OpacityAnimator: the
        // animator's zero-length "in" never wrote its end value back, and the thumb stayed at 0.
        Behavior on opacity {
            id: fade
            NumberAnimation {
                duration: fade.targetValue > 0 ? 0 : Theme.fade(Theme.duration.slow)
            }
        }

        Rectangle {
            property real thickness: control.hot ? 8 : 6
            // The thumb stays at the view's edge as it widens.
            anchors.right: control.vertical ? parent.right : undefined
            anchors.bottom: control.vertical ? undefined : parent.bottom
            width: control.vertical ? thickness : parent.width
            height: control.vertical ? parent.height : thickness
            radius: thickness / 2
            // The control greys keep 3:1 against every surface, where line-strong was hard to see.
            color: control.hot ? Theme.controlHover : Theme.controlOff
            Behavior on thickness { NumberAnimation { duration: Theme.duration.fast * Theme.motionScale } }
        }
    }
}
