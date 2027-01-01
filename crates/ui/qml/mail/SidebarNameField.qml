import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import Hyperbox.Ui

// The new name of a folder, in the place of its name in the panel (SidebarTree), and the note under
// it. `naming` is `Sidebar.renaming`. The row under it keeps its icon.
FocusScope {
    id: root

    required property var naming
    // The px before the row's icon.
    property real inset: 10
    property bool strong: false
    // The note stands over the row: there is no room under it.
    property bool noteAbove: false
    readonly property real noteHeight: note.height

    signal edited(string text)
    // `left`: the person went to another place, without Enter.
    signal saved(bool left)
    signal dropped()

    function holds(point) {
        return [root, note].some(part => part.visible && part.contains(part.mapFromItem(null, point)))
    }

    implicitHeight: 30
    Component.onCompleted: {
        input.text = naming.text
        input.forceActiveFocus(Qt.OtherFocusReason)
        input.selectAll()
    }

    // The row under the field takes no click and no hover while the name is open.
    MouseArea { anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.AllButtons }

    Rectangle {
        id: box
        // The name stays where it was: 25 px after the start of the icon.
        anchors { left: parent.left; leftMargin: root.inset + 22; right: parent.right; rightMargin: 6; verticalCenter: parent.verticalCenter }
        height: 24
        radius: Theme.radiusSm
        color: Theme.canvas
        border.width: 1
        border.color: root.naming.bad ? Theme.danger : Theme.accentSolid
        Rings {
            visible: input.activeFocus
            rings: root.naming.bad ? Theme.shadow.focus.rings : [{ width: 3, color: Theme.accentSoft }]
            radius: Theme.radiusSm
        }
        RowLayout {
            anchors { fill: parent; leftMargin: 3; rightMargin: 7 }
            spacing: 6
            T.TextField {
                id: input
                objectName: "folderName"
                focus: true
                Layout.fillWidth: true
                Layout.fillHeight: true
                padding: 0
                verticalAlignment: TextInput.AlignVCenter
                font.family: Theme.fontSans
                font.pixelSize: Theme.px(13)
                font.weight: root.strong ? 600 : 400
                readOnly: root.naming.busy
                color: readOnly ? Theme.fgMuted : Theme.fg
                selectionColor: Theme.accentSoft
                selectedTextColor: Theme.accentOnSoft
                renderType: Text.NativeRendering
                selectByMouse: true
                Accessible.role: Accessible.EditableText
                Accessible.name: qsTr("New name of %1").arg(root.naming.name)
                Accessible.description: root.naming.note
                onTextEdited: root.edited(text)
                onReadOnlyChanged: if (readOnly) deselect(); else if (root.naming.bad) selectAll()
                // Each key without Ctrl is for the name, also while the server has it.
                Keys.onShortcutOverride: event => {
                    event.accepted = event.text !== "" && !(event.modifiers & (Qt.ControlModifier | Qt.MetaModifier | Qt.AltModifier))
                }
                Keys.onReturnPressed: enter()
                Keys.onEnterPressed: enter()
                function enter() {
                    root.saved(false)
                    if (root.naming?.bad) selectAll()
                }
                Keys.onEscapePressed: root.dropped()
                // A window that is not in front has no focus either: the field waits for it.
                onActiveFocusChanged: if (!activeFocus) Qt.callLater(root.lookAway)
            }
            Spinner {
                objectName: "folderNameSpinner"
                visible: root.naming.spins
                size: 12
                decorative: true
            }
        }
    }
    function lookAway() {
        if (!input.activeFocus && Window.active) root.saved(true)
    }

    Surface {
        id: note
        objectName: "folderNameNote"
        property string words
        readonly property string now: root.naming.note
        // The words stay while the note goes.
        onNowChanged: if (now !== "") words = now
        Component.onCompleted: words = now
        anchors { left: parent.left; leftMargin: root.inset; right: box.right }
        y: root.noteAbove ? -height - 3 : 33
        height: says.implicitHeight + (says.lineCount === 2 ? 24 : 16)
        visible: opacity > 0
        opacity: now !== "" ? 1 : 0
        Behavior on opacity { NumberAnimation { duration: Theme.fade(Theme.duration.exit) } }
        level: Theme.shadow.popover
        radius: Theme.radiusMd
        color: Theme.surfaceRaised
        MouseArea { anchors.fill: parent; hoverEnabled: true; acceptedButtons: Qt.AllButtons }
        Label {
            id: says
            anchors { left: parent.left; right: parent.right; verticalCenter: parent.verticalCenter; leftMargin: 12; rightMargin: 12 }
            style: Theme.text.caption
            color: root.naming.bad ? Theme.danger : Theme.fgMuted
            wrapMode: Text.Wrap
            // Each sentence starts a line.
            text: note.words.replace(/\. /g, ".\n")
            Accessible.role: root.naming.bad ? Accessible.AlertMessage : Accessible.StaticText
        }
    }
}
