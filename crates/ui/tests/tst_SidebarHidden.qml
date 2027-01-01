import QtQuick
import QtQuick.Templates as T
import QtTest
import Hyperbox.Ui
import "support"

// Run by crates/app/tests/qml.rs. The hidden folders of an account are behind one quiet line in the
// panel; the menu of a folder, by the mouse and by the keys, hides it or shows it again.
Item {
    id: test
    width: 700
    height: 900
    readonly property bool busy: driver.busy

    // ---- One account, as `Mailboxes.json` gives it. [the way to the folder, its unread mail]
    readonly property var ways: [["Clients", 0], ["Clients/North", 2], ["Clients/Old deals", 5], ["Projects", 0],
        ["Projects/Site", 0], ["Receipts", 4], ["Taxes", 3]]
    property var hidden: ["Clients/Old deals", "Receipts"]
    // The provider can hide a folder.
    property bool hides: true
    function idOf(way) { return 100 + ways.findIndex(([other]) => other === way) }
    function rowsOf(hidden) {
        const box = (key, label) => ({ key, id: -1, folder: "", path: [label], label, icon: key, depth: 0, count: 0, parent: "",
            holdsMail: true, hidden: false, menu: [] })
        return [box("inbox", "Inbox"), box("trash", "Trash")].concat(ways.map(([way, count]) => {
            const path = way.split("/"), off = hidden.includes(way)
            return { key: "", id: idOf(way), folder: way, path, label: path[path.length - 1], icon: "folder", depth: path.length - 1,
                count, parent: path.length > 1 ? String(idOf(path[0])) : "", holdsMail: true, hidden: off,
                menu: hides ? [{ id: off ? "show" : "hide", folders: [idOf(way)] }] : [] }
        }))
    }
    property var groups: ({ 1: true })
    property var open: ({ 1: { inbox: true } })
    function set(account, keys, on) {
        const now = Object.assign({}, open[account])
        for (const key of keys) {
            if (on) now[key] = true
            else delete now[key]
        }
        open = Object.assign({}, open, { [account]: now })
    }
    // What the app does for a command, and for its Undo.
    property var commands: []
    function change(way, off) {
        panel.asked = { account: 1, key: String(idOf(way)), hidden: off }
        hidden = off ? hidden.concat(way) : hidden.filter(other => other !== way)
    }

    TextInput { id: list; objectName: "list"; x: 400 }
    Item {
        id: frame
        width: 250
        height: parent.height
        Sidebar {
            id: panel
            anchors.fill: parent
            accounts: [
                { id: 1, name: "Work", tone: 3, address: "work@example.com", new: 2, unread: 7, listed: true, rows: test.rowsOf(test.hidden), open: test.groups[1] ?? false },
                { id: 2, name: "Home", tone: 1, address: "home@example.com", new: 0, unread: 0, listed: true, rows: test.rowsOf([]).slice(0, 4), open: false }]
            openFolders: test.open
            scopeAccount: 1
            selectedAccount: 1
            onAccountToggled: (index, open) => { test.groups = Object.assign({}, test.groups, { [index + 1]: open }) }
            onBranchToggled: (account, keys, open) => test.set(account, keys, open)
            onFolderCommand: (account, row, command) => {
                test.commands.push([account, row.folder, command.id, command.folders].join(" "))
                test.change(row.folder, command.id === "hide")
            }
            onMailboxActivated: (account, key, folder) => {
                selectedAccount = account
                selectedKey = key
                selectedFolder = folder?.id ?? -1
            }
        }
    }

    // ---- What a person sees.
    function all(item, match, out = []) {
        if (!item.visible) return out
        if (match(item)) out.push(item)
        for (const child of item.children) all(child, match, out)
        return out
    }
    readonly property var tree: all(panel, item => item.places !== undefined)[0] ?? null
    function calm() { return tree !== null && !tree.stale && tree.moving === null }
    function lines() {
        return all(panel, item => item.line !== undefined && item.turn !== undefined && item.parent.run >= 0)
            .map(item => ({ text: item.text, lead: (item.lead ?? []).join("/"), count: item.count, y: item.mapToItem(test, 0, 0).y, item }))
            .sort((a, b) => a.y - b.y)
    }
    function names(from = "") {
        const all = lines().map(line => (line.lead ? line.lead + "/" : "") + line.text)
        return all.slice(from ? all.indexOf(from) : 0).join(" ")
    }
    function line(text) { return lines().find(line => line.text === text) ?? null }
    function folder(text) { return line(text)?.item ?? null }
    function arrow(text) { return all(folder(text), item => item.objectName === "sidebarArrow")[0] ?? null }
    function click(item) { events.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1) }
    function rightClick(text) { events.mouseClick(folder(text), 40, 15, Qt.RightButton, Qt.NoModifier, -1) }
    function key(code, modifiers = Qt.NoModifier) { events.keyClick(code, modifiers, -1) }
    function focused() { return lines().find(line => line.item.activeFocus)?.text ?? "" }
    // The items of the open menu, [] when there is none.
    function items() { return all(test.T.Overlay.overlay, item => item.triggered !== undefined && item.checkable !== undefined) }
    function menu() { return items().map(item => item.text + (item.checkable ? item.checked ? " on" : " off" : "")).join() }
    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }

    TestEvent { id: events }
    StepDriver {
        id: driver
        steps: [
            { what: "the hidden folders are behind one line at the end", until: () => calm() && lines().length > 0, then: () => {
                list.forceActiveFocus()
                is(names(), "Inbox Trash Clients Projects Taxes Show 2 hidden folders", "the lines")
                is(line("Show 2 hidden folders").count, 0, "the line has no number")
                panel.countUnread = true
            } },
            { what: "no closed folder counts the unread mail of a hidden one", until: () => line("Clients").count > 0, then: () => {
                is(line("Clients").count, 2, "North, without Old deals")
                click(arrow("Clients"))
            } },
            { what: "an open folder does not show its hidden one", until: calm, then: () => {
                is(names("Clients"), "Clients North Projects Taxes Show 2 hidden folders", "the lines")
                click(folder("Show 2 hidden folders"))
            } },
            { what: "a click opens the block, each folder with its way", until: calm, then: () => {
                is(names("Taxes"), "Taxes Hidden folders Clients/Old deals Receipts", "the lines")
                is(line("Receipts").count, 0, "a hidden folder has no number")
                is(folder("Old deals").spoken, "Clients, Old deals", "the screen reader's name")
                is(Object.keys(open[1]).sort().join(), idOf("Clients") + ",hidden,inbox", "what stays open")
                click(folder("Receipts"))
            } },
            { what: "a hidden folder opens", until: () => panel.selectedFolder === idOf("Receipts"), then: () => click(arrow("Hidden folders")) },
            { what: "the open folder keeps its row under the closed line", until: calm, then: () => {
                is(names("Taxes"), "Taxes Show 2 hidden folders Receipts", "the lines")
                is(folder("Receipts").current, true, "it is still the open folder")
                rightClick("Receipts")
            } },

            // The menu by the mouse.
            { what: "the menu of a hidden folder", until: () => items().length > 0, then: () => {
                is(menu(), "Show folder", "the menu")
                is(panel.folderMenuOpen, true, "the panel has a menu open")
                is(folder("Receipts").isMenuOpen, true, "its row stays marked")
                click(items()[0])
            } },
            { what: "the folder is at its old place", until: () => calm() && items().length === 0, then: () => {
                is(commands.join(), "1 Receipts show " + idOf("Receipts"), "the command")
                is(names("Projects"), "Projects Receipts Taxes Show 1 hidden folder", "the lines")
                is(folder("Receipts").current, true, "it is still the open folder")
                is(list.activeFocus, true, "the mouse leaves the keys with the list")
                panel.selectedFolder = idOf("Taxes")
                rightClick("Receipts")
            } },
            { what: "the menu of a folder", until: () => items().length > 0, then: () => {
                is(menu(), "Hide folder", "the menu")
                click(items()[0])
            } },
            { what: "the folder goes", until: () => calm() && items().length === 0, then: () => {
                is(commands[1], "1 Receipts hide " + idOf("Receipts"), "the command")
                is(names("Projects"), "Projects Taxes Show 2 hidden folders", "the lines, with the block closed")
                is(list.activeFocus, true, "the keys stay with the list")
                // Undo, from the toast.
                change("Receipts", false)
            } },
            { what: "Undo brings it back", until: calm, then: () => {
                is(names("Projects"), "Projects Receipts Taxes Show 1 hidden folder", "the lines")
                rightClick("Inbox")
                is(menu(), "", "the Inbox has no menu")
                rightClick("Show 1 hidden folder")
            } },
            { what: "the menu of the line", until: () => items().length > 0, then: () => {
                is(menu(), "Show hidden folders off", "the menu")
                click(items()[0])
            } },
            { what: "it opens the block", until: () => calm() && items().length === 0, then: () => {
                is(names("Hidden folders"), "Hidden folders Clients/Old deals", "the lines")
                is(list.activeFocus, true, "the keys stay with the list")
            } },

            // The keys.
            { what: "the menu key on the row with the focus", then: () => {
                panel.focusCurrent()
                is(focused(), "Taxes", "the open folder")
                key(Qt.Key_Down)
                key(Qt.Key_Down)
                is(focused(), "Old deals", "the folder in the block")
                key(Qt.Key_Menu)
            } },
            { what: "opens its menu", until: () => items().length > 0, then: () => {
                is(menu(), "Show folder", "the menu")
                is(items()[0].activeFocus, true, "the first command has the focus")
                key(Qt.Key_Escape)
            } },
            { what: "Escape gives the focus back with its ring", until: () => items().length === 0, then: () => {
                is(focused(), "Old deals", "the focus")
                is(folder("Old deals").visualFocus, true, "the ring")
                rightClick("Taxes")
            } },
            { what: "a menu of the mouse, with the keys in the panel", until: () => items().length > 0, then: () => key(Qt.Key_Escape) },
            { what: "takes them to its row", until: () => items().length === 0, then: () => {
                is(focused(), "Taxes", "the focus")
                key(Qt.Key_Down)
                key(Qt.Key_Down)
                key(Qt.Key_F10, Qt.ShiftModifier)
            } },
            { what: "Shift+F10 and Enter", until: () => items().length > 0, then: () => key(Qt.Key_Return) },
            { what: "no hidden folder is left, so the line goes", until: () => calm() && items().length === 0, then: () => {
                is(names("Clients"), "Clients North Old deals Projects Receipts Taxes", "the lines")
                is(focused(), "Old deals", "the focus goes with the folder")
                key(Qt.Key_Menu)
            } },
            { what: "the keys hide it again", until: () => items().length > 0, then: () => key(Qt.Key_Return) },
            { what: "the block was open", until: () => calm() && items().length === 0, then: () => {
                is(names("Clients"), "Clients North Projects Receipts Taxes Hidden folders Clients/Old deals", "the lines")
                is(focused(), "Projects", "the focus")
                change("Clients/North", true)
            } },
            { what: "a folder whose folders are all hidden has no arrow", until: calm, then: () => {
                is(names("Clients"), "Clients Projects Receipts Taxes Hidden folders Clients/North Clients/Old deals", "the lines")
                is(arrow("Clients"), null, "the arrow")
                panel.scopeAccount = -1
            } },

            // All accounts.
            { what: "the menu of an account", until: () => calm() && folder("Work") !== null, then: () => {
                is(names("Taxes"), "Taxes Hidden folders Clients/North Clients/Old deals Home", "the lines")
                is(line("Work").count, 7, "the unread mail of the account, without the hidden folders")
                rightClick("Work")
            } },
            { what: "has the hidden folders with a check", until: () => items().length > 0, then: () => {
                is(menu(), "Show hidden folders on,Open all groups,Close all groups", "the menu")
                click(items()[0])
            } },
            { what: "closes the block", until: () => calm() && items().length === 0, then: () => {
                is(names("Taxes"), "Taxes Show 2 hidden folders Home", "the lines")
                click(folder("Work"))
            } },
            { what: "the account closes", until: () => calm() && folder("Receipts") === null, then: () => rightClick("Work") },
            { what: "its menu", until: () => items().length > 0, then: () => {
                is(menu(), "Show hidden folders off,Open all groups,Close all groups", "the menu")
                click(items()[0])
            } },
            { what: "opens the account and the block", until: () => calm() && items().length === 0, then: () => {
                is(names("Taxes"), "Taxes Hidden folders Clients/North Clients/Old deals Home", "the lines")
                rightClick("Home")
            } },
            { what: "an account without hidden folders", until: () => items().length > 0, then: () => {
                is(menu(), "Open all groups,Close all groups", "the menu")
                key(Qt.Key_Escape)
            } },

            // A small window: a folder that is back comes on screen, and a hide leaves the scroll.
            { what: "a low panel", until: () => items().length === 0, then: () => {
                frame.height = 220
                panel.scopeAccount = 1
                panel.selectedKey = "inbox"
                panel.selectedFolder = -1
            } },
            { what: "at its top", until: () => calm() && folder("Inbox") !== null, then: () => change("Taxes", true) },
            { what: "without its last folder", until: calm, then: () => change("Taxes", false) },
            { what: "a folder that is back shows", until: calm, then: () => {
                const row = folder("Taxes")
                check(row && row.mapToItem(frame, 0, row.height).y <= frame.height && row.mapToItem(frame, 0, 0).y >= 0, "Taxes is on screen")
            } },

            // A hidden folder around one that shows.
            { what: "Clients is hidden, North is not", then: () => {
                frame.height = 900
                hidden = ["Clients"]
            } },
            { what: "it stays around North, and is in the block too", until: () => calm() && folder("Old deals") !== null, then: () => {
                is(names("Inbox"), "Inbox Trash Clients North Old deals Projects Receipts Taxes Hidden folders Clients", "the lines")
                hidden = ["Clients/Old deals"]
                set(1, ["hidden"], false)
            } },

            // Letters.
            { what: "a typed name", until: () => calm() && line("Show 1 hidden folder") !== null, then: () => {
                panel.focusCurrent()
                for (const letter of [Qt.Key_O, Qt.Key_L, Qt.Key_D]) key(letter)
            } },
            { what: "finds a hidden folder and opens the block", until: () => calm() && focused() === "Old deals", then: () => {
                is(names("Hidden folders"), "Hidden folders Clients/Old deals", "the lines")
                key(Qt.Key_Escape)
            } },

            // A provider that hides nothing.
            { what: "without the provider's support", then: () => {
                frame.height = 900
                hidden = []
                hides = false
            } },
            { what: "no row has a menu", until: () => calm() && folder("Receipts") !== null, then: () => {
                is(names("Projects"), "Projects Receipts Taxes", "no line")
                rightClick("Receipts")
                is(menu(), "", "the menu")
                is(panel.folderMenuOpen, false, "no menu is open")
            } }
        ]
    }
}
