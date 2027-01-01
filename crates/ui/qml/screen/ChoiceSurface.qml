import QtQuick
import Hyperbox.Ui

// The background of a choice card: one rule for every card that picks one of a few (the theme
// picker's rows, Settings › Appearance › Account in the list; AccountMark README, "choice-card
// rule"). The fill follows the pointer, the fg edge and the check tell the choice:
// rest no fill and a 1 px line; hover the card's hover fill and a line-strong edge; pressed the
// card's pressed fill; chosen the hover fill and a 1.5 px fg edge. It sits on a card, so it takes
// the card's state colors (surfaceCardHover, surfaceCardPressed): on islands surfaceHover is the
// card's own color, and a hover there showed nothing. Fill and edge color: instant in, out over
// duration-fast; the width changes at once. Keyboard focus is the FocusRing outside the edge.
//     background: ChoiceSurface { selected: root.selected; hovered: root.hovered; down: root.down; focused: root.visualFocus }
Rectangle {
    id: root

    property bool selected: false
    property bool hovered: false
    property bool down: false
    property bool focused: false

    radius: Theme.radiusMd
    color: down ? Theme.surfaceCardPressed : hovered || selected ? Theme.surfaceCardHover : "transparent"
    border.width: selected ? 1.5 : 1
    border.color: selected ? Theme.fg : hovered || down ? Theme.lineStrong : Theme.line
    StateFade on color { instant: () => root.hovered || root.down || root.selected }
    StateFade on border.color { instant: () => root.hovered || root.down || root.selected }

    FocusRing {
        visible: root.focused
        radius: Theme.radiusMd
    }
}
