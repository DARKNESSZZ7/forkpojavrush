import QtQuick
import QtQuick.Layouts
import Hyperbox.Ui

// An account by its display name, with its mark and, where it helps, its address:
// AccountName { tone: 1; name: "Gmail"; address: "sam@example.com" }
// With `iconPath` or `letter`, the mark is the account's icon or first letter at 12 px
// (AccountMark), as the reader's header shows it. With less room than its implicitWidth the
// address ends in an ellipsis, then the name; a tooltip has the whole of it.
Item {
    id: root

    property int tone: 1
    property string iconPath
    property string letter
    property url avatar
    property string name
    property string address
    property QtObject style: Theme.text.caption

    readonly property int spacing: 6
    // The room of the whole part, also while it is cut.
    implicitWidth: Math.ceil(mark.implicitWidth + spacing + label.implicitWidth)
        + (address ? spacing + Math.ceil(mail.implicitWidth) : 0)
    implicitHeight: line.implicitHeight
    Accessible.role: Accessible.StaticText
    Accessible.name: address ? name + ", " + address : name

    RowLayout {
        id: line
        anchors.fill: parent
        spacing: root.spacing
        AccountMark {
            id: mark
            tone: root.tone
            glyph: root.iconPath !== "" || root.letter !== ""
            iconPath: root.iconPath
            letter: root.letter
            avatar: root.avatar
            size: root.avatar.toString().length > 0 ? 15 : 12
        }
        Label {
            id: label
            Layout.preferredWidth: Math.min(Math.ceil(implicitWidth), Math.max(0, root.width - mark.implicitWidth - root.spacing))
            elide: Text.ElideRight
            style: root.style
            text: root.name
        }
        Label {
            id: mail
            objectName: "accountAddress"
            visible: root.address !== ""
            Layout.fillWidth: true
            Layout.minimumWidth: 0
            elide: Text.ElideRight
            style: root.style
            color: Theme.fgSubtle
            text: root.address
        }
    }

    HoverHandler { id: pointer }
    Loader {
        active: pointer.hovered && (label.truncated || mail.truncated)
        sourceComponent: Tooltip {
            parent: root
            visible: true
            text: label.truncated ? root.Accessible.name : root.address
        }
    }
}
