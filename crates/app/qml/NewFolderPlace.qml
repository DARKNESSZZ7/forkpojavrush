import QtQuick
import Hyperbox.Ui

// "New folder in" (board Folders, state new-choose): the account of a new folder, or the folder around
// it once the person types. It opens where no account is on screen.
CommandPalette {
    id: root

    required property FolderCreation creation

    function show() {
        query = ""
        open()
        input.forceActiveFocus()
    }

    readonly property var accounts: creation.nav.accounts.filter(a => a.listed)
    readonly property bool offline: accounts.length > 0 && accounts.every(a => creation.sidebarState.offline(a.id))
    readonly property var words: FolderFind.words(query)
    readonly property var places: opened && words.length > 0 ? accounts.reduce((all, a) => all.concat(a.rows
        .filter(row => !row.hidden && creation.takes(row))
        .map(row => ({ id: row.id, row, account: a, parts: row.path.map(part => FolderFind.fold(part)) }))), []) : []
    function accountItem(a) {
        return { id: "account:" + a.id, label: a.name, hint: a.address, account: a.tone, accountId: a.id, row: null, off: creation.sidebarState.offline(a.id) }
    }
    function folderItem(hit) {
        const { row, account } = hit.folder
        return { id: "folder:" + row.id, label: row.label, path: row.path, marks: hit.marks, icon: "folder", hint: account.name,
                 accountId: account.id, row, off: creation.sidebarState.offline(account.id) }
    }

    objectName: "newFolderPlace"
    title: qsTr("New folder")
    prefix: qsTr("New folder in")
    placeholder: qsTr("Account or folder")
    emptyText: qsTr("Try the name of the folder or of its parent.")
    note: offline ? creation.sidebarState.offlineText : ""
    shortcutLink: true
    groups: [
        { title: qsTr("Accounts"), items: accounts.filter(a => a.creates
            && (words.length === 0 || FolderFind.match([FolderFind.fold(a.name)], words))).map(accountItem) },
        { title: qsTr("Folders"), items: FolderFind.find(places, query, []).map(folderItem) }
    ].filter(group => group.items.length > 0)
    onActivated: item => creation.open(item.accountId, item.row)
}
