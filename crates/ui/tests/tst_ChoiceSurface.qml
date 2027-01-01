import QtQuick
import Hyperbox.Ui
import "support"

// Run by crates/app/tests/qml.rs. The choice-card rule (ChoiceSurface; the theme picker's rows and
// Settings › Appearance › Account in the list): on a settings card the hover and pressed fills are
// the card's own state colors, so a hover shows on every layout; on islands `surfaceHover` is the
// card's own color, and the theme rows' hover showed nothing in dark. Chosen: the hover fill, a
// 1.5 px fg edge; rest: no fill and a 1 px line.
Item {
    id: test
    readonly property bool busy: driver.busy
    width: 400
    height: 200

    function check(ok, what) {
        if (!ok) console.error("FAIL: " + Theme.current + " " + Theme.layout + ": " + what)
    }

    ChoiceSurface { id: rest; width: 160; height: 36 }
    ChoiceSurface { id: hovered; y: 40; width: 160; height: 36; hovered: true }
    ChoiceSurface { id: pressed; y: 80; width: 160; height: 36; down: true }
    ChoiceSurface { id: chosen; y: 120; width: 160; height: 36; selected: true }
    ThemeCard { id: card; y: 160; name: "Nord"; forceState: "hover" }

    function checkAll() {
        check(rest.color.a === 0 && rest.border.width === 1 && Qt.colorEqual(rest.border.color, Theme.line), "rest: no fill, a 1 px line")
        check(Qt.colorEqual(hovered.color, Theme.surfaceCardHover) && !Qt.colorEqual(hovered.color, Theme.surfaceCard), "hover: the card's hover fill, not the card's color")
        check(Qt.colorEqual(hovered.border.color, Theme.lineStrong), "hover: a line-strong edge")
        check(Qt.colorEqual(pressed.color, Theme.surfaceCardPressed), "pressed: the card's pressed fill")
        check(Qt.colorEqual(chosen.color, Theme.surfaceCardHover) && chosen.border.width === 1.5 && Qt.colorEqual(chosen.border.color, Theme.fg), "chosen: the hover fill and a 1.5 px fg edge")
        check(Qt.colorEqual(card.background.color, Theme.surfaceCardHover), "a theme row takes the same hover")
    }

    StepDriver {
        id: driver
        steps: [
            { what: "classic dark", until: () => true,
              then: () => { Theme.current = "dark"; Theme.layout = "classic" } },
            { what: "check classic dark", until: () => true, then: () => {
                  test.checkAll()
                  Theme.layout = "islands"
              } },
            { what: "check islands dark: the hover that showed nothing", until: () => Theme.islands, then: () => {
                  test.checkAll()
                  Theme.current = "light"
              } },
            { what: "check islands light", until: () => Theme.current === "light", then: () => {
                  test.checkAll()
                  Theme.current = "dark"
                  Theme.layout = "classic"
              } },
        ]
    }
}
