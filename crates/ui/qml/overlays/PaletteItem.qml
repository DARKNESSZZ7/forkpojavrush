import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import Hyperbox.Ui

// One result of the CommandPalette: an action, a folder (the account's dot), a person (their
// avatar) or a thread. The part of the label that matches `query` is marked. `current` (the folder a
// thread is in, in the Move picker) shows a check; such an item is disabled, as one that is `off`.
// The palette makes these from its groups; the keyboard focus stays in the palette's input.
T.ItemDelegate {
    id: control

    property string hint
    // A folder's path in place of the label, with the `marks` of FolderPath.
    property var path: []
    property var marks: []
    // At the end of the item: why it cannot be picked. `tip` says it in a sentence.
    property string side
    property string tip
    // An icon name, shown when the item has no account and is not a person.
    property string iconName: "command"
    // An account tone 1 … 4: a folder of that account.
    property int account: 0
    property bool person: false
    property string kbd
    property bool current: false
    property bool off: false
    property string query
    // The label has words of the app around the name ("Create “Acme”"): no part of it is marked.
    property bool unmarked: false
    // The choice was made and its work runs: a spinner takes the place of the icon.
    property bool busy: false
    // The palette's active item: the raised selected fill and the accent bar.
    property bool active: false
    // Draws a state without input, for the gallery: hover | pressed.
    property string forceState: ""

    // The path does not show whole.
    readonly property bool cut: folder.visible && folder.cut

    readonly property bool showHover: enabled && (hovered || forceState === "hover")
    readonly property bool showPressed: enabled && (down || forceState === "pressed")

    // The label split around the matches of `query`, ignoring case: [{ text, match }].
    function parts(label, query) {
        if (query === "")
            return [{ text: label, match: false }]
        const escaped = query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
        return label.split(new RegExp("(" + escaped + ")", "i")).map((text, i) => ({ text: text, match: i % 2 === 1 }))
            .filter(part => part.text !== "")
    }

    implicitWidth: Math.round(Math.max(implicitBackgroundWidth + leftInset + rightInset, implicitContentWidth + leftPadding + rightPadding))
    implicitHeight: Math.round(Math.max(implicitBackgroundHeight + topInset + bottomInset, implicitContentHeight + topPadding + bottomPadding))
    // .hb-palette__item: height 34px, padding 0 8px 0 12px, gap 10px.
    leftPadding: 12
    rightPadding: 8
    topPadding: 0
    bottomPadding: 0
    spacing: 10
    hoverEnabled: true
    focusPolicy: Qt.NoFocus
    enabled: !current && !off
    Accessible.role: Accessible.ListItem
    Accessible.name: [path.length > 0 ? path.join(" › ") : text, hint, side].filter(part => part !== "").join(", ")
    Accessible.description: tip || KeyLabel.text(kbd)
    Accessible.selected: active

    contentItem: RowLayout {
        spacing: control.spacing

        // .hb-palette__mark: a 16 px column, its mark centered; 0.6 opacity when disabled.
        Item {
            implicitWidth: 16
            implicitHeight: 18
            opacity: control.enabled ? 1 : 0.6
            AccountMark {
                visible: control.account > 0
                anchors.centerIn: parent
                tone: control.account
            }
            Avatar {
                visible: control.account === 0 && control.person
                anchors.centerIn: parent
                size: 18
                name: control.text
                // .hb-pop sets --surface-pressed to surface-raised-selected.
                color: Theme.surfaceRaisedSelected
            }
            Spinner {
                visible: control.busy
                anchors.centerIn: parent
                size: 12
                decorative: true
            }
            Icon {
                visible: !(control.busy && Theme.motionScale > 0) && control.account === 0 && !control.person
                anchors.centerIn: parent
                name: control.iconName
                size: 15
            }
        }

        FolderPath {
            id: folder
            visible: control.path.length > 0
            Layout.fillWidth: true
            parts: control.path
            marks: control.marks
            color: control.enabled ? Theme.fg : Theme.fgMuted
            quietColor: control.enabled ? Theme.fgSubtle : Theme.fgMuted
        }
        // .hb-palette__label: one line, cut at the end; the hint follows 8 px after the label.
        Item {
            visible: control.path.length === 0
            Layout.fillWidth: true
            implicitWidth: labelRow.implicitWidth
            implicitHeight: labelRow.implicitHeight
            clip: labelRow.implicitWidth > width

            Row {
                id: labelRow
                anchors.verticalCenter: parent.verticalCenter

                Repeater {
                    model: control.parts(control.text, control.unmarked ? "" : control.query)
                    // mark.hb-mark: the highlight fill, radius 2px, padding 0 1px. A disabled item
                    // shows no mark.
                    delegate: T.Control {
                        id: part
                        required property var modelData
                        readonly property bool marked: modelData.match && control.enabled
                        anchors.verticalCenter: parent ? parent.verticalCenter : undefined
                        implicitWidth: implicitContentWidth + leftPadding + rightPadding
                        implicitHeight: implicitContentHeight
                        leftPadding: marked ? 1 : 0
                        rightPadding: marked ? 1 : 0
                        background: Rectangle {
                            visible: part.marked
                            radius: 2
                            color: Theme.highlight
                        }
                        contentItem: Label {
                            style: Theme.text.control
                            color: control.enabled ? Theme.fg : Theme.fgSubtle
                            text: part.modelData.text
                        }
                    }
                }
                Label {
                    visible: control.hint !== ""
                    anchors.verticalCenter: parent.verticalCenter
                    leftPadding: 8
                    style: Theme.text.control
                    color: Theme.fgSubtle
                    text: control.hint
                }
            }
        }

        Label {
            visible: control.side !== ""
            style: Theme.text.control
            color: Theme.fgSubtle
            text: control.side
        }
        Icon {
            visible: control.current
            name: "check"
            size: 15
            color: Theme.fgSubtle
        }
        Kbd {
            visible: !control.current && control.kbd !== ""
            keys: control.kbd
            keyColor: Theme.surfaceRaisedHover
        }
    }

    background: Rectangle {
        implicitHeight: 34
        radius: Theme.radiusMd
        color: control.active || control.showPressed ? Theme.surfaceRaisedSelected
             : control.showHover ? Theme.surfaceRaisedHover : "transparent"

        // .hb-palette__item--active::before: a straight 2 px accent bar, 9 px from the top and bottom.
        Rectangle {
            visible: control.active
            anchors { left: parent.left; top: parent.top; bottom: parent.bottom; topMargin: 9; bottomMargin: 9 }
            width: 2
            radius: 1
            color: Theme.accentSolid
        }
    }
}
