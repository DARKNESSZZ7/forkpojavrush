import QtQuick
import Hyperbox.Ui
import "support"

// Run by crates/app/tests/qml.rs. ThreadRow's account mark (AccountMark README, "In thread lists"):
// "bar" draws a 3 px bar in the account's color 8 px left of the row's fill, in both densities;
// "dot" the 6 px dot before the time, in both densities; "icon" the account's
// icon or letter before the time, with the time column at the list's widest short time. A list of
// one account (`oneAccount`) shows no mark in any style; the unread dot stays.
Item {
    id: test
    readonly property bool busy: driver.busy
    width: 600
    height: 400

    function check(ok, what) {
        if (!ok) console.error("FAIL: " + what)
    }
    function find(item, name) {
        if (item.objectName === name) return item
        for (const child of item.children) {
            const hit = find(child, name)
            if (hit) return hit
        }
        return null
    }

    Column {
        width: 600
        ThreadRow {
            id: row
            width: 600
            from: "Lina Haddad"
            subject: "Flight change"
            time: "9 min ago"
            unread: true
            account: 7
            accountIconPath: "M3 3h18v18H3z"
            accountLetter: "W"
            timeColumnWidth: 64
        }
    }

    StepDriver {
        id: driver
        steps: [
            { what: "the default is the dot", until: () => true,
              then: () => {
                  check(find(row, "rowAccountDot").visible, "Compact dot shows by default")
                  check(!find(row, "rowAccountBar").visible && !find(row, "rowAccountIcon").visible, "no bar, no icon")
                  row.accountStyle = "bar"
              } },
            { what: "the bar", until: () => find(row, "rowAccountBar").visible,
              then: () => {
                  const bar = find(row, "rowAccountBar")
                  check(bar.x === row.leftInset - 8 && bar.width === 3, "3 px, 8 px left of the fill: x " + bar.x)
                  check(bar.y === 7 && bar.height === row.height - 14, "7 px from the top and bottom")
                  check(Qt.colorEqual(bar.color, Theme.accountColor(7)), "the account's color (Green)")
                  check(!find(row, "rowAccountDot").visible, "no dot with the bar")
                  row.forceState = "hover"
                  check(bar.visible && bar.x === row.leftInset - 8, "hover does not touch the bar")
                  row.forceState = ""
                  row.density = "comfortable"
              } },
            { what: "the bar in Comfortable", until: () => row.height === Theme.rowComfortable,
              then: () => {
                  const bar = find(row, "rowAccountBar")
                  check(bar.y === 10 && bar.height === row.height - 20, "10 px from the top and bottom")
                  row.accountStyle = "dot"
                  check(find(row, "rowAccountDot").visible, "Comfortable: the dot by the time")
                  row.accountStyle = "icon"
              } },
            { what: "the icon", until: () => find(row, "rowAccountIcon").visible,
              then: () => {
                  const icon = find(row, "rowAccountIcon")
                  check(icon.glyph && icon.iconPath === "M3 3h18v18H3z", "the account's icon path")
                  check(!find(row, "rowAccountBar").visible, "no bar with the icon")
                  row.accountIconPath = ""
                  check(icon.letter === "W" && !icon.hasIcon, "no icon chosen: the letter")
                  row.oneAccount = true
              } },
            { what: "one account: no mark", until: () => true,
              then: () => {
                  check(find(row, "rowAccountIcon").opacity === 0, "the icon hides and keeps its space")
                  row.accountStyle = "bar"
                  check(!find(row, "rowAccountBar").visible, "no bar in a one-account list")
              } },
        ]
    }
}
