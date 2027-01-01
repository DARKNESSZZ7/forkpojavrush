import QtQuick
import QtQuick.Layouts
import Hyperbox.Ui

// One line about a key (Settings › Keyboard: the recorder's line, the key search's hint): an
// icon and one sentence with keys in it (KeyText markup: ⟦Ctrl‖K⟧, ⟦!Tab⟧ for a refused key).
//     KeyHint { tone: "danger"; text: qsTr("%1 moves between controls. Press another key.").arg("⟦!Tab⟧") }
// `tone`: info (the info icon), danger (a refusal: the alert icon; screen readers hear it at once).
// Screen readers hear each new sentence.
RowLayout {
    id: root

    property string text
    // info | danger
    property string tone: "info"
    property color iconColor: Theme.fgSubtle

    spacing: 6
    Accessible.role: root.tone === "danger" ? Accessible.AlertMessage : Accessible.StatusBar
    Accessible.name: sentence.plainText
    onTextChanged: if (text !== "") Accessible.announce(sentence.plainText, tone === "danger" ? Accessible.Assertive : Accessible.Polite)

    Icon {
        Layout.alignment: Qt.AlignTop
        Layout.topMargin: 3
        name: root.tone === "danger" ? "alert" : "info"
        size: 14
        color: root.iconColor
    }
    KeyText {
        id: sentence
        Layout.fillWidth: true
        Layout.maximumWidth: implicitWidth
        style: Theme.text.row
        lineHeight: Theme.px(20)
        color: Theme.fgSubtle
        text: root.text
    }
}
