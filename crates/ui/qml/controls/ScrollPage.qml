import QtQuick
import QtQuick.Templates as T
import Hyperbox.Ui

// A page that scrolls: a Flickable with the kit's wheel and touchpad scrolling and its overlay
// scroll bar, that stops at its ends. For rows from a model, use ScrollList. Every scrolling view
// is one of the two (crates/app/tests/scroll_views.rs).
//     ScrollPage {
//         contentWidth: width
//         contentHeight: column.implicitHeight
//         ColumnLayout { id: column; … }
//     }
Flickable {
    id: root

    property bool bar: true
    // Where the thumb starts, from the view's top: lower where something covers that corner.
    property real barTop: 2
    // An outer view stretches past its ends on macOS (WheelScroller).
    property bool overscroll: false
    readonly property alias scroller: scroller
    readonly property alias scrollBar: scrollBar

    boundsBehavior: Flickable.StopAtBounds

    WheelScroller { id: scroller; flickable: root; overscroll: root.overscroll }
    T.ScrollBar.vertical: ScrollBar {
        id: scrollBar
        visible: root.bar && size < 1
        scrolling: scroller.scrolling
        topPadding: root.barTop
    }
}
