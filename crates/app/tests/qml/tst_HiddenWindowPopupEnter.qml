import QtQuick
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A popup that comes in as its window hides, or that opens in a
// hidden window, is there at once: an animator does not run in a hidden window, so its enter would
// never end, and each window that shows then draws a frame at every refresh of the display. The
// popup shows in full when its window comes back. One window here did not show yet, as the main
// window after a start in the background.
Item {
    id: test
    readonly property bool busy: driver.busy
    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }

    component Host: Window {
        width: 600
        height: 400
        readonly property alias tip: tip
        readonly property alias menu: menu
        readonly property alias toast: toast
        Item {
            id: corner
            anchors.centerIn: parent
            Tooltip { id: tip; parent: corner; text: "Close"; delay: 0; visible: false }
            Menu { id: menu; MenuItem { text: "Archive" } }
            Toast { id: toast; message: "Archived" }
        }
    }
    Host { id: shownBefore }
    Host { id: neverShown }

    function animators(list) {
        return [].concat(...Array.from(list).map(a => a.animations ? animators(a.animations) : a.target ? [a] : []))
    }
    // What the enter of `popup` moves and that is not where it ends.
    function away(popup) {
        return animators(popup.enter.animations).filter(a => {
            const property = String(a).match(/QQuick(\w+)Animator/)[1].toLowerCase()
            return Math.abs(a.target[property] - a.to) > 0.001
        }).map(a => String(a).split("(")[0])
    }
    function settled(popup, when) {
        check(popup.visible, when + ": it is open")
        check(!popup.enter.running, when + ": no motion goes on")
        check(animators(popup.enter.animations).length > 0 && away(popup).length === 0, when + ": it shows in full, not " + away(popup))
    }

    readonly property var popups: [["tip", p => p.visible = true, p => p.visible = false], ["menu", p => p.open(), p => p.close()], ["toast", p => p.show(), p => p.close()]]
    function hides(name, open, close) {
        const popup = shownBefore[name]
        return [
            { what: name + ": the window shows", then: () => shownBefore.show() },
            { what: name + ": it is there", layout: false, until: () => shownBefore.active || driver.waited > 500, then: () => {
                open(popup)
                shownBefore.hide()
            } },
            { what: name + " as the window hides", layout: false, until: () => !popup.enter.running || driver.waited > 600, then: () => {
                settled(popup, name + " that came in as the window hid")
                close(popup)
            } },
            { what: name + ": it closes", layout: false, until: () => !popup.visible && !popup.exit.running || driver.waited > 600, then: () => {
                check(!popup.visible && !popup.exit.running, name + ": it leaves the hidden window")
            } },
        ]
    }
    function opens(host, name, open, close, when) {
        const popup = host[name]
        return [
            { what: name + " " + when, layout: false, then: () => open(popup) },
            { what: name + " " + when + ": it is there", layout: false, until: () => !popup.enter.running && driver.waited > 50 || driver.waited > 600, then: () => {
                settled(popup, name + " " + when)
                host.show()
            } },
            { what: name + " " + when + ": the window comes back", layout: false, until: () => driver.waited > 300, then: () => {
                settled(popup, name + " " + when + ", with the window back")
                close(popup)
            } },
            { what: name + " " + when + ": it closes", layout: false, until: () => !popup.visible && !popup.exit.running, then: () => host.hide() },
        ]
    }

    StepDriver {
        id: driver
        steps: [].concat(
            ...test.popups.map(p => test.hides(...p)),
            ...test.popups.map(p => test.opens(shownBefore, ...p, "in a hidden window")),
            test.opens(neverShown, ...test.popups[0], "in a window that did not show yet"))
    }
}
