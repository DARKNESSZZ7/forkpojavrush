import QtQuick
import QtQuick.Layouts
import Hyperbox.Ui

// One account's group in the calendar panel (Calendars): a quiet head
// and, while open, the account's rows under it (artboard "Account groups" on the Sidebar page,
// sidebar.md S11). Put the groups one after another in a ColumnLayout and chain them, so a group
// that opens or closes moves the groups below it:
//     Repeater { id: groups; model: accounts
//         delegate: SidebarGroup { required property int index
//             previous: index > 0 ? groups.itemAt(index - 1) : null
//             text: modelData.name; tone: modelData.tone; open: …; sourceComponent: … } }
//
// The head is a SidebarGroupHead. The mail panel's groups are a part of its folder tree
// (SidebarTree), which moves them itself.
//
// Motion (the message stack's fold, Disclosure): one eased value, `progress`, opens the group over
// duration-slow and closes it over duration-base, both ease-standard. It drives the clip over the
// rows, the chevron, the groups below (a Translate, `lift`) and a keyboard scroll. The layout
// changes once: an open takes the full height at its start, a close gives it back at its end. The
// rows fade as one block (in duration-base ease-enter, out duration-exit ease-exit). A new toggle
// turns every part from the value on the screen. Reduced motion: nothing moves, the fades run over
// duration-exit (Theme.fade).
ColumnLayout {
    id: root

    property string text
    property int tone: 1
    // The account's icon (path data) and first letter (AccountMark).
    property string iconPath
    property string letter
    property url avatar
    property bool open: false
    property bool animate: true
    // A number shown while closed.
    property int count: 0
    // [{ color, on }], one per calendar, shown while closed: filled when shown.
    property var swatches: []
    property bool onIsland: false
    property string tip
    property Component sourceComponent
    // The group above this one, or null: its motion moves this group.
    property Item previous: null
    // The panel's scroll: a keyboard open scrolls it until the rows show.
    property Flickable flickable: null

    // A click or Enter or Space: the group opens or closes; with Alt, every group (`all`).
    signal toggled(bool open, bool all)

    readonly property alias head: head
    readonly property alias item: content.item
    readonly property alias progress: motion.progress
    readonly property bool moving: glide.running || fade.running
    // How far this group's drawn edge is above its place in the layout, and how far the groups
    // below must move up.
    readonly property real gap: motion.held ? motion.full * (1 - motion.progress) : 0
    readonly property real lift: previous ? previous.lift + previous.gap : 0

    Layout.fillWidth: true
    spacing: 1
    transform: Translate { y: -root.lift }

    QtObject {
        id: motion
        property bool ready: false
        // The layout holds the rows' height: open, or closing.
        property bool held: false
        // 0 closed … 1 open, eased: the clip, the chevron, the groups below and the scroll.
        property real progress: 0
        property real fadeStartedAt: 0
        // A keyboard open scrolls from here by `scrollBy`, with the progress.
        property real scrollFrom: 0
        property real scrollBy: 0
        readonly property real full: content.item ? content.item.implicitHeight + 8 : 0
        readonly property bool smooth: root.animate && root.visible
        onProgressChanged: if (scrollBy !== 0 && root.flickable) root.flickable.contentY = scrollFrom + scrollBy * progress
    }

    // The rows' opacity on the screen (the fade runs on the render thread).
    function rowsOpacity() {
        if (!fade.running) return motion.held ? content.opacity : 0
        return Motion.value(fade.from, fade.to, fade.easing.bezierCurve, motion.fadeStartedAt, fade.duration)
    }
    function update(keyboard) {
        const target = open ? 1 : 0
        const opacity = rowsOpacity()
        glide.stop()
        fade.stop()
        motion.scrollBy = 0
        if (!motion.ready || !motion.smooth) {
            motion.held = open
            motion.progress = target
            content.opacity = 1
            return
        }
        motion.held = true
        if (open && keyboard) Qt.callLater(scrollToRows)
        const scale = Theme.motionScale
        glide.from = motion.progress
        glide.to = target
        glide.duration = Math.round((open ? Theme.duration.slow : Theme.duration.base) * scale * Math.abs(target - motion.progress))
        fade.from = opacity
        fade.to = target
        fade.duration = Math.max(1, Math.round(Theme.fade(open ? Theme.duration.base : Theme.duration.exit) * Math.abs(target - opacity)))
        fade.easing.bezierCurve = open ? Theme.easing.enter : Theme.easing.exit
        content.opacity = opacity
        motion.fadeStartedAt = Date.now()
        if (glide.duration > 0) glide.start()
        else motion.progress = target
        fade.start()
        if (!open && !glide.running) settle()
    }
    function settle() {
        if (!open && motion.progress === 0 && !fade.running) motion.held = false
    }
    // Until the rows (or the head, at the top) are in view, with the same eased value.
    function scrollToRows() {
        const f = flickable
        if (!f || !open) return
        const top = head.mapToItem(f.contentItem, 0, 0).y + root.lift
        const need = Math.min(top + head.height + motion.full - (f.contentY + f.height), top - f.contentY)
        if (need <= 0) return
        if (!glide.running) { f.contentY += need; return }
        motion.scrollFrom = f.contentY - need * motion.progress
        motion.scrollBy = need
    }

    onOpenChanged: update(head.keyboard)
    Component.onCompleted: {
        motion.held = open
        motion.progress = open ? 1 : 0
        motion.ready = true
    }

    NumberAnimation {
        id: glide
        target: motion
        property: "progress"
        easing.type: Easing.BezierSpline
        easing.bezierCurve: Theme.easing.standard
        onFinished: { motion.scrollBy = 0; root.settle() }
    }
    OpacityAnimator {
        id: fade
        target: content
        easing.type: Easing.BezierSpline
        onFinished: root.settle()
    }

    SidebarGroupHead {
        id: head
        Layout.fillWidth: true
        text: root.text
        tone: root.tone
        iconPath: root.iconPath
        letter: root.letter
        avatar: root.avatar
        open: root.open
        turn: root.progress
        count: root.count
        swatches: root.swatches
        onIsland: root.onIsland
        tip: root.tip
        onSwitched: (open, all) => root.toggled(open, all)
    }

    // The rows: the layout holds their height while open or closing; the clip shows the part
    // that the progress has reached.
    Item {
        Layout.fillWidth: true
        Layout.topMargin: -1
        Layout.preferredHeight: motion.held ? motion.full : 0
        implicitHeight: Layout.preferredHeight
        visible: motion.held
        Item {
            width: parent.width
            height: motion.full * motion.progress
            clip: motion.progress < 1
            Loader {
                id: content
                y: 2
                width: parent.width
                active: root.open || motion.held
                sourceComponent: root.sourceComponent
            }
        }
    }
}
