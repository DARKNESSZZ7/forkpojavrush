import QtQuick
import Hyperbox.Ui
import "support"

// Run by crates/app/tests/qml.rs. A suggested name or address that is too wide ends in an ellipsis
// inside its own width, at every width and wherever the marked letters are, and still asks for the
// room of its whole text. One that fits is whole.
Item {
    id: test
    width: 400
    height: 200
    readonly property bool busy: driver.busy

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    // The parts of the text that show, in order.
    function parts(item, out = []) {
        for (const c of item.children) {
            if (!c.visible || c.width <= 0) continue
            if (c.truncated !== undefined) out.push(c)
            else parts(c, out)
        }
        return out
    }
    function endsCut(label) { return label !== undefined && label.contentWidth > 3 && (label.truncated || label.text.endsWith("…")) }
    function row(item) { return item.children.find(c => c.forceLayout !== undefined) }
    function checkWidths(line) {
        const whole = line.implicitWidth
        for (let width = 16; width < whole - 1; width++) {
            line.width = width
            row(line).forceLayout()
            const shown = parts(line)
            const last = shown[shown.length - 1]
            const what = `"${line.text}" with "${line.query}" at ${width}: `
            check(endsCut(last), what + "it ends in an ellipsis")
            check(shown.slice(0, -1).every(p => !endsCut(p)), what + "and has one only at the end")
            // Qt rounds the width of the letters up.
            check(last && last.mapToItem(line, last.contentWidth, 0).x < width + 1, what + "the ellipsis is inside")
            check(line.implicitWidth === whole, what + "it asks for " + line.implicitWidth + ", not " + whole)
        }
        line.width = Math.ceil(whole)
        row(line).forceLayout()
        const all = parts(line)
        check(all.every(p => !p.truncated) && all.map(p => p.text).join("") === line.text, `"${line.text}" is whole when it fits`)
    }
    component Line: MarkedLabel { text: "lina.haddad@example.com"; style: Theme.text.caption }

    Column {
        Line { id: first; query: "li" }
        Line { id: middle; query: "haddad" }
        Line { id: end; query: "com" }
        Line { id: many; query: "a e" }
        Line { id: narrow; query: "i"; text: "ilidia.illig@example.com" }
        Line { id: none }
        ListOption { id: person; width: 130; text: "Lina Haddad"; address: "lina.haddad@example.com"; query: "li" }
    }

    StepDriver {
        id: driver
        steps: [
            { what: "the lines show", until: () => first.width > 100 && person.height > 0, then: () => {
                  for (const line of [first, middle, end, many, narrow, none]) checkWidths(line)
                  const shown = parts(person.contentItem)
                  check(endsCut(shown[shown.length - 1]), "the address of a suggested person ends in an ellipsis")
              } },
        ]
    }
}
