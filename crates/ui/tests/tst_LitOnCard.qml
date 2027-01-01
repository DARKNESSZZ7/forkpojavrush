import QtQuick
import Hyperbox.Ui
import "support"

// Run by crates/app/tests/qml.rs. A button that is on has a fill you can see on the card it is on, in
// every theme and layout, and it keeps the fill of the page and of the rail there.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property var looks: [].concat(...Theme.themes.map(theme => ["classic", "islands", "inverted"].map(layout => ({ theme, layout }))))
    width: 200
    height: 100

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function linear(c) { return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4) }
    function light(c) { return 0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b) + 0.05 }
    function contrast(a, b) { return Math.max(light(a), light(b)) / Math.min(light(a), light(b)) }
    function filled(button, color) { return Qt.colorEqual(button.background.color, color) }

    Row {
        IconButton { id: onCard; onCard: true; active: true; size: "sm"; icon.name: "more"; text: "On a card" }
        IconButton { id: onPage; active: true; size: "sm"; icon.name: "more"; text: "On the page" }
        IconButton { id: onNav; onNav: true; active: true; size: "sm"; icon.name: "more"; text: "On the rail" }
    }

    StepDriver {
        id: driver
        steps: [].concat(...test.looks.map(look => {
            const where = look.theme + ", " + look.layout
            return [
                { what: where, then: () => {
                    Theme.current = look.theme
                    Theme.layout = look.layout
                } },
                { what: where + ": the fills", until: () => test.filled(onPage, Theme.surfaceSelected) && test.filled(onNav, Theme.navSelected) && driver.waited > 200, then: () => {
                    const on = test.contrast(onCard.background.color, Theme.surfaceCard)
                    test.check(on >= 1.12, `${where}: on a card the fill is ${on.toFixed(2)}:1`)
                } }
            ]
        }))
    }
}
