import QtQuick
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The hours over the drawing of the free times ("7 AM", "9 AM", …)
// never touch, at each text size and in each width that the setup gives the drawing.
Item {
    id: test
    width: 600
    height: 1200
    readonly property bool busy: driver.busy
    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    // The hours are the texts of the axis style that are not the start of a free time (medium).
    function hours(item, out = []) {
        if (item.text !== undefined && item.contentWidth !== undefined && /^\d+(:\d\d)?(\s[AP]M)?$/.test(item.text) && item.font.weight !== Font.Medium) out.push(item)
        for (const child of item.children ?? []) hours(child, out)
        return out
    }
    function apart(card, what) {
        const all = hours(card).map(l => ({ text: l.text, left: l.mapToItem(card, 0, 0).x, right: l.mapToItem(card, l.width, 0).x })).sort((a, b) => a.left - b.left)
        check(all.length > 1, `the hours show ${what}: ${all.map(h => h.text)}`)
        for (let i = 1; i < all.length; i++)
            check(all[i].left >= all[i - 1].right + 2, `${all[i - 1].text} and ${all[i].text} do not touch ${what}: ${Math.round(all[i - 1].right)} and ${Math.round(all[i].left)}`)
    }

    readonly property var cards: [wide, narrow, early]
    Column {
        spacing: 24
        component Day: BookingFreeTimes { property var open: [480, 1080]; weekly: [0, 1, 2, 3, 4, 5, 6].map(() => [open]) }
        Day { id: wide; width: 472 }
        Day { id: narrow; width: 352 }
        Day { id: early; width: 352; open: [510, 1050] }
    }

    StepDriver {
        id: driver
        readonly property var at: scale => [
            { what: "text size " + scale, then: () => Theme.textScale = scale },
            { what: "the hours at " + scale, until: () => driver.waited > 100, then: () => test.cards.forEach(card => test.apart(card, `in ${card.width} px at text size ${scale}`)) },
        ]
        steps: at(1).concat(at(1.125), at(1.25), [{ what: "the size as it was", then: () => Theme.textScale = 1 }])
    }
}
