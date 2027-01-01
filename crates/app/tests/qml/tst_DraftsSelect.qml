import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The checks of the Drafts list, with drafts of this computer and
// of the server, wired as AppShell wires them: the checkbox, a drag over the checkboxes, Ctrl and
// Shift click, a range that grows and shrinks. A check follows its draft through a new order of
// the list and goes with it. A right click and the Menu keys ask for the row's menu.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property var view: list.listView
    property var opened: []
    property var menus: []
    width: 380
    height: 640
    function check(ok, why) { if (!ok) console.error("FAIL: " + why) }
    function local(id, updated) { return { id, account: 1, thread: 0, kind: "new", updated, to: ["Mina"], subject: "Local " + id, snippet: "" } }
    function server(id, updated) { return { id, account: 2, messageId: "m" + id + "@example.com", remote: "r" + id, updated, to: ["Lina"], subject: "Server " + id, snippet: "" } }
    // The checked drafts in the list's order, as "a 6 b 7".
    function checked() { return drafts.checkedRows().map(r => r.draftId || r.serverMessage).join(" ") }
    function shown() {
        const rows = []
        for (let i = 0; i < drafts.count; i++) if (view.itemAtIndex(i)?.checked) rows.push(drafts.get(i).draftId || drafts.get(i).serverMessage)
        return rows.join(" ")
    }
    function expect(rows, what) {
        check(checked() === rows, what + ": " + checked())
        check(shown() === rows, what + ", on screen: " + shown())
    }
    function box(i) { const r = view.itemAtIndex(i); return r.mapToItem(view, r.leftInset + 17, r.height / 2) }
    function click(i, modifiers, button) {
        const r = view.itemAtIndex(i)
        events.mouseClick(r, r.width / 2, r.height / 2, button ?? Qt.LeftButton, modifiers ?? Qt.NoModifier, -1)
    }
    function drag(from, to) {
        for (let i = 1; i <= 20; i++) events.mouseMove(view, from.x, from.y + (to.y - from.y) * i / 20, -1, Qt.LeftButton, Qt.NoModifier)
    }
    TestEvent { id: events }
    DraftListModel {
        id: drafts
        active: true
        local: [test.local("a", 60), test.local("b", 40), test.local("c", 20)]
        server: [test.server(6, 50), test.server(7, 30), test.server(8, 10)]
    }
    ListPane {
        id: list
        anchors.fill: parent
        plainRows: true
        selectable: true
        model: drafts
        selecting: drafts.checkedCount > 0
        onToggleRequested: i => drafts.toggleChecked(i)
        onRangeRequested: (from, to) => { drafts.checkRange(from, to); list.currentIndex = to }
        onCheckDragStarted: i => drafts.beginCheckDrag(i)
        onCheckDragMoved: i => drafts.checkDragTo(i)
        onRowActivated: i => test.opened = test.opened.concat([drafts.get(i).entryKey])
        onRowMenuRequested: (i, anchor, x, y, keyboard) => test.menus = test.menus.concat([drafts.get(i).entryKey + (keyboard ? " keyboard" : "")])
    }
    StepDriver {
        id: driver
        steps: [
            { what: "the six drafts", until: () => view.itemAtIndex(5) !== null, then: () => {
                const p = box(1)
                events.mouseMove(view, p.x, p.y, -1, Qt.NoButton, Qt.NoModifier)
            } },
            { what: "the row under the pointer shows its checkbox", until: () => view.itemAtIndex(1).checkVisible, then: () => {
                const p = box(1)
                events.mouseClick(view, p.x, p.y, Qt.LeftButton, Qt.NoModifier, -1)
            } },
            { what: "a click on the checkbox checks its draft", until: () => drafts.checkedCount === 1, then: () => {
                expect("6", "one server draft")
                check(test.opened.length === 0, "the click opened no draft")
                click(3, Qt.ControlModifier)
                expect("6 7", "Ctrl click adds one")
                click(1, Qt.ControlModifier)
                expect("7", "Ctrl click removes one")
                click(5, Qt.ShiftModifier)
                expect("6 b 7 c 8", "Shift click checks from the last clicked row")
                click(2, Qt.ShiftModifier)
                expect("6 b 7", "a shorter range gives rows back")
                drafts.clearChecked()
                expect("", "clear")
                const a = box(0), b = box(3), c = box(1)
                events.mouseMove(view, a.x, a.y, -1, Qt.NoButton, Qt.NoModifier)
                events.mousePress(view, a.x, a.y, Qt.LeftButton, Qt.NoModifier, -1)
                drag(a, b)
                expect("a 6 b 7", "a drag checks the rows it passes")
                drag(b, c)
                expect("a 6", "a drag back gives rows back")
                events.mouseRelease(view, c.x, c.y, Qt.LeftButton, Qt.NoModifier, -1)
                expect("a 6", "the release changes nothing")
                check(test.opened.length === 0, "no draft opened")
                // An edit moves a to the end, a sync brings a new draft, and nothing else changes.
                drafts.local = [test.local("b", 40), test.local("c", 20), test.local("a", 5)]
                drafts.server = [test.server(9, 70), test.server(6, 50), test.server(7, 30), test.server(8, 10)]
            } },
            { what: "the checks follow their drafts", until: () => drafts.count === 7 && view.itemAtIndex(6) !== null, then: () => {
                expect("6 a", "after a refresh")
                check(drafts.get(0).serverMessage === 9 && !drafts.get(0).checked, "the new draft is not checked")
                drafts.server = [test.server(9, 70), test.server(7, 30), test.server(8, 10)]
            } },
            { what: "a draft leaves", until: () => drafts.count === 6 && view.count === 6, then: () => {
                expect("a", "a draft that left is not checked")
                drafts.server = [test.server(9, 70), test.server(6, 50), test.server(7, 30), test.server(8, 10)]
            } },
            { what: "nor when it comes back", until: () => drafts.count === 7 && view.itemAtIndex(6) !== null, then: () => {
                expect("a", "only a")
                drafts.checkAll()
                expect("9 6 b 7 c 8 a", "all")
                check(drafts.selection.deck.map(d => d.subject).join() === "Server 9,Server 6,Local b", "the cards: " + JSON.stringify(drafts.selection.deck))
                check(drafts.selection.accounts.length === 2 && drafts.selection.senders.join() === "Lina,Mina", "the summary: " + JSON.stringify(drafts.selection))
                drafts.scope = 1
            } },
            { what: "another scope", until: () => drafts.count === 3 && view.itemAtIndex(2) !== null, then: () => {
                expect("b c a", "another scope keeps only its drafts")
                click(1, Qt.NoModifier, Qt.RightButton)
                check(test.menus.join() === "local/1/c", "the right click names its row: " + test.menus)
                expect("b c a", "and checks nothing")
                list.currentIndex = 0
                view.forceActiveFocus()
                events.keyClick(Qt.Key_Menu, Qt.NoModifier, -1)
                events.keyClick(Qt.Key_F10, Qt.ShiftModifier, -1)
                check(test.menus.slice(1).join() === "local/1/b keyboard,local/1/b keyboard", "the Menu keys: " + test.menus)
                drafts.clearChecked()
                // The Outbox: rows with no checks and no menu.
                list.selectable = false
                click(1, Qt.NoModifier, Qt.RightButton)
                events.keyClick(Qt.Key_Menu, Qt.NoModifier, -1)
                click(1, Qt.ControlModifier)
                check(test.menus.length === 3 && drafts.checkedCount === 0, "nothing on rows that cannot be checked")
                check(!view.itemAtIndex(1).checkVisible, "no checkbox under the pointer")
                check(test.opened.join() === "local/1/c", "a Ctrl click opens the row, as before: " + test.opened)
            } },
        ]
    }
}
