import QtQuick
import QtQuick.Layouts
import Hyperbox
import Hyperbox.Ui

// What the usage data is, and the box that turns it off (docs/adr/0026; artboard Welcome,
// usage: dialog). The choice applies when the dialog closes, whichever way.
//     UsageDataDialog { onLinkClicked: url => … }
Dialog {
    id: control

    readonly property alias share: shareBox
    readonly property alias policy: policyText

    signal linkClicked(url link)

    title: qsTr("Anonymous usage data")
    body: qsTr("It helps fix bugs and decide what to build next. Hyperbox sends:")
    cancelText: ""
    confirmText: qsTr("Done")

    onAboutToShow: shareBox.checked = Analytics.enabled
    onAboutToHide: if (!shareBox.checked) Analytics.setEnabled(false, "onboarding")

    fields: [
        ColumnLayout {
            Layout.fillWidth: true
            Layout.topMargin: -4
            spacing: 4
            Repeater {
                model: [
                    qsTr("App version, system and country"),
                    qsTr("Features and settings you use"),
                    qsTr("Types of account you add, like Gmail"),
                    qsTr("Crashes and errors")
                ]
                delegate: RowLayout {
                    required property string modelData
                    Layout.fillWidth: true
                    Layout.leftMargin: 1
                    spacing: 11
                    Rectangle {
                        Layout.alignment: Qt.AlignTop
                        Layout.topMargin: 7
                        implicitWidth: 4; implicitHeight: 4; radius: 2
                        color: Theme.fgMuted
                    }
                    Label {
                        Layout.fillWidth: true
                        style: Theme.text.row
                        color: Theme.fgMuted
                        wrapMode: Text.WordWrap
                        text: modelData
                    }
                }
            }
        },
        Label {
            id: policyText
            readonly property url address: "https://hyperbox.email/privacy"
            Layout.fillWidth: true
            style: Theme.text.row
            wrapMode: Text.WordWrap
            textFormat: Text.StyledText
            linkColor: color
            text: qsTr("It is tied to a random ID, not to you. Your mail, contacts and searches are never sent. %1")
                .arg("<a href=\"" + address + "\">" + qsTr("Privacy policy") + "</a>")
            onLinkActivated: control.linkClicked(address)
            // The paragraph's one link takes the keyboard for it.
            activeFocusOnTab: true
            Keys.onReturnPressed: control.linkClicked(address)
            Keys.onEnterPressed: control.linkClicked(address)
            Accessible.role: Accessible.Link
            Accessible.name: qsTr("Privacy policy")
            Accessible.description: qsTr("It is tied to a random ID, not to you. Your mail, contacts and searches are never sent.")
            Accessible.onPressAction: control.linkClicked(address)
            FocusRing {
                visible: policyText.activeFocus
                radius: 2
            }
            HoverHandler {
                enabled: policyText.hoveredLink !== ""
                cursorShape: Qt.PointingHandCursor
            }
        },
        Separator {},
        RowLayout {
            Layout.fillWidth: true
            spacing: 8
            Checkbox {
                id: shareBox
                text: shareLabel.text
            }
            Label {
                id: shareLabel
                style: Theme.text.label
                text: qsTr("Share usage data")
                Accessible.ignored: true
                TapHandler { onTapped: shareBox.toggle() }
            }
            Item { Layout.fillWidth: true }
        }
    ]
}
