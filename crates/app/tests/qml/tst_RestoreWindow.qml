import QtCore
import QtQuick
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Close the real app window and recreate it over the same demo database and Qt settings.
Item {
    id: test
    readonly property bool busy: driver.busy
    property var window
    // The window that closed, until Qt has destroyed it (then null).
    property var closed: null
    property real account
    property string address
    property int restoredWidth
    readonly property var shell: window?.contentItem.children[0]?.children.find(c => c.item?.compose)?.item ?? null
    Component { id: appWindow; Main {} }
    Settings { id: place; location: AppInfo.settingsFile; category: "window" }
    Component.onCompleted: window = appWindow.createObject(test)

    function check(value, message) {
        if (!value) console.error("FAIL: " + message)
    }
    function ready() {
        return test.window?.visible && test.shell?.mailboxChosen && test.shell.nav.accounts.length
    }
    function folderRow(name) {
        return test.shell.nav.accounts.find(a => a.id === test.account).rows.find(r => r.folder === name)
    }
    // destroy() is deferred: the window and its Settings objects go at the next turn of the event
    // loop. QtCore Settings writes a change 500 ms later, or when its object goes, so a new window
    // made before the old one is gone reads the old values (and the test passed only by luck).
    function closeWindow() {
        test.closed = test.window
        test.window.close()
        test.window.destroy()
        test.window = null
    }
    function openWindow() {
        test.window = appWindow.createObject(test)
    }
    // A close to the background: it saves the placement, then hides the window (Main.onClosing).
    function hideWindow() {
        test.window.savePlacement()
        test.window.hide()
    }
    // A notification click or a launch with the window in the tray, as instance.cpp does it.
    function activateWindow() {
        test.window.openWindow()
        test.window.visible = true
    }
    StepDriver {
        id: driver
        windows: test.window ? [test.window] : []
        interval: 50
        // The old test had no limit of its own: the capture's 15 s ended it.
        timeout: 15000
        steps: [
            { what: "the first window loads", until: () => test.ready(),
              then: () => {
                  const shell = test.shell
                  test.account = shell.nav.accounts[0].id
                  shell.goAccount(0)
                  shell.go(test.account, "sent", "")
                  shell.setOpen(test.account, false)
                  shell.sidebarExpanded = false
                  shell.listPane.paneWidth = 367
                  shell.sidebarWidth = 304
                  test.restoredWidth = Math.max(test.window.minimumWidth, Math.min(1140, test.window.screen.width))
                  test.window.width = test.restoredWidth
                  test.window.height = 513
                  test.window.x = 23
                  test.window.y = 31
                  test.closeWindow()
              } },
            { what: "the old window is gone, a new one opens", until: () => test.closed === null, then: () => test.openWindow() },
            { what: "the window restores the folder, the sidebar, the list and the geometry", until: () => test.ready(),
              then: () => {
                  const shell = test.shell
                  check(shell.scope === test.account && shell.mailbox === "sent", "restore the account's Sent folder")
                  check(!shell.openAccounts[test.account] && !shell.sidebarExpanded, "keep both sidebar choices")
                  check(shell.listPane.paneWidth === 367, "restore the list width")
                  check(shell.sidebarWidth === 304, "restore the sidebar width")
                  shell.sidebarWidth = Theme.sidebarWidth
                  check(test.window.width === test.restoredWidth && test.window.height === 513, "restore the window size, got " + test.window.width + "x" + test.window.height
                        + ", expected " + test.restoredWidth + "x513")
                  check(test.window.x === 23 && test.window.y === 31, "restore the position on the test desktop")
                  // A desktop theme change runs the start path again.
                  test.window.width = test.restoredWidth - 40
                  test.window.followDesktop()
                  check(test.window.width === test.restoredWidth - 40, "a theme change keeps the window size, got " + test.window.width)
                  // Another folder has the name of the missing one.
                  shell.go(test.account, "", { id: 999999, folder: "Travel", remoteId: "no-longer-on-server" })
                  test.closeWindow()
              } },
            { what: "the old window is gone, a new one opens", until: () => test.closed === null, then: () => test.openWindow() },
            { what: "a missing folder returns to Inbox", until: () => test.ready(),
              then: () => {
                  const shell = test.shell
                  check(shell.scope === test.account && shell.mailbox === "inbox" && !shell.folder,
                        "a missing folder returns to Inbox in the same account, got " + shell.folder)
                  // "Receipts" had the name that "Travel" has.
                  shell.go(test.account, "", Object.assign({}, test.folderRow("Receipts"), { folder: "Travel" }))
                  test.closeWindow()
              } },
            { what: "the old window is gone, a new one opens", until: () => test.closed === null, then: () => test.openWindow() },
            { what: "a folder opens again by its ID, not by its name", until: () => test.ready(),
              then: () => {
                  const shell = test.shell
                  check(shell.scope === test.account && shell.folderId === test.folderRow("Receipts").id,
                        "the folder that was open opens again, got " + shell.folder)
                  test.address = shell.nav.accounts.find(a => a.id === test.account).address
                  test.closeWindow()
              } },
            { what: "the old window is gone, one with the saved place of an older version opens", until: () => test.closed === null,
              then: () => {
                  place.setValue("lastMailbox", { account: test.account, address: test.address, key: "", folder: "Travel" })
                  test.openWindow()
              } },
            { what: "a saved place with only a name opens the folder with this name", until: () => test.ready(),
              then: () => {
                  const shell = test.shell
                  check(shell.scope === test.account && shell.folderId === test.folderRow("Travel").id,
                        "the folder with the saved name opens, got " + shell.folder)
                  test.closeWindow()
              } },
            { what: "the old window is gone, one with the own name of a nested folder opens", until: () => test.closed === null,
              then: () => {
                  place.setValue("lastMailbox", { account: test.account, address: test.address, key: "", folder: "2026" })
                  test.openWindow()
              } },
            { what: "a saved own name opens the nested folder", until: () => test.ready(),
              then: () => {
                  const shell = test.shell
                  check(shell.scope === test.account && shell.folderId === test.folderRow("Travel/2026").id,
                        "the only folder with the saved own name opens, got " + shell.mailbox + shell.folder)
                  const rows = ["Work/2026", "Home/2026", "Home", "Work/Home", "Work"]
                      .map((folder, id) => ({ key: "", id, folder, label: folder.split("/").pop() }))
                  check(shell.rowNamed(rows, "2026") === undefined, "two folders with this own name: none of them")
                  check(shell.rowNamed(rows, "Home")?.folder === "Home", "a path comes before an own name")
                  test.window.showMaximized()
              } },
            { what: "the window is maximized", until: () => test.ready() && test.window.visibility === Window.Maximized,
              then: () => test.closeWindow() },
            { what: "the old window is gone, a new one opens", until: () => test.closed === null, then: () => test.openWindow() },
            { what: "the window restores maximized", until: () => test.ready(),
              then: () => {
                  check(test.window.visibility === Window.Maximized, "restore a maximized window")
                  test.hideWindow()
              } },
            { what: "a hidden maximized window comes back", until: () => !test.window.visible, then: () => test.activateWindow() },
            { what: "the window opens maximized", until: () => test.window.visible,
              then: () => {
                  check(test.window.visibility === Window.Maximized,
                        "open a hidden maximized window maximized, got " + test.window.visibility)
                  test.hideWindow()
              } },
            { what: "the tray opens the hidden maximized window", until: () => !test.window.visible, then: () => test.window.bringToFront() },
            { what: "the window opens maximized from the tray", until: () => test.window.visible,
              then: () => {
                  check(test.window.visibility === Window.Maximized,
                        "the tray opens a hidden maximized window maximized, got " + test.window.visibility)
                  test.window.showMinimized()
              } },
            { what: "a minimized window comes back", until: () => test.window.visibility === Window.Minimized, then: () => test.activateWindow() },
            { what: "the minimized window opens maximized", until: () => test.window.visibility !== Window.Minimized,
              then: () => {
                  check(test.window.visibility === Window.Maximized,
                        "open a minimized maximized window maximized, got " + test.window.visibility)
                  test.window.showNormal()
              } },
            { what: "the window is in the normal state", until: () => test.window.visibility === Window.Windowed,
              then: () => test.hideWindow() },
            { what: "a hidden normal window comes back", until: () => !test.window.visible, then: () => test.activateWindow() },
            { what: "the window opens in the normal state", until: () => test.window.visible,
              then: () => check(test.window.visibility === Window.Windowed,
                                "open a hidden normal window in the normal state, got " + test.window.visibility) },
        ]
    }
}
