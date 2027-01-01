import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A window that hides leaves no popup in it that still fades out: an
// animator does not run in a hidden window, so the fade never ends, and the app then draws a frame
// at each refresh of the display. The compose window waits hidden for the next message, with the
// suggested people of To, a tooltip and a menu open or on their way out.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property var compose: shell.compose
    readonly property var win: compose.windowPool[0] ?? null
    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    TestEvent { id: events }
    function type(letter) { events.keyClickChar(letter, Qt.NoModifier, -1) }
    // The popups that show, or still leave, in the compose window.
    function popups() {
        const overlay = win.contentItem.children.find(c => String(c).startsWith("QQuickOverlay"))
        return overlay?.children.filter(item => item.visible).length ?? 0
    }

    Item {
        width: 1280
        height: 800
        AppShell { id: shell; anchors.fill: parent }
    }
    Item {
        id: corner
        parent: test.win?.contentItem ?? test
        Tooltip { id: tip; text: "Close"; delay: 0; visible: false }
        Menu { id: menu; MenuItem { text: "Archive" } }
        // As the compose flow does: the message that waits comes in the turn that the first one goes.
        Toast {
            id: toast
            property bool waits: false
            message: "Archived"
            onClosed: if (waits) { waits = false; show() }
        }
    }
    property int closings: 0
    Repeater {
        model: [tip, menu, toast]
        Item {
            required property var modelData
            Connections { target: modelData; function onClosed() { test.closings++ } }
        }
    }
    property var suggestions: null
    // Not the toast: Qt counts a transition as running for good when `closed` opens its popup again.
    readonly property bool moving: [tip, menu, suggestions].some(popup => popup?.enter.running || popup?.exit.running)

    // `opens`: before the window rests. `last`: in the turn that closes the window. `later`: when
    // the window is hidden. `closings`: how often a popup of this test says that it closed.
    readonly property var cases: [
        { name: "suggestions that show", opens: () => test.type("l") },
        { name: "suggestions that leave", opens: () => test.type("l"), last: () => test.type("q") },
        { name: "suggestions that one letter opens and the next closes", last: () => { test.type("l"); test.type("q") } },
        { name: "a tooltip that leaves", opens: () => tip.visible = true, last: () => tip.visible = false, closings: 1 },
        { name: "a tooltip that leaves later", opens: () => tip.visible = true, later: () => tip.visible = false, closings: 1 },
        { name: "a tooltip that comes in", last: () => tip.visible = true, later: () => tip.visible = false, closings: 1 },
        { name: "a tooltip that comes and goes at once", last: () => { tip.visible = true; tip.visible = false }, closings: 1 },
        { name: "a menu that leaves", opens: () => menu.open(), last: () => menu.close(), closings: 1 },
        { name: "a toast with one that waits", opens: () => toast.show(), last: () => { toast.waits = true; toast.close() }, later: () => {
            test.check(toast.visible && test.closings === 1, "the toast that waited shows, after " + test.closings + " closed")
            toast.close()
        }, closings: 2 }
    ]

    StepDriver {
        id: driver
        windows: compose.windowPool
        steps: [
            { what: "the first thread is open", until: () => shell.thread !== null },
            ...[].concat(...test.cases.map(c => [
                // Without a window manager, as in xvfb, no window gets the focus when the compose window hides.
                { what: c.name + ": the focus goes back", then: () => test.Window.window.requestActivate() },
                { what: c.name + ": a new message", until: () => test.Window.window.active && !compose.toast.visible, then: () => compose.newMessage() },
                { what: c.name + ": a compose window", until: () => compose.sheet.opened, then: () => events.keyClick(Qt.Key_Return, Qt.ControlModifier | Qt.ShiftModifier, -1) },
                { what: c.name + ": it opens", until: () => compose.windows.length === 1 && test.win.active && test.popups() === 0, then: () => {
                    test.closings = 0
                    test.suggestions = test.win.form.recipientEditor.resources.find(o => o.enter && o.exit) ?? null
                    test.check(test.suggestions, "the list of suggestions is found")
                    test.win.form.recipientEditor.toInput.forceActiveFocus()
                    c.opens?.()
                } },
                { what: c.name + ": it shows", until: () => test.popups() === (c.opens ? 1 : 0) && driver.waited > 200, then: () => {
                    c.last?.()
                    if (c.opens) test.check(test.popups() === 1, c.name + ": still there when the window closes")
                    test.win.closeRequested()
                } },
                { what: c.name + ": the window hides", layout: false, until: () => !test.win.visible, then: () => {
                    c.later?.()
                    compose.toast.close()
                } },
                { what: c.name + ": nothing stays", layout: false, until: () => test.popups() === 0 && !test.moving || driver.waited > 600, then: () => {
                    test.check(test.popups() === 0, c.name + ": it does not stay in the hidden window")
                    test.check(!test.moving, c.name + ": no fade goes on in the hidden window")
                    test.check(test.closings === (c.closings ?? 0), c.name + ": closed came " + test.closings + " times")
                } }
            ]))
        ]
    }
}
