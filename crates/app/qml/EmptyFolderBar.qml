import QtQuick
import QtQuick.Layouts
import Hyperbox.Ui

// Over the list of Trash and of Spam: how many threads there are, and the button that empties it
// (board Folders, state empty-bar).
RowLayout {
    id: root

    property string name
    // -1: the list does not have all of them yet.
    property int threads: -1
    property string off
    signal emptyClicked()

    spacing: 8
    Label {
        Layout.fillWidth: true
        Layout.leftMargin: 12
        style: Theme.text.caption
        color: Theme.fgSubtle
        font.features: { "tnum": 1 }
        elide: Text.ElideRight
        text: root.threads < 0 ? "" : root.threads === 1 ? qsTr("1 thread") : qsTr("%1 threads").arg(root.threads.toLocaleString(Format.locale, "f", 0))
    }
    Button {
        objectName: "emptyFolderButton"
        Layout.rightMargin: 3
        Layout.topMargin: 4
        Layout.bottomMargin: 4
        variant: "ghost"
        size: "sm"
        text: qsTr("Empty %1").arg(root.name)
        enabled: root.off === ""
        tooltip: root.off
        onClicked: root.emptyClicked()
    }
}
