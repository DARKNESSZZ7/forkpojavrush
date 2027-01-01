import QtCore
import QtQuick
import QtQuick.Shapes
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// The README film: the first run of the demo app, from the welcome page to the inbox. Add account
// gets the answers a Fastmail address gets (as in AddAccountMotion.qml), the first sync holds its
// scene, and the inbox takes the window. The out file names the folder; the frames are
// <theme>/f<NNNN>-<ms>.bmp in it, named by the time since the first frame:
//   QSG_USE_SIMPLE_ANIMATION_DRIVER=1 TMPDIR=<dir> hb capture crates/app/tests/capture/ReadmeFilm.qml <dir>/x.png 1280 800 dark
// Animations then run on the wall clock, as the frame names do; tools/readme_film.py makes the film.
// The offscreen window has no pointer: the driver draws one, glides it to each control, and clicks
// there with a real mouse event, so the controls show their hover and press.
Item {
    id: test
    property bool busy: driver.busy || pending > 0
    readonly property int timeout: 40000 // the host's time limit: the film runs about 20 s
    width: 1280
    height: 800

    readonly property var args: Qt.application.arguments.filter(a => !a.startsWith("-qmljsdebugger="))
    readonly property string theme: args[5] ?? "dark"
    readonly property string folder: args[2].replace(/[^/]*$/, "") + theme + "/"
    property int pending: 0

    TestEvent { id: events }
    Settings { id: look; location: AppInfo.settingsFile; category: "appearance" }
    Component.onCompleted: {
        look.setValue("theme", test.theme)
        look.setValue("layout", "islands")
        look.sync()
        mainLoader.active = true
    }
    Loader { id: mainLoader; active: false; sourceComponent: Main {} }
    readonly property var main: mainLoader.item
    readonly property var shell: main?.contentItem.children[0].children.find(c => c.item && c.item.compose)?.item ?? null
    // Found once, in a step: a binding that walks the item tree runs the walk again on every
    // change of a `children` it read, and the app then froze on the address page.
    property var flow: null

    function find(item, test) {
        if (!item) return null
        if (test(item)) return item
        for (const child of item.children) {
            const found = find(child, test)
            if (found) return found
        }
        return null
    }

    // ---- The answers Add account gets ----

    readonly property string address: "lina@north.example"
    function server(host, port) { return { host: host, port: port, security: "tls" } }
    function fastmail() {
        return JSON.stringify({
            address: address, duplicate: false, known: "fastmail", name: "Fastmail", source: "preset",
            from: "mx", verified: true, calendar: true, calendar_host: "caldav.fastmail.com", profile: "fastmail",
            fallback_user: null, help: { app_password: null, settings: null, plans: null },
            settings: { imap: server("imap.fastmail.com", 993), smtp: server("smtp.fastmail.com", 465), user: address, sent_copy: true }
        })
    }

    // ---- Typing ----

    // One letter at a time into the page's own value, as a field the person types in shows it.
    // TestEvent keys run a nested event loop, and this timer then fired inside its own tick.
    property string typing: ""
    property string into: ""
    Timer {
        id: keys
        interval: 55
        repeat: true
        onTriggered: {
            const typed = test.flow[test.into]
            test.flow[test.into] = test.typing.slice(0, typed.length + 1)
            if (test.flow[test.into] === test.typing) stop()
        }
    }
    function type(property, text) {
        into = property
        typing = text
        keys.start()
    }

    // ---- The pointer ----

    readonly property int glideMs: 520
    Item {
        id: pointer
        z: 1000000
        visible: false
        x: 900; y: 640
        ParallelAnimation {
            id: glide
            property real toX
            property real toY
            NumberAnimation { target: pointer; property: "x"; to: glide.toX; duration: test.glideMs; easing.type: Easing.InOutCubic }
            NumberAnimation { target: pointer; property: "y"; to: glide.toY; duration: test.glideMs; easing.type: Easing.InOutCubic }
        }
        // The press: a ring that grows and fades where the pointer clicked.
        Rectangle {
            id: ring
            x: -width / 2; y: -height / 2
            width: 36; height: 36; radius: 18
            color: "transparent"
            border.width: 2
            border.color: Theme.accent
            opacity: 0
            ParallelAnimation {
                id: pressed
                NumberAnimation { target: ring; property: "scale"; from: 0.3; to: 1.2; duration: 380; easing.type: Easing.OutCubic }
                NumberAnimation { target: ring; property: "opacity"; from: 0.9; to: 0; duration: 380; easing.type: Easing.OutCubic }
            }
        }
        // The usual arrow, white with a dark edge, its tip at the item's origin.
        Shape {
            id: arrow
            preferredRendererType: Shape.CurveRenderer
            ShapePath {
                fillColor: "white"
                strokeColor: "#1a1a1a"
                strokeWidth: 1.2
                joinStyle: ShapePath.RoundJoin
                startX: 0; startY: 0
                PathLine { x: 0; y: 18 }
                PathLine { x: 4.6; y: 13.8 }
                PathLine { x: 7.6; y: 20.4 }
                PathLine { x: 10.6; y: 19.1 }
                PathLine { x: 7.7; y: 12.6 }
                PathLine { x: 13.4; y: 12.6 }
                PathLine { x: 0; y: 0 }
            }
            transform: Scale { id: squeeze; origin.x: 0; origin.y: 0 }
        }
        SequentialAnimation {
            id: tap
            NumberAnimation { target: squeeze; properties: "xScale,yScale"; to: 0.85; duration: 70 }
            NumberAnimation { target: squeeze; properties: "xScale,yScale"; to: 1; duration: 140 }
        }
    }
    function centre(item) { return item.mapToItem(main.contentItem, item.width / 2, item.height / 2) }
    function shown(test) { return find(main.contentItem, i => i.visible && i.width > 0 && test(i)) }
    // Glides to a control, rests on it (a real move: its hover shows), then clicks it. `real`:
    // a real click; else only the pointer clicks and `act` does what the click would.
    function click(what, target, real, act) {
        let at = null
        return [
            { what: what, layout: false, then: () => {
                at = test.centre(target())
                glide.toX = at.x
                glide.toY = at.y
                glide.restart()
            } },
            { what: what + ": over it", layout: false, until: () => test.settled(test.glideMs + 40), then: () => events.mouseMove(main.contentItem, at.x, at.y, -1, Qt.NoButton, Qt.NoModifier) },
            { what: what + ": click", layout: false, until: () => test.settled(260), then: () => {
                pressed.restart()
                tap.restart()
                if (real) events.mouseClick(main.contentItem, at.x, at.y, Qt.LeftButton, Qt.NoModifier, -1)
                if (act) act()
            } },
        ]
    }

    // ---- Frames ----

    property double t0: 0
    property int n: 0
    Timer {
        id: shoot
        interval: 33
        repeat: true
        onTriggered: {
            if (test.pending > 4) return // the saves keep up before the next grab
            const name = test.folder + "f" + String(test.n++).padStart(4, "0") + "-" + String(Date.now() - test.t0).padStart(5, "0") + ".bmp"
            test.pending++
            test.main.contentItem.grabToImage(r => {
                r.saveToFile(name)
                test.pending--
            })
        }
    }

    property real since: 0
    function settled(ms) {
        if (!since) since = Date.now()
        if (Date.now() - since < ms) return false
        since = 0
        return true
    }
    // The scene's moving dashes ask for a polish on every frame: no step waits for the layout.
    function wait(what, ms, then) { return { what: what, layout: false, until: () => test.settled(ms), then: then } }

    StepDriver {
        id: driver
        windows: test.main ? [test.main] : []
        timeout: 20000
        steps: [
            { what: "the window is up", until: () => !!test.shell && test.settled(2500), then: () => {
                main.width = test.width
                main.height = test.height
                const rail = test.find(main.contentItem, i => i.moreNote !== undefined && i.profile !== undefined)
                if (rail) rail.profile = "" // the release app: no "DEV" badge
                Theme.motionScale = 0
                main.adding = true
                // The demo's inbox lies under the setup page, where a first run has none: the
                // pointer must not show its hover and tooltips through the page.
                test.shell.enabled = false
            } },
            { what: "the welcome page", until: () => {
                test.flow = test.find(main.contentItem, i => i.onboarding !== undefined && i.holdFirstSync !== undefined)
                return !!test.flow && test.settled(800)
            }, then: () => {
                flow.firstRun = true
                flow.syncWaitMax = 2600
                Theme.motionScale = 1
            } },
            { what: "the scene settles", layout: false, until: () => test.settled(600), then: () => {
                pointer.parent = main.contentItem
                pointer.visible = true
                test.t0 = Date.now()
                shoot.start()
            } },
            test.wait("on the welcome page", 900, () => {}),
            ...test.click("Other provider", () => test.shown(i => i.text === qsTr("Other provider")), true),
            test.wait("the address page", 600, () => {}),
            ...test.click("the address field", () => test.shown(i => i.placeholderText === "name@example.com"), true,
                          () => test.type("address", test.address)),
            // Looking, as Continue shows it, without the demo's own lookup (it finds nothing).
            { what: "the address is typed", layout: false, until: () => !keys.running && test.settled(250) },
            ...test.click("Continue", () => test.shown(i => i.text === qsTr("Continue")), false, () => {
                flow.busy = "finding"
                flow.lookingShown = true
                flow.lookingSince = Date.now()
            }),
            test.wait("looking", 900, () => AccountSetup.found(test.fastmail())),
            test.wait("the password page", 500, () => {}),
            ...test.click("the password field", () => test.shown(i => i.echoMode === TextInput.Password), true,
                          () => test.type("password", "abcdabcdabcdabcd")),
            { what: "the password is typed", layout: false, until: () => !keys.running && test.settled(250) },
            ...test.click("Continue with the password", () => test.shown(i => i.text === qsTr("Continue")), true,
                          () => flow.busy = "imap"),
            test.wait("checking the mail", 700, () => flow.busy = "smtp"),
            test.wait("checking the sending", 600, () => {
                flow.accountStates = [{ name: "Fastmail", state: "syncing" }]
                AccountSetup.checked(JSON.stringify({ ok: true, can_move: true, has_archive: true, settings: flow.settings() }))
            }),
            test.wait("the calendar", 400, () => {
                flow.busy = ""
                flow.calendar = { calendars: [{ name: "Personal" }, { name: "Family" }, { name: "Team" }] }
                AccountSetup.saved(JSON.stringify({ ok: true, name: "Fastmail", tone: 2 }))
            }),
            { what: "the inbox takes the window", layout: false, until: () => !main.setupShown && test.settled(1200), then: () => test.shell.enabled = true },
            ...test.click("a thread", () => test.shown(i => String(i.text ?? "").startsWith("Re: March invoice")), true),
            test.wait("the thread", 1100, () => {}),
            ...test.click("another thread", () => test.shown(i => String(i.text ?? "").startsWith("Dinner Thursday")), true),
            test.wait("the other thread", 1400, () => shoot.stop()),
            { what: "the frames are saved", layout: false, until: () => test.pending === 0 },
        ]
    }
}
