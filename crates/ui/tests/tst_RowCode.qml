import QtQuick
import QtTest
import Hyperbox.Ui
import "support"

// Run by crates/app/tests/qml.rs. The verification code in a list row (ThreadRow `code`): the pill
// keeps the row's height and is never cut, the subject and the sender give way, a click emits
// codeClicked and not clicked, and the tooltip says "Copied".
Item {
    id: test
    width: 900
    height: 400
    readonly property bool busy: driver.busy
    property int copies: 0
    property int opens: 0
    property int menus: 0

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    TestEvent { id: events }
    function find(item, wanted) {
        for (const child of item.children) {
            if (wanted(child)) return child
            const hit = find(child, wanted)
            if (hit) return hit
        }
        return null
    }
    function pill(row) { return find(row, c => c.objectName === "rowCode") }
    function subject(row) { return find(row, c => c.text === row.shownSubject && c.style !== undefined) }
    function tooltip(row) { return pill(row).data.find(c => c.item?.text !== undefined)?.item ?? null }
    function press(row, y, button) {
        const p = pill(row)
        const at = p.mapToItem(row, p.width / 2, 0)
        events.mouseClick(row, at.x, y, button ?? Qt.LeftButton, Qt.NoModifier, -1)
    }
    // The pill's fill stands inside the row and right of the sender, whole.
    function whole(row, what) {
        const p = pill(row)
        const text = p.contentItem
        check(p.width >= Math.ceil(text.implicitWidth) + 12, what + ": the code is not cut, " + p.width + " for " + text.implicitWidth)
        const meta = row.metaX()
        const end = p.mapToItem(row, p.width, 0).x
        check(end <= meta + 1, what + ": the code ends before the time, " + end + " of " + meta)
        check(p.background.height === 20, what + ": the pill is 20 px high, got " + p.background.height)
    }

    component CodeRow: ThreadRow {
        width: test.width
        from: "Codeyard Security"
        subject: "Your Codeyard sign-in code"
        snippet: "Use it to sign in"
        time: "09:41"
        unread: true
        code: "482913"
        onCodeClicked: test.copies++
        onClicked: test.opens++
        TapHandler { acceptedButtons: Qt.RightButton; onTapped: test.menus++ }
    }
    Column {
        CodeRow { id: compact }
        CodeRow { id: comfortable; density: "comfortable" }
        CodeRow { id: narrow; width: 260 }
        CodeRow { id: narrowComfortable; width: 240; density: "comfortable" }
        CodeRow { id: plain; code: "" }
        CodeRow { id: letters; code: "K7Q-2MX" }
        CodeRow { id: selecting; multiselect: true }
    }

    StepDriver {
        id: driver
        steps: [
            { what: "the rows are laid out", until: () => compact.subjectCellWidth > 0, then: () => {
                check(compact.height === Theme.rowCompact && comfortable.height === Theme.rowComfortable,
                      "a code keeps the row's height: " + compact.height + ", " + comfortable.height)
                check(!pill(plain) && plain.snippetFits, "a row without a code makes no pill and keeps its snippet")
                for (const [row, what] of [[compact, "compact"], [comfortable, "comfortable"], [narrow, "narrow"],
                                           [narrowComfortable, "narrow comfortable"], [letters, "letters"]]) whole(row, what)
                check(subject(compact).visible && !compact.snippetFits, "the subject follows the code, with no snippet")
                check(!subject(narrow).visible, "no room for a word: the subject goes")
                check(find(plain, c => c.text === "Codeyard Security").parent.width === plain.senderWidth
                      && find(compact, c => c.text === "Codeyard Security").parent.width === compact.senderWidth,
                      "with room, the sender keeps its column")
                check(compact.Accessible.name === "Unread. Codeyard Security, code 482913, Your Codeyard sign-in code", "row name: " + compact.Accessible.name)
                check(pill(compact).Accessible.name === "Copy code 482913", "pill name: " + pill(compact).Accessible.name)

                compact.subject = "482913 is your code"
                check(compact.shownSubject === "is your code", "the subject does not say the code again: " + compact.shownSubject)
                compact.subject = "482913 - Codeyard"
                check(compact.shownSubject === "Codeyard", "nor the dash after it: " + compact.shownSubject)
                compact.subject = "4829134 people"
                check(compact.shownSubject === "4829134 people", "a longer number stays")

                // Every theme: the pill's fill comes from the theme.
                for (const id of Theme.themes) {
                    Theme.current = id
                    check(Qt.colorEqual(pill(comfortable).background.color, Theme.codeFill), id + ": the fill at rest")
                }
                Theme.current = "dark"

                // The whole row's height over the pill copies; the row does not open.
                for (const row of [compact, comfortable]) {
                    const before = copies
                    press(row, row.height / 2 + (row.comfortable ? 10 : 0))
                    check(copies === before + 1 && opens === 0, "a click copies and does not open: " + copies + ", " + opens)
                }
                press(compact, 1)
                check(copies === 3 && opens === 0, "at the row's edge too")
                press(compact, 17, Qt.RightButton)
                check(menus === 1 && copies === 3, "a right-click is the row's: " + menus)
            } },
            { what: "the tooltip says Copied", until: () => test.tooltip(compact)?.opened && test.tooltip(compact).text === "Copied", then: () => {
                check(Qt.colorEqual(pill(compact).background.color, Theme.codeFillHover), "the lit fill while it says Copied")
                compact.code = "771204"
                check(!pill(compact).copied, "another code is not copied yet")
            } },
            { what: "the tooltip closes with the old code", until: () => !test.tooltip(compact).visible || test.tooltip(compact).text === "Copy code", then: () => {
                // While selecting, the click checks the row.
                press(selecting, 17)
                check(copies === 3 && opens === 1, "while selecting, a click on the code is the row's: " + copies + ", " + opens)
                // Off the pill, the row opens.
                events.mouseClick(comfortable, comfortable.width - 200, 40, Qt.LeftButton, Qt.NoModifier, -1)
                check(opens === 2 && copies === 3, "a click on the subject opens the row")
            } },
        ]
    }
}
