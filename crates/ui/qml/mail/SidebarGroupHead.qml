import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import Hyperbox.Ui

// The head of one account's group in a side panel (artboard "Account groups" on the Sidebar page,
// sidebar.md S11): the account's mark, its name, a chevron next to the name; closed, the unread
// total of its folders (`count`, the name in 600) or its calendars' colors (`swatches`).
//     SidebarGroupHead { text: "Work"; tone: 2; open: true; onSwitched: (open, all) => … }
T.AbstractButton {
    id: head

    property int tone: 1
    // The account's icon (path data) and first letter (AccountMark).
    property string iconPath
    property string letter
    property url avatar
    property bool open: false
    // The chevron's way from closed (0) to open (1).
    property real turn: open ? 1 : 0
    // Mail: the unread mail in the folders under the head, shown while closed.
    property int count: 0
    // There is unread mail in the folders under the head: the name in fg and weight 600 while closed.
    property bool strong: count > 0
    // Calendar: [{ color, on }], one per calendar, shown while closed: filled when shown.
    property var swatches: []
    property bool onIsland: false
    property string tip
    // The letters [from, to] of the name that a search found.
    property var mark: []
    // The rows moved under a still pointer: no hover fill until the pointer moves.
    property bool hushed: false
    // The tree around it has the keys that open and close.
    property bool inTree: false
    // Mail: the hidden folders of the account, and whether they show.
    property int hiddenFolders: 0
    property bool hiddenOpen: false
    // Mail: the account takes a new folder, and why not now ("" when it does).
    property bool creates: false
    property string createOff
    readonly property bool menuOpen: menu.item?.visible ?? false

    // A click or Enter or Space: the group opens or closes; with Alt, every group (`all`).
    signal switched(bool open, bool all)
    signal hiddenSwitched(bool open)
    signal createRequested()

    // The last toggle came from a key: an open then scrolls the panel.
    property bool keyboard: false
    // Alt was down at the press: the click does every group.
    property bool all: false
    readonly property bool showHover: hovered && !hushed || menuOpen

    function toggle(all) {
        switched(!open, all)
    }

    implicitHeight: 28
    leftPadding: 10
    rightPadding: 10
    spacing: 10
    hoverEnabled: true
    focusPolicy: Qt.TabFocus
    Accessible.role: Accessible.Button
    Accessible.name: text + (head.count > 0 && !head.open ? ", " + qsTr("%n unread", "", head.count) : "")
    Accessible.checkable: true
    Accessible.checked: head.open
    onPressed: {
        keyboard = false
        all = (pointer.point.modifiers & Qt.AltModifier) !== 0
    }
    onClicked: toggle(all)
    // A button's press has no modifiers; this handler sees the press first and keeps them.
    PointHandler { id: pointer }
    TapHandler {
        acceptedButtons: Qt.RightButton
        onTapped: eventPoint => {
            menu.active = true
            menu.item.popup(head, eventPoint.position.x, eventPoint.position.y)
        }
    }
    // Made on the first right click or Menu key.
    Loader {
        id: menu
        active: false
        sourceComponent: Menu {
            id: card
            widest: 320
            // The dialog of a new folder opens when the focus is back on the head.
            property bool creating: false
            onClosed: {
                const create = creating
                creating = false
                head.forceActiveFocus()
                if (create) head.createRequested()
            }
            MenuItem {
                visible: head.creates
                height: visible ? implicitHeight : 0
                text: qsTr("New folder…")
                icon.name: "folder-plus"
                kbd: Keymap.hint("folders.create")
                enabled: head.createOff === ""
                reason: head.createOff
                onTriggered: card.creating = true
            }
            MenuSeparator { visible: head.creates; height: visible ? implicitHeight : 0 }
            MenuItem {
                visible: head.hiddenFolders > 0
                height: visible ? implicitHeight : 0
                text: qsTr("Show hidden folders")
                icon.name: "eye"
                checkable: true
                checked: head.hiddenOpen
                onTriggered: head.hiddenSwitched(!head.hiddenOpen)
            }
            MenuSeparator { visible: head.hiddenFolders > 0; height: visible ? implicitHeight : 0 }
            MenuItem { text: qsTr("Open all groups"); icon.name: "chevron-down"; onTriggered: head.switched(true, true) }
            MenuItem { text: qsTr("Close all groups"); icon.name: "chevron-right"; onTriggered: head.switched(false, true) }
        }
    }
    Keys.onPressed: event => {
        const key = event.key
        if (key === Qt.Key_Menu || key === Qt.Key_F10 && event.modifiers & Qt.ShiftModifier) {
            menu.active = true
            menu.item.popupFromKeyboard(head)
            event.accepted = true
            return
        }
        if (inTree) return
        if (key === Qt.Key_Left && head.open || key === Qt.Key_Right && !head.open
                || key === Qt.Key_Return || key === Qt.Key_Enter || key === Qt.Key_Space) {
            keyboard = true
            toggle((event.modifiers & Qt.AltModifier) !== 0)
            event.accepted = true
        }
    }

    contentItem: RowLayout {
        spacing: head.spacing
        // .gh__mark: 15 px wide, the account's icon or letter centered.
        Item {
            implicitWidth: 15
            implicitHeight: 15
            AccountMark {
                anchors.centerIn: parent
                tone: head.tone
                glyph: head.iconPath !== "" || head.letter !== ""
                iconPath: head.iconPath
                letter: head.letter
                avatar: head.avatar
            }
        }
        // The name takes its own width (cut when the row is short); the chevron follows it.
        Label {
            id: name
            onTruncatedChanged: Qt.callLater(colors.fit)
            Layout.fillWidth: true
            // Whole pixels: the layout rounds a 32.2 px name down, and the name was cut.
            Layout.maximumWidth: Math.ceil(implicitWidth)
            Layout.minimumWidth: 0
            style: Theme.text.label
            font.weight: head.strong && !head.open ? 600 : 500
            color: head.showHover || head.down || head.strong && !head.open ? Theme.fg : Theme.fgMuted
            elide: Text.ElideRight
            text: head.text
            LabelMark { label: name; range: head.mark }
        }
        Icon {
            Layout.leftMargin: -6
            name: "chevron-right"
            size: 12
            stroke: 2
            rotation: 90 * head.turn
            color: head.showHover || head.visualFocus ? Theme.fgMuted : Theme.fgSubtle
        }
        Item {
            id: spare
            Layout.fillWidth: true
            onWidthChanged: Qt.callLater(colors.fit)
        }
        // .gh__end: the count or the colors, gone while open.
        RowLayout {
            // A nested layout fills by default: this one keeps its own width.
            Layout.fillWidth: false
            spacing: 5
            opacity: head.open ? 0 : 1
            // Out over duration-fast, back over duration-base: from the target, which Qt sets
            // before the animation starts (a binding on `open` could update after it).
            Behavior on opacity {
                id: endFade
                OpacityAnimator {
                    duration: Theme.fade(endFade.targetValue === 0 ? Theme.duration.fast : Theme.duration.base)
                    easing.type: Easing.BezierSpline
                    easing.bezierCurve: endFade.targetValue === 0 ? Theme.easing.exit : Theme.easing.enter
                }
            }
            RollingNumber {
                visible: head.count > 0
                style: Theme.text.caption
                color: Theme.fgMuted
                value: head.count
            }
            // Five colors at most (three when the name is cut), then "+N".
            Row {
                id: colors
                // Changes in steps, never bound to `truncated`: fewer colors widen the name,
                // and a binding then showed five again, cut the name, and looped in the
                // layout's polish (the app froze). Five again only when the two colors (2 ×
                // 7 px and their 3 px gaps) fit in the free space.
                property int most: 5
                function fit() {
                    if (most === 5 && name.truncated) most = 3
                    else if (most === 3 && !name.truncated && spare.width >= 20) most = 5
                }
                visible: head.swatches.length > 0
                spacing: 3
                Repeater {
                    model: head.swatches.slice(0, colors.most)
                    Rectangle {
                        required property var modelData
                        anchors.verticalCenter: parent.verticalCenter
                        width: 7
                        height: 7
                        radius: 2
                        color: modelData.on ? modelData.color : "transparent"
                        border.width: modelData.on ? 0 : 1.5
                        border.color: modelData.color
                    }
                }
            }
            Label {
                visible: head.swatches.length > colors.most
                style: Theme.text.caption
                font.features: { "tnum": 1 }
                color: Theme.fgSubtle
                text: "+" + (head.swatches.length - colors.most)
            }
        }
    }

    background: Rectangle {
        radius: Theme.radiusMd
        color: head.down ? (head.onIsland ? Theme.surfacePressed : Theme.navPressed)
            : head.showHover ? (head.onIsland ? Theme.surfaceHover : Theme.navHover) : "transparent"
        StateFade on color { instant: () => head.showHover || head.down }
        FocusRing { visible: head.visualFocus; radius: Theme.radiusMd }
    }

    Tooltip {
        // The exact number when the head shows a short one.
        readonly property string exactCount: head.count < 1000 || head.open ? "" : qsTr("%1 unread").arg(Format.exactCount(head.count))
        x: head.width + Theme.space2
        y: Math.round((head.height - height) / 2)
        visible: head.hovered && (head.tip !== "" || name.truncated || exactCount !== "")
        text: (head.tip !== "" ? head.tip : head.text) + (exactCount !== "" ? " · " + exactCount : "")
    }
}
