import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import Hyperbox.Ui

// One row of the Sidebar (Hyperbox UI Sidebar): a mailbox, a folder, an account, or
// a menu row. SidebarItem { icon.name: "inbox"; text: qsTr("Unified Inbox"); count: 3; current: true }
// An account row shows its mark: SidebarItem { tone: 2; text: "Work"; scope: true; depth: 1 }.
// A folder with folders inside has an arrow after its name, with its own hit area:
//     SidebarItem { text: "Clients"; branch: true; open: true; onArrowClicked: all => … }
// Behind a closed folder, or below the deepest indent, a row shows where it is before its name:
//     SidebarItem { text: "Contracts"; lead: ["Clients", "Acme"] }
T.Button {
    id: control

    // Shown when above 0, over 999 in short ("1.2k+", Format.count).
    property int count: 0
    // The count is unread threads, not new mail: its words say so.
    property bool countUnread: false
    // The Outbox has a message that was not sent: the count is `danger`.
    property bool countDanger: false
    // The mailbox on screen (aria-current="page"): fill, fg, weight 600.
    property bool current: false
    // The account you are in: fg and weight 600, no fill.
    property bool scope: false
    // A folder with unread mail (.hb-side__item--unread): the name in fg and weight 600.
    property bool unread: false
    // 0: 10 px from the left; 1: 30 px (a mailbox under its account, or the account row next to
    // its chevron); 2: 50 px (a sub-folder).
    property int depth: 0
    // An account's color: its mark takes the icon's place.
    property int tone: 0
    // An account problem in place of the count: signIn | offline | cert | failed | syncing.
    // Sign-in and certificate problems are danger, offline is warning (.hb-side__health).
    property string health: ""
    // The words of the health icon (its tooltip and screen-reader name).
    property string healthText
    property string trailingIcon
    // Keys at the end, shown on hover and focus only (.hb-sidebar__foot): Settings "Ctrl ,".
    property string kbd
    // The tooltip: the name and its key ("Work", "G 2").
    property string tip
    property string tipKbd
    // The row is as wide as the window: the tooltip has no room beside it.
    property bool tipBelow: false
    // Draws a state without input, for the gallery and the state matrix: hover | active | focus.
    property string forceState: ""
    // An arrow opens and closes the folders inside. `turn` is the arrow's way from closed (0) to
    // open (1) and `arrowOpacity` its opacity: the tree moves both.
    property bool branch: false
    property bool open: false
    property real turn: open ? 1 : 0
    property real arrowOpacity: 1
    // The panel goes away after a choice, so a click beside the arrow would lose it: its hit area
    // is touch-target wide, to the right only, up to the sign and the number.
    property bool wideArrow: false
    // The folders before the name. While a branch moves, `lead` goes over into `leadTo` by `leadMix`.
    property var lead: []
    property var leadTo: []
    property real leadMix: 0
    // A folder that holds no mail: fg-subtle.
    property bool quiet: false
    // Why a click does nothing now: the row is off, with these words in the tooltip.
    property string offReason
    // The count is a sum with the folders inside: fg-muted.
    property bool sum: false
    // What went wrong with this folder: an alert sign, the words in the tooltip.
    property string problem
    // The letters [from, to] of the name that a search found.
    property var mark: []
    // The name for a screen reader, when it says more than the text (the way to a folder).
    property string spoken: text
    // The words for the count in the screen-reader name, in place of `count`'s own.
    property string countWords
    // The rows moved under a still pointer: no hover fill until the pointer moves.
    property bool hushed: false
    // The row shows another thing now (a row of a list that is used again): nothing fades.
    property bool still: false
    property bool isMenuOpen: false
    // The name is open for a change, in a field over this row: only the icon shows.
    property bool editing: false
    // On the panel island (sidebar.md direction B): the island's surface fills, not the chrome's.
    property bool onIsland: false

    // The tooltip has the exact number when the row shows a short one.
    readonly property string exactCount: count < 1000 || health !== "" ? ""
        : (countDanger ? qsTr("%1 waiting") : countUnread ? qsTr("%1 unread") : qsTr("%1 new")).arg(Format.exactCount(count))
    // A click on the arrow; with Alt (`all`), everything inside too.
    signal arrowClicked(bool all)
    // Alt was down at the last press: a button's own signals have no modifiers.
    readonly property alias altPressed: press.alt
    readonly property bool nameCut: name.implicitWidth - name.width >= 1

    readonly property bool showHover: hovered && !hushed && !editing && offReason === "" || isMenuOpen || forceState === "hover"
    readonly property bool showActive: down && offReason === "" || forceState === "active"
    readonly property bool strong: current || scope
    readonly property color foreground: offReason !== "" ? Theme.fgDisabled : strong || showHover ? Theme.fg : quiet ? Theme.fgSubtle : Theme.fgMuted

    implicitWidth: Math.round(Math.max(implicitBackgroundWidth + leftInset + rightInset, implicitContentWidth + leftPadding + rightPadding))
    implicitHeight: Math.round(Math.max(implicitBackgroundHeight + topInset + bottomInset, implicitContentHeight + topPadding + bottomPadding))
    // .hb-folders__item: height 30, padding 0 10px, gap 10px; .hb-side__item--d1/d2: 30/50 px.
    leftPadding: [10, 30, 50][Math.min(depth, 2)]
    rightPadding: 10
    topPadding: 0
    bottomPadding: 0
    spacing: 10
    hoverEnabled: true
    focusPolicy: Qt.TabFocus
    icon.name: "folder"
    Accessible.role: Accessible.Button
    Accessible.name: spoken + (countWords !== "" ? ", " + countWords : count > 0 ? ", " + (countDanger ? qsTr("%n waiting", "", count)
            : countUnread ? qsTr("%n unread", "", count) : qsTr("%n new", "", count)) : "")
        + (health !== "" ? ", " + healthText : "") + (problem !== "" ? ", " + problem : "") + (current ? ", " + qsTr("current") : "")
    Accessible.description: offReason !== "" ? offReason : tipKbd

    // This handler sees the press before the button and keeps its modifiers.
    PointHandler {
        id: press
        property bool alt: false
        onActiveChanged: if (active) alt = (point.modifiers & Qt.AltModifier) !== 0
    }

    contentItem: RowLayout {
        spacing: control.spacing
        // .hb-side__mark: 15 px wide, the mark centered.
        Item {
            implicitWidth: 15
            implicitHeight: 15
            Icon {
                visible: control.tone === 0
                anchors.centerIn: parent
                name: control.icon.name
                size: 15
                color: control.foreground
            }
            AccountMark {
                visible: control.tone > 0
                anchors.centerIn: parent
                tone: Math.max(1, control.tone)
            }
        }
        // The way to the folder and its name. The way gets short before the name does.
        Item {
            id: words
            opacity: control.editing ? 0 : 1
            readonly property real leadWidth: before.item?.wanted ?? 0
            Layout.fillWidth: true
            // The name keeps the width of its bold form when an arrow follows it, so the arrow
            // stays under the pointer when a click changes the weight.
            Layout.maximumWidth: control.branch ? leadWidth + Math.ceil(boldName.advanceWidth) : Number.POSITIVE_INFINITY
            implicitWidth: leadWidth + Math.ceil(name.implicitWidth)
            implicitHeight: name.implicitHeight
            Loader {
                id: before
                // Few rows have one: made for the first, then kept.
                property bool needed: control.lead.length > 0 || control.leadTo.length > 0
                active: false
                onNeededChanged: if (needed) active = true
                Component.onCompleted: if (needed) active = true
                visible: needed
                width: item?.implicitWidth ?? 0
                sourceComponent: SidebarLead {
                    from: control.lead
                    to: control.leadTo
                    mix: control.leadMix
                    room: words.width - Math.ceil(name.implicitWidth)
                }
            }
            Label {
                id: name
                anchors { left: before.right; right: parent.right }
                style: Theme.text.control
                font.weight: control.strong || control.unread ? 600 : 400
                color: control.unread ? Theme.fg : control.foreground
                elide: Text.ElideRight
                text: control.text
                LabelMark { label: name; range: control.mark }
            }
            TextMetrics {
                id: boldName
                font.family: name.font.family
                font.pixelSize: name.font.pixelSize
                font.letterSpacing: name.font.letterSpacing
                font.weight: 600
                text: control.branch ? control.text : ""
            }
        }
        Loader {
            id: arrow
            property bool needed: control.branch
            active: false
            onNeededChanged: if (needed) active = true
            Component.onCompleted: if (needed) active = true
            visible: needed
            opacity: control.editing ? 0 : 1
            Layout.leftMargin: -6
            Layout.preferredWidth: 12
            Layout.preferredHeight: 30
            sourceComponent: Item {
                Icon {
                    anchors.centerIn: parent
                    name: "chevron-right"
                    size: 12
                    stroke: 2
                    rotation: 90 * control.turn
                    opacity: control.arrowOpacity
                    color: hit.hovered && !control.hushed ? Theme.fg : control.showHover || control.visualFocus ? Theme.fgMuted : Theme.fgSubtle
                    z: 1
                }
                // The fill of the arrow alone: 20 px, centered on it.
                Rectangle {
                    anchors.centerIn: parent
                    width: 20
                    height: 20
                    radius: Theme.radiusSm
                    color: hit.down ? Theme.lineStrong : hit.hovered && !control.hushed ? Theme.surfacePressed : "transparent"
                    StateFade on color { instant: () => hit.hovered || hit.down }
                }
                T.AbstractButton {
                    id: hit
                    objectName: "sidebarArrow"
                    // From 2 px after the name (6 px before the arrow), as high as the row. The
                    // wide one ends where the sign or the number starts.
                    readonly property real start: 6
                    readonly property real free: parent.width + control.spacing + spare.width + start
                    anchors { left: parent.left; leftMargin: -start; top: parent.top; bottom: parent.bottom }
                    width: control.wideArrow ? Math.max(24, Math.min(Theme.touchTarget, free)) : 24
                    enabled: control.branch
                    hoverEnabled: true
                    focusPolicy: Qt.NoFocus
                    Accessible.ignored: true
                    property bool all: false
                    PointHandler {
                        onActiveChanged: if (active) hit.all = (point.modifiers & Qt.AltModifier) !== 0
                    }
                    onClicked: control.arrowClicked(all)
                }
            }
        }
        // The room after the arrow.
        Item {
            id: spare
            visible: control.branch
            Layout.fillWidth: true
            Layout.leftMargin: -control.spacing
        }
        Icon {
            visible: control.problem !== "" && !control.editing
            name: "alert"
            size: 14
            color: Theme.fgMuted
        }
        // .hb-folders__count: 400 12px/16px, tabular, fg-subtle; danger for a failed Outbox.
        RollingNumber {
            visible: control.count > 0 && control.health === "" && !control.editing
            style: Theme.text.caption
            color: control.countDanger ? Theme.danger : control.sum || control.showHover && control.branch ? Theme.fgMuted : Theme.fgSubtle
            value: control.count
            rolls: false
            still: control.still
        }
        // .hb-side__health: a 14 px icon.
        Icon {
            visible: control.health !== "" && control.health !== "syncing"
            name: control.health === "offline" ? "wifi-off" : control.health === "cert" ? "shield-off" : "alert"
            size: 14
            color: control.health === "offline" ? Theme.warning : control.health === "signIn" || control.health === "cert" ? Theme.danger : Theme.fgMuted
        }
        // First sync: a quiet spinner after delay-spinner.
        Spinner {
            id: spinner
            visible: control.health === "syncing" && shown
            property bool shown: false
            size: 12
            decorative: true
            // Not from the timer's `running`: it is false also after the delay.
            Connections {
                target: control
                function onHealthChanged() { spinner.shown = false }
            }
            Timer {
                running: control.health === "syncing"
                interval: Theme.timing.delaySpinner
                onTriggered: spinner.shown = true
            }
        }
        Icon {
            visible: control.trailingIcon !== ""
            name: control.trailingIcon
            size: 12
            color: control.foreground
        }
        Kbd {
            visible: control.kbd !== ""
            opacity: control.showHover || control.visualFocus ? 1 : 0
            keys: control.kbd
        }
    }

    // Pressed over current over hover, as the CSS rules are ordered. Instant in, faded out (S6).
    background: Rectangle {
        implicitHeight: 30
        radius: Theme.radiusMd
        color: control.showActive ? (control.onIsland ? Theme.surfacePressed : Theme.navPressed)
            : control.current ? (control.onIsland ? Theme.surfaceSelected : Theme.navSelected)
            : control.showHover ? (control.onIsland ? Theme.surfaceHover : Theme.navHover) : "transparent"
        StateFade on color { instant: () => control.showHover || control.showActive || control.current || control.still }
        FocusRing {
            visible: control.visualFocus || control.forceState === "focus"
            radius: Theme.radiusMd
        }
    }

    Tooltip {
        // The sidebar is at the window edge: open to the right, centered on the row.
        x: control.tipBelow ? 0 : control.width + Theme.space2
        y: control.tipBelow ? control.height + Theme.space1 : Math.round((control.height - height) / 2)
        visible: (control.tip !== "" || control.exactCount !== "" || control.problem !== "" || control.offReason !== "") && (control.hovered || control.visualFocus) && !control.editing
        text: control.offReason !== "" ? control.offReason : control.problem !== "" ? control.problem : [control.tip || control.text, control.health !== "" ? control.healthText : control.exactCount].filter(part => part !== "").join(" · ")
        kbd: control.offReason !== "" ? "" : control.tipKbd
    }
}
