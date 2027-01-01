import QtQuick
import QtQuick.Layouts
import Hyperbox.Ui

// "New folder" (board Folders, states new*): the name, and the account and the path that it goes in.
// It waits for the server: a refusal keeps the name and shows the reason, and Cancel closes it while
// the request goes on (FolderCreation).
Dialog {
    id: root

    required property FolderCreation creation

    property real account: -1
    // The row of the folder around the new one; null: the top level.
    property var base: null
    // The server's refusal, until the person types.
    property string refusal
    // Create was pressed with this text: now each problem shows.
    property bool tried: false
    property int ask: -1
    // The panel had the focus: the new row gets it.
    property bool fromPanel: false

    // `panel` is `fromPanel`.
    signal made(real account, real folder, bool panel)

    readonly property var entry: creation.accountOf(account)
    readonly property var typed: creation.check(account, base, field.text)
    readonly property bool offline: creation.sidebarState.offline(account)
    readonly property string error: ask >= 0 ? "" : refusal !== "" ? refusal : typed.bad !== "" && (typed.live || tried) ? typed.bad : ""
    readonly property int left: (entry?.nameLimit ?? 255) - (typed.bad !== "" ? field.text : typed.name).length

    function show(account, base, text, error) {
        ask = -1
        root.account = account
        root.base = base
        field.text = text
        tried = false
        refusal = error
        fromPanel = creation.shell.folderPanel?.focusInside === true
        open()
        focusField()
    }
    function focusField() {
        field.input.forceActiveFocus()
        field.input.cursorPosition = field.text.length
    }
    function create() {
        tried = true
        if (typed.bad !== "") return focusField()
        refusal = ""
        ask = creation.create(account, typed.parent, typed.name, (folder, reason) => {
            ask = -1
            if (folder < 0) {
                refusal = reason
                focusField()
                return
            }
            made(account, folder, fromPanel)
            close()
        })
    }
    onAboutToHide: {
        creation.leave(ask)
        ask = -1
    }

    SlowAnswer { id: answer; waiting: root.ask >= 0 }

    objectName: "newFolderDialog"
    title: base ? qsTr("New folder in %1").arg(base.label) : qsTr("New folder")
    confirmText: qsTr("Create")
    confirmReason: offline ? creation.sidebarState.offlineText : ""
    closeOnConfirm: false
    busy: answer.spins
    busyText: qsTr("Creating the folder…")
    onAccepted: if (ask < 0) create()

    about: RowLayout {
        Layout.fillWidth: true
        Layout.bottomMargin: 8
        spacing: 8
        AccountMark {
            glyph: true
            tone: root.entry?.tone ?? 1
            icon: root.entry?.icon ?? ""
            iconPath: root.entry?.iconPath ?? ""
            letter: root.entry?.letter ?? ""
            avatar: root.entry?.avatar ?? ""
        }
        FolderPath {
            objectName: "newFolderPath"
            Layout.fillWidth: true
            style: Theme.text.row
            color: parts.length > 1 ? Theme.fg : Theme.fgMuted
            quietColor: Theme.fgMuted
            parts: [root.entry?.name ?? ""].concat((root.typed.bad !== "" ? root.base : root.typed.parent)?.path ?? [])
        }
    }
    fields: TextField {
        id: field
        objectName: "newFolderName"
        Layout.fillWidth: true
        label: qsTr("Name")
        readOnly: root.ask >= 0
        messageRoom: true
        error: root.error
        hint: answer.slow ? root.creation.slowText(root.account)
            : root.offline ? root.creation.sidebarState.offlineText
            : root.left > 25 ? "" : root.left === 1 ? qsTr("1 character left") : qsTr("%1 characters left").arg(Math.max(0, root.left))
        onTextChanged: {
            root.refusal = ""
            root.tried = false
        }
    }
}
