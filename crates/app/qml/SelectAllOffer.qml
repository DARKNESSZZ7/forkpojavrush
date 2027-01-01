import QtQuick
import QtQuick.Layouts
import Hyperbox.Ui

// Over the list while every loaded row is checked: how many they are, and the link that selects the
// whole folder; then the whole folder and "Clear selection" (.hb-selall, board Selection, states all,
// allOffer and allInbox).
Rectangle {
    id: root

    property string text
    // "": no link.
    property string link
    // Why the link is off: "" when it works.
    property string off
    property bool busy: false
    signal clicked()

    // .hb-selall: padding 8px 12px, gap 4px 8px, radius-md, surface-raised; 400 12px/16px fg-muted.
    implicitHeight: words.implicitHeight + 16
    radius: Theme.radiusMd
    color: Theme.surfaceRaised
    Accessible.role: Accessible.StaticText
    Accessible.name: text

    // In one line while both fit, else the link is under the words.
    GridLayout {
        id: words
        anchors { left: parent.left; right: parent.right; verticalCenter: parent.verticalCenter; leftMargin: 12; rightMargin: 12 }
        columns: spot.visible && label.implicitWidth + columnSpacing + action.implicitWidth <= width ? 2 : 1
        columnSpacing: 8
        rowSpacing: 4
        Label {
            id: label
            Layout.fillWidth: true
            Layout.maximumWidth: words.columns === 2 ? implicitWidth : -1
            Layout.alignment: Qt.AlignHCenter
            style: Theme.text.caption
            color: Theme.fgMuted
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.WordWrap
            font.features: { "tnum": 1 }
            text: root.text
        }
        // Around the link: a disabled control gets no hover of its own.
        Item {
            id: spot
            visible: root.link !== ""
            Layout.alignment: Qt.AlignHCenter
            Layout.maximumWidth: words.width
            implicitWidth: action.implicitWidth
            implicitHeight: action.implicitHeight
            TextLink {
                id: action
                objectName: "selectAllLink"
                anchors.fill: parent
                enabled: root.off === "" && !root.busy
                text: root.link
                // Without this, Enter opens the thread of the cursor (the key of the list).
                Keys.onShortcutOverride: event => event.accepted = [Qt.Key_Return, Qt.Key_Enter].includes(event.key)
                Keys.onReturnPressed: root.clicked()
                Keys.onEnterPressed: root.clicked()
                onClicked: root.clicked()
            }
            HoverHandler { id: pointer; enabled: root.off !== "" }
            Tooltip { visible: pointer.hovered && root.off !== ""; text: root.off }
        }
    }
}
