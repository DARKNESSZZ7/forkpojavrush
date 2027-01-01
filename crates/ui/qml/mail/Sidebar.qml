import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import Hyperbox.Ui

// The mail panel beside the app rail (artboards on the
// Sidebar page): a header that names the account choice, Compose, then the mailboxes and folders
// of that choice. All accounts: the Unified Inbox, Starred, Sent, Drafts, the Outbox while it has
// mail, Scheduled while mail waits for its time (Send later), and each account's folders in a
// group. One account: its mailboxes, then its folders.
//     Sidebar {
//         accounts: [{ id: 1, name: "Gmail", tone: 1, address: "you@example.com", new: 2, open: true,
//                      rows: [{ key: "inbox", id: -1, folder: "", label: "Inbox", icon: "inbox", depth: 0, count: 2 }, …] }]
//         selectedAccount: -1; selectedKey: "inbox"
//         onMailboxActivated: (account, key, folder) => …
//     }
// Two folders can have the same name (`folder`): a folder is its `id`.
// One number per account (notifications.md "Where the count shows"): the new mail, on its Inbox.
// Drafts and folders show no number: a folder with unread mail shows its name in weight 600. With
// `countUnread` the Inbox and each folder show their unread threads, a closed one also those of the
// folders inside it.
// The mailbox list is one Tab stop: the current row. The arrow keys move inside it (SidebarTree).
T.Pane {
    id: root

    // [{ id, name, tone, address, new, unread, rows, open, health, healthText }]; `rows` as `Mailboxes.json`.
    property var accounts: []
    // The selected mailbox: the account (-1 for all accounts), the key (`inbox`, `starred`, `sent`,
    // `drafts`, `outbox`, `scheduled`, `archive`, `spam`, `trash`), or a folder's id (-1 for a mailbox).
    property real selectedAccount: -1
    // The account choice that the rail shows, and with it the panel's title and rows. A folder of
    // an account can be open while this is all accounts.
    property real scopeAccount: selectedAccount
    property string selectedKey: "inbox"
    property real selectedFolder: -1
    // The numbers count unread threads, not new mail (Settings › Appearance › Sidebar counts).
    property bool countUnread: false
    // The Unified Inbox's number (the total of the accounts'), and the Outbox ({ count, failed,
    // scheduled }: `scheduled` counts the mail that waits for its time).
    property int unified: 0
    property var outbox: ({ count: 0, failed: false, scheduled: 0 })
    // One account only (S8): its mailboxes are the panel, and "Unified Inbox" never shows.
    readonly property bool single: accounts.length === 1
    // The narrow window's first page (S10): the panel fills the space beside the rail.
    property bool fill: false
    property bool contextEnabled: true
    // The folders that are open: { account id: { key: true } }, the key of a folder its id, of a
    // mailbox its own key.
    property var openFolders: ({})
    // The panel goes away after a choice (over the list, or the narrow window's first page): a
    // click on a folder opens it and leaves the folders inside as they are.
    property bool panelLeaves: false
    // Why the open folder did not load; "" when it did.
    property string folderError
    // How far the list is scrolled, and where a new panel starts.
    readonly property alias scrolled: scroll.contentY
    property real startAt: 0
    // Islands: the panel is an island on the chrome, `islandGap` from the edges.
    readonly property bool island: Theme.islands
    readonly property int islandGap: island ? 6 : 0

    // The account the panel shows, or null for all accounts.
    readonly property var account: single ? accounts[0] : accounts.find(a => a.id === scopeAccount) ?? null
    // A menu of the panel is open.
    readonly property bool folderMenuOpen: tree.menuOpen
    // The person hides, shows, creates or renames a folder: { account, key, hidden, made, named }, its key as in `openFolders`. A
    // new object for each time. The folder list that comes for it does not wait for the pointer.
    property var asked: null
    // The work on whole folders: { "account:key": { off, turns } }, its key as in `openFolders`. `off`:
    // why Trash or Spam cannot be emptied now, or "". `turns`: the row of the folder has a spinner.
    property var folderWork: ({})
    // Why the mail of a row cannot become read now, or "". A null row is the Unified Inbox.
    property var readOff: (account, row) => ""
    // The folder whose name is open for a change, or null: { account, folder, name, text, note, bad, busy, spins }.
    // `text` is what the field starts with, `note` the words under it (`bad`: an error), `busy` the
    // wait for the server.
    property var renaming: null
    // The keys of the person are for that name.
    readonly property bool typing: tree.typing
    signal nameEdited(string text)
    // `left`: the person went to another place, without Enter.
    signal nameSaved(bool left)
    signal nameDropped()

    signal composeClicked()
    // `folder` is the folder's row, or null for a mailbox.
    signal mailboxActivated(real account, string key, var folder)
    signal accountToggled(int index, bool open)
    // Folders open or close: their keys in `openFolders`.
    signal branchToggled(real account, var keys, bool open)
    // A command from the menu of a folder: one of FolderCommands.of(row). A null row: `create`, at the
    // top level, or `read`, for the Unified Inbox.
    signal folderCommand(real account, var row, var command)
    // The Undo key undoes also in the panel while this is true; else its letter finds a folder.
    property bool undoOffered: false
    signal undoAsked()

    // The mailbox list's one Tab stop takes the focus (F6), else Compose.
    function focusCurrent(reason = Qt.TabFocusReason) {
        if (!tree.focusCurrent(reason)) compose.forceActiveFocus(reason)
    }
    // The focus is on a mailbox or a folder.
    readonly property bool focusInside: tree.inside
    // The id of that folder, -1 for anything else.
    readonly property real focusFolder: tree.inside ? tree.at(tree.focusId)?.folder ?? -1 : -1
    // The mailbox or the folder with the focus, null for anything else: { account, mailbox, row }.
    readonly property var focusRow: {
        const line = tree.inside ? tree.at(tree.focusId) : null
        return line?.kind === "row" ? { account: line.account, mailbox: line.mailbox, row: line.row } : null
    }
    // False when the panel does not show this folder.
    function focusOn(account, folder, reason = Qt.OtherFocusReason) {
        tree.refresh()
        return tree.focusLine(tree.lineOf(account, folder), true, reason)
    }
    function focusDestination(reason = Qt.TabFocusReason) { focusCurrent(reason) }

    implicitWidth: Theme.sidebarWidth
    Layout.preferredWidth: fill ? -1 : Theme.sidebarWidth
    Layout.fillWidth: fill
    Layout.fillHeight: true
    padding: 0
    Accessible.role: Accessible.Pane
    Accessible.name: qsTr("Mailboxes")

    background: Item {
        Rectangle {
            anchors { fill: parent; topMargin: root.islandGap; bottomMargin: root.islandGap; rightMargin: root.islandGap }
            radius: root.island ? Theme.radiusMd : 0
            color: root.island ? Theme.island : Theme.navGround
        }
        Separator {
            visible: !root.island && !root.fill
            vertical: true
            anchors { top: parent.top; bottom: parent.bottom; right: parent.right }
        }
    }

    // An Inbox's number. A problem hides the new mail, which then waits for a sync; the unread
    // threads here stay true.
    function inboxCount(account) {
        return countUnread ? account.unread ?? 0 : account.health ? 0 : account.new ?? 0
    }

    function isSelected(account, key, folder) {
        return selectedAccount === account && selectedFolder === folder && (folder >= 0 || selectedKey === key)
    }

    // The account name's flight to the list (AppShell): how much of the header keeps its space,
    // 0 to 1, and the title hidden while its copy flies. Its parts, for the flight's places.
    property real headerReveal: 1
    property bool titleHidden: false
    readonly property Item titleMark: panelMark
    readonly property Item titleLabel: panelTitle

    contentItem: ColumnLayout {
        opacity: root.island ? 1 : Theme.navOpacity
        spacing: 0

        // The header names the account choice: "All accounts" and the accounts, or the account and
        // its address (its problem in place of the address).
        ColumnLayout {
            Layout.fillWidth: true
            Layout.leftMargin: 18
            Layout.rightMargin: 18 + root.islandGap
            Layout.topMargin: (14 + root.islandGap) * root.headerReveal
            Layout.preferredHeight: implicitHeight * root.headerReveal
            clip: root.headerReveal < 1
            spacing: 0
            RowLayout {
                Layout.fillWidth: true
                opacity: root.titleHidden ? 0 : 1
                spacing: 8
                AccountMark {
                    id: panelMark
                    visible: root.account !== null && !root.single
                    tone: root.account?.tone ?? 1
                    glyph: (root.account?.letter ?? "") !== ""
                    iconPath: root.account?.iconPath ?? ""
                    letter: root.account?.letter ?? ""
                    avatar: root.account?.avatar ?? ""
                }
                Label {
                    id: panelTitle
                    objectName: "panelTitle"
                    Layout.fillWidth: true
                    style: Theme.text.subtitle
                    elide: Text.ElideRight
                    text: root.account ? root.account.name : qsTr("All accounts")
                }
            }
            Label {
                Layout.fillWidth: true
                opacity: root.headerReveal
                style: Theme.text.caption
                // A sync that goes on is no problem.
                color: root.account?.health && root.account.health !== "syncing" ? Theme.danger : Theme.fgSubtle
                elide: Text.ElideRight
                text: root.account ? (root.account.health ? root.account.healthText : root.account.address ?? "")
                    : root.accounts.map(a => a.name).join(", ")
            }
        }

        Button {
            id: compose
            Layout.fillWidth: !root.fill
            Layout.preferredWidth: root.fill ? Math.min(320, root.availableWidth - 16 - root.islandGap) : -1
            Layout.leftMargin: 8
            Layout.rightMargin: 8 + root.islandGap
            Layout.topMargin: 10
            // 4 px here and 4 px inside the scroll: the first row's focus ring (4 px outside the
            // row) must not touch the scroll's clip.
            Layout.bottomMargin: 4
            enabled: root.contextEnabled
            variant: "primary"
            leading: true
            icon.name: "pencil"
            text: qsTr("Compose")
            kbd: Keymap.hint("mail.compose")
            onClicked: root.composeClicked()
        }

        // .hb-sidebar__scroll: padding 0 8px 8px, gap 1px, with a 24 px fade at its bottom edge.
        Flickable {
            id: scroll
            enabled: root.contextEnabled
            Layout.fillWidth: true
            Layout.fillHeight: true
            Layout.bottomMargin: root.islandGap
            Layout.rightMargin: root.islandGap
            contentHeight: tree.full
            clip: true
            boundsBehavior: Flickable.StopAtBounds
            interactive: false

            WheelScroller { id: wheel; flickable: scroll }

            Rectangle {
                id: fadeEdge
                parent: scroll
                visible: scroll.contentHeight > scroll.height && !scroll.atYEnd
                anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
                height: 24
                z: 1
                readonly property color ground: root.island ? Theme.island : Theme.navGround
                gradient: Gradient {
                    GradientStop { position: 0; color: Qt.alpha(fadeEdge.ground, 0) }
                    GradientStop { position: 1; color: fadeEdge.ground }
                }
            }

            SidebarTree {
                id: tree
                anchors { left: parent.left; right: parent.right; leftMargin: 8; rightMargin: 8 }
                sidebar: root
                flickable: scroll
                scroller: wheel
                leaves: root.panelLeaves
                problem: root.folderError
                startAt: root.startAt
                onBranchToggled: (account, keys, open) => root.branchToggled(account, keys, open)
                onFolderCommand: (account, row, command) => root.folderCommand(account, row, command)
            }
        }
    }
}
