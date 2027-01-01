import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import Hyperbox.Ui

// The list footer offers details only while this view has sync work.
T.AbstractButton {
    id: trigger

    property var activities: []
    property color textColor: Theme.fgSubtle
    // False: the text says how far the work is, and the spinner has nothing to add.
    property bool spins: true
    property int lines: 2
    // From the text to the top edge of the footer: the popover stays 8 px above that edge.
    property real footerEdge: 0
    readonly property bool syncing: activities.length > 0
    readonly property alias panel: panel

    // Opening by hover must leave keyboard focus in the mail list or search field.
    focusPolicy: Qt.TabFocus
    hoverEnabled: syncing
    enabled: syncing
    padding: 0
    implicitWidth: Math.ceil(implicitContentWidth)
    implicitHeight: implicitContentHeight
    Accessible.role: syncing ? Accessible.Button : Accessible.StaticText
    Accessible.name: text
    Accessible.description: activities.map(a => a.name + ". " + a.detail).join(". ")
    onHoveredChanged: {
        if (hovered && syncing) reveal.restart()
        else reveal.stop()
    }
    onVisualFocusChanged: if (visualFocus && syncing) panel.open()
    onSyncingChanged: if (!syncing) {
        reveal.stop()
        panel.close()
    }
    Keys.onEscapePressed: event => {
        event.accepted = panel.visible
        if (event.accepted) panel.close()
    }
    onClicked: {
        panel.pinned = true
        panel.open()
    }

    contentItem: RowLayout {
        spacing: 6
        Spinner {
            visible: trigger.spins && trigger.syncing && moving
            size: 12
            decorative: true
            color: Theme.fgMuted
        }
        Label {
            Layout.fillWidth: true
            Layout.minimumWidth: 0
            style: Theme.text.caption
            color: trigger.hovered || trigger.visualFocus ? Theme.fg : trigger.textColor
            text: trigger.text
            // A long footer (a search footer, the narrowest list) takes two lines (.hb-listpane__footstart).
            wrapMode: trigger.lines > 1 ? Text.WordWrap : Text.NoWrap
            maximumLineCount: trigger.lines
            elide: Text.ElideRight
        }
    }
    background: FocusRing { visible: trigger.visualFocus; radius: Theme.radiusXs }

    Shortcut {
        sequence: "Escape"
        enabled: panel.visible
        onActivated: panel.close()
    }

    Timer {
        id: reveal
        interval: Theme.timing.delayTooltip
        onTriggered: if (trigger.hovered && trigger.syncing) panel.open()
    }
    Timer {
        // Allow the pointer to cross the gap to the popover.
        interval: 180
        running: panel.visible && !panel.pinned && !trigger.hovered && !trigger.visualFocus && !inside.hovered
        onTriggered: panel.close()
    }

    T.Popup {
        id: panel
        property bool pinned: false
        // The rows are there before the panel takes its size, until it has closed.
        property bool filled: false
        parent: trigger
        x: 0
        y: -height - Theme.space2 - trigger.footerEdge
        margins: Theme.space2
        padding: 0
        width: Math.min(264, Math.max(1, (trigger.Window.width || 264) - 2 * margins))
        height: Math.min(content.implicitHeight, Math.max(1, (trigger.Window.height || content.implicitHeight) - 2 * margins))
        focus: false
        closePolicy: T.Popup.CloseOnEscape | T.Popup.CloseOnPressOutside
        onAboutToShow: filled = true
        onClosed: filled = false
        onAboutToHide: {
            reveal.stop()
            pinned = false
        }

        contentItem: T.Control {
            id: content
            padding: 12
            implicitHeight: items.implicitHeight + topPadding + bottomPadding
            Accessible.role: Accessible.Pane
            Accessible.name: qsTr("Sync activity")
            transformOrigin: Item.BottomLeft
            background: Surface {
                color: Theme.surfaceRaised
                radius: Theme.radiusLg
                level: Theme.shadow.popover
            }
            HoverHandler { id: inside }
            contentItem: Flickable {
                id: scroll
                clip: true
                interactive: contentHeight > height
                boundsBehavior: Flickable.StopAtBounds
                contentHeight: items.implicitHeight
                contentWidth: width
                ColumnLayout {
                    id: items
                    width: scroll.width
                    spacing: 0
                    Label {
                        Layout.fillWidth: true
                        style: Theme.text.row
                        font.weight: Font.DemiBold
                        text: qsTr("Sync activity")
                    }
                    Repeater {
                        // The activities change with each folder that the person opens: rows that nobody
                        // sees would be made again each time.
                        model: panel.filled ? trigger.activities.length : 0
                        SyncActivityEntry {
                            required property int index
                            Layout.fillWidth: true
                            entry: trigger.activities[index] ?? ({})
                        }
                    }
                }
            }
        }
        enter: Transition { PopIn { target: content; fromY: 3 } }
        exit: Transition { PopOut { target: content } }
    }
}
