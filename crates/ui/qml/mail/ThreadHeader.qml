import QtQuick
import QtQuick.Layouts
import Hyperbox.Ui

// The subject of an open thread, its account and its folders (FolderChips).
// ThreadHeader { subject: "Flight change for Friday"; tone: 1; account: "Gmail"; address: "…"; folders: [{ id: 2, path: ["Travel"], name: "Travel", removal: "none" }] }
// `starred`: a filled star after the subject, on its first line. `noReply`: a "No reply yet"
// badge in warning leads the meta line (a "Remind me if no reply" reminder brought it back).
ColumnLayout {
    id: root

    property string subject
    property int tone: 1
    // The account's icon (path data), first letter, or avatar: its mark before its name.
    property string accountIconPath
    property string accountLetter
    property url accountAvatar
    property string account
    property string address
    property var folders: []
    // The thread can get one more folder, and leave the ones whose `removal` is "offered".
    property bool canAdd: false
    property double thread: 0
    // Who holds the account's mail, as a sentence names it ("Fastmail").
    property string provider
    property bool starred: false
    property bool noReply: false
    // The subject line: ReaderPane shows the subject in its toolbar once this has scrolled away.
    readonly property alias title: subjectLine
    readonly property alias chips: chips
    // Reading keys (Space, PageDown, arrows…) bubble to the reader pane while the subject has focus.
    signal readingKey(var event)
    signal removeFolder(var folder)
    signal addFolder()

    onSubjectChanged: subjectLine.deselect()

    // .hb-threadhead: gap 8px; margin-bottom 14px (the parent's spacing comes on top).
    spacing: 8

    RowLayout {
        Layout.fillWidth: true
        spacing: 8
        TextEdit {
            id: subjectLine
            Layout.fillWidth: true
            Layout.minimumWidth: 0
            Layout.maximumWidth: Math.ceil(Math.max(subjectMetrics.advanceWidth, subjectMetrics.boundingRect.width)) + 1
            // A TextEdit has no line height: add the title style's CSS half-leading as vertical
            // padding so the first line sits where Label put it and aligns with the star.
            readonly property int halfLeading: Math.max(0, Math.floor((Theme.text.title.lineHeight - Math.round(titleFont.ascent) - Math.round(titleFont.descent)) / 2))
            topPadding: halfLeading
            bottomPadding: Math.max(0, Theme.text.title.lineHeight - Math.round(titleFont.ascent) - Math.round(titleFont.descent) - halfLeading)
            leftPadding: 0
            rightPadding: 0
            readOnly: true
            selectByMouse: true
            cursorVisible: false
            activeFocusOnTab: false
            textFormat: TextEdit.PlainText
            wrapMode: TextEdit.Wrap
            renderType: TextEdit.NativeRendering
            font.family: Theme.text.title.font.family
            font.pixelSize: Theme.text.title.font.pixelSize
            font.weight: Theme.text.title.font.weight
            font.letterSpacing: Theme.text.title.font.letterSpacing
            color: Theme.fg
            selectionColor: Theme.highlight
            selectedTextColor: Theme.fg
            text: root.subject
            Accessible.role: Accessible.Heading
            Accessible.readOnly: true
            Accessible.name: root.subject
            Keys.onPressed: event => root.readingKey(event)

            HoverHandler { cursorShape: Qt.IBeamCursor }
            FontMetrics { id: titleFont; font: subjectLine.font }
            TextMetrics { id: subjectMetrics; font: subjectLine.font; text: root.subject }
        }
        Icon {
            objectName: "headerStar"
            visible: root.starred
            Layout.alignment: Qt.AlignTop
            Layout.topMargin: (Theme.text.title.lineHeight - size) / 2
            name: "star-fill"
            size: 16
        }
        Item { Layout.fillWidth: true }
    }
    // .hb-threadhead__meta: one line, gap 6px; the account has 4 px more after it. The address
    // gives its room to the folders first, down to 120 px.
    RowLayout {
        id: meta
        Layout.fillWidth: true
        Layout.bottomMargin: 14
        spacing: 6
        Badge {
            id: noReplyBadge
            objectName: "noReplyBadge"
            visible: root.noReply
            tone: "warning"
            icon: "bell"
            text: qsTr("No reply yet")
        }
        AccountName {
            id: account
            Layout.fillWidth: true
            Layout.minimumWidth: 0
            Layout.maximumWidth: implicitWidth
            Layout.rightMargin: 4
            // As tall as a chip, also with no folder.
            Layout.minimumHeight: 20
            // The window font (.hb-window: 13px), which the meta line inherits.
            style: Theme.text.control
            tone: root.tone
            iconPath: root.accountIconPath
            letter: root.accountLetter
            avatar: root.accountAvatar
            name: root.account
            address: root.address
        }
        FolderChips {
            id: chips
            room: root.width - (root.noReply ? noReplyBadge.implicitWidth + meta.spacing : 0)
                - Math.min(120, account.implicitWidth + 4) - meta.spacing
            thread: root.thread
            folders: root.folders
            canAdd: root.canAdd
            lastReason: qsTr("An email at %1 must stay in at least one folder.").arg(root.provider)
            onRemove: folder => root.removeFolder(folder)
            onAdd: root.addFolder()
        }
        Item { Layout.fillWidth: true }
    }
}
