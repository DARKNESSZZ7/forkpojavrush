import QtQuick
import Hyperbox
import Hyperbox.Ui

// Capture driver for the hidden folders in the mail panel (board Folders, states hidden-closed,
// hidden-open and hidden-holds): the line closed, the block open, the open folder in a closed block,
// and the folders of all accounts.
//   hb capture crates/app/tests/capture/SidebarHidden.qml /tmp/hidden-dark.png 1040 720 dark
Rectangle {
    id: test
    property bool busy: true
    color: Theme.canvas

    function rows(list) {
        const box = (key, label, count) => ({ key, id: -1, folder: "", path: [label], label, icon: key, depth: 0, count, parent: "", holdsMail: true, hidden: false, menu: [] })
        return [box("inbox", "Inbox", 3), box("archive", "Archive", 0), box("trash", "Trash", 0)].concat(list.map(([way, count, hidden]) => {
            const path = way.split("/"), parent = list.findIndex(([other]) => other === path.slice(0, -1).join("/"))
            return { key: "", id: list.findIndex(([other]) => other === way) + 1, folder: way, path, label: path[path.length - 1],
                icon: "folder", depth: path.length - 1, count, parent: parent < 0 ? "" : String(parent + 1), holdsMail: true,
                hidden: hidden ?? false, menu: [] }
        }))
    }
    readonly property var work: ({ id: 1, name: "Work", tone: 3, address: "you@work.example.com", new: 3, unread: 9, listed: true, open: true,
        rows: rows([["Clients", 0], ["Clients/Northwind", 4], ["Clients/Old deals", 0, true], ["Newsletters", 31, true],
            ["Projects", 2], ["Receipts", 0], ["Team", 0], ["Team/Offsites/2024", 0, true]]) })
    readonly property var home: ({ id: 2, name: "Home", tone: 1, address: "you@example.com", new: 0, unread: 0, listed: true, open: false,
        rows: rows([["Travel", 0]]) })

    component Panel: Sidebar {
        height: test.height
        accounts: [test.work, test.home]
        scopeAccount: 1
        selectedAccount: 1
        openFolders: ({ 1: { 1: true } })
    }
    Row {
        spacing: 20
        Panel {}
        Panel { openFolders: ({ 1: { 1: true, hidden: true } }) }
        Panel { selectedKey: ""; selectedFolder: 4 }
        Panel { scopeAccount: -1; selectedAccount: -1; openFolders: ({ 1: { 1: true, hidden: true } }) }
    }

    Timer {
        interval: 600
        running: true
        onTriggered: test.busy = false
    }
}
