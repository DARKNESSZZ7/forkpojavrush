// env: QSG_USE_SIMPLE_ANIMATION_DRIVER=1
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The folder tree in the app: the open folders are the same after a
// restart, by the folder's id, and after a time without the account's folder list; a folder that the command palette opens shows its row; G then F goes
// to the folders at each window width; and in a narrow window a folder opens its list and leaves the
// tree as it was. tst_SidebarTree.qml has each click and key of the panel itself.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.item?.shell ?? null

    // Changes to the store's rows of Work, by the server's id: { label } or null for no row.
    property var changes: ({})
    // The store has no folder list of Work: only the mailboxes are left.
    property bool unlisted: false
    readonly property var stored: JSON.parse(boxes.json)
    readonly property var work: stored.accounts.find(a => a.name === "Work") ?? null
    readonly property var nav: Object.assign({}, stored, { accounts: stored.accounts.map(a => a !== work ? a : Object.assign({}, a, {
        listed: !unlisted, rows: a.rows.filter(r => !unlisted || r.key !== "").filter(r => changes[r.remoteId] !== null).map(r => Object.assign({}, r, changes[r.remoteId])) })) })
    function idOf(remoteId) { return work?.rows.find(r => r.remoteId === remoteId)?.id ?? -1 }
    readonly property real clients: idOf("Label_2")
    readonly property real north: idOf("Label_3")
    readonly property real signed: idOf("Label_8")
    property real scrolled: 0

    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }
    function all(item, match, out = []) {
        if (!item || !item.visible) return out
        if (match(item)) out.push(item)
        for (const child of item.children) all(child, match, out)
        return out
    }
    // The panel over the list is in a popup, the others are in the shell.
    function tree() {
        const places = [shell, ...Window.window.contentItem.children.filter(c => c !== test)]
        for (const place of places) {
            const found = all(place, item => item.places !== undefined && item.lines !== undefined)[0]
            if (found) return found
        }
        return null
    }
    function lines() {
        return all(tree(), item => item.line !== undefined && item.turn !== undefined && item.parent.run >= 0)
            .sort((a, b) => a.parent.y - b.parent.y)
    }
    function names() { return lines().filter(item => item.modelData?.folder).map(item => (item.lead.length ? item.lead.join("/") + "/" : "") + item.text).join(" ") }
    function row(text) { return lines().find(item => item.text === text) ?? null }
    function current() { return lines().find(item => item.current)?.text ?? "" }
    function focused() { return lines().find(item => item.activeFocus)?.text ?? "" }
    function calm() { return shell !== null && tree() !== null && !tree().stale && tree().moving === null }
    // On the icon: the arrow of a narrow window is wide.
    function tap(text) { events.mouseClick(row(text), 18, 15, Qt.LeftButton, Qt.NoModifier, -1) }
    function arrow(text) {
        const hit = all(row(text), item => item.objectName === "sidebarArrow")[0]
        events.mouseClick(hit, hit.width / 2, 15, Qt.LeftButton, Qt.NoModifier, -1)
    }
    function key(code, modifiers = Qt.NoModifier) { events.keyClick(code, modifiers, -1) }
    function type(text) { for (const letter of text) events.keyClickChar(letter, Qt.NoModifier, -1) }
    function goFolders() { key(Qt.Key_G); key(Qt.Key_F) }
    function listed(text) { return shell.mailboxTitle === text && !shell.threads.folderLoading }

    TestEvent { id: events }
    Mailboxes { id: boxes }
    // The app closes and starts again: its settings file and its store stay.
    Loader {
        id: workspace
        anchors.fill: parent
        sourceComponent: RailedShell {
            Component.onCompleted: {
                shell.sidebarExpanded = true
                shell.nav = Qt.binding(() => test.nav)
            }
        }
    }

    StepDriver {
        id: driver
        windows: shell?.readerWindows ?? []
        timeout: 4000
        steps: [
            { what: "three accounts", until: () => shell !== null && shell.nav.accounts.length === 3 && test.signed >= 0, then: () => {
                // No open folder from a run before this one.
                shell.setBranches(test.work.id, Object.keys(shell.openFolders[test.work.id]), false)
                shell.openAccounts = {}
                shell.goAccount(test.stored.accounts.indexOf(test.work))
            } },
            { what: "Work, with every folder closed", until: () => calm() && names() === "Clients Invoices Projects Travel", then: () => tap("Clients") },
            { what: "a click opens the list and the branch", until: () => calm() && names() === "Clients North Invoices Projects Travel" && listed("Clients"), then: () => {
                is(shell.listPane.titlePath.join("/"), "Clients", "the way in the title")
                arrow("Projects")
            } },
            { what: "two open branches", until: () => calm() && names() === "Clients North Invoices Projects Website Travel", then: () => {
                is(shell.mailboxTitle, "Clients", "the list of a folder without mail does not open")
                test.unlisted = true
            } },
            { what: "no folder list", until: () => calm() && names() === "", then: () => {
                is(shell.folderId, test.clients, "the open folder stays")
                test.unlisted = false
            } },
            { what: "the list comes back with the same open branches", until: () => calm() && names() === "Clients North Invoices Projects Website Travel", then: () => {
                is(current(), "Clients", "the open folder")
                workspace.active = false
            } },
            { what: "the app is closed", until: () => shell === null, then: () => {
                // Another device gave Clients a new name and deleted Projects.
                test.changes = { Label_2: { label: "Customers", path: ["Customers"] }, Label_9: null, Label_10: null }
                workspace.active = true
            } },
            { what: "the same folders are open after a restart", until: () => shell !== null && shell.nav.accounts.length === 3, then: () => shell.goAccount(test.stored.accounts.indexOf(test.work)) },
            { what: "by id, so also the renamed one", until: () => calm() && names() === "Customers North Invoices Travel", then: () => {
                is(Object.keys(shell.openFolders[test.work.id]).join(), String(test.clients), "the deleted folder is forgotten")
                test.changes = {}
                shell.setBranches(test.work.id, [String(test.clients)], false)
                shell.listPane.listView.forceActiveFocus()
                key(Qt.Key_K, Qt.ControlModifier)
            } },

            // A folder that something else opens.
            { what: "the command palette", until: () => calm() && names() === "Clients Invoices Projects Travel" && workspace.item.commandPalette.visible, then: () => type("signed") },
            { what: "it finds the folder", until: () => workspace.item.commandPalette.items.some(i => i.label.includes("Signed")), then: () => key(Qt.Key_Return) },
            { what: "each folder around it is open, and its row shows", until: () => calm() && listed("Signed") && current() === "Signed" && !workspace.item.commandPalette.visible, then: () => {
                is(names(), "Clients North 2026 Contracts Renewals Renewals/Q1 Q1/Signed Invoices Projects Travel", "the lines")
                is(shell.listPane.titlePath.join("/"), "Clients/North/Contracts/Renewals/Q1/Signed", "the way in the title")
                shell.listPane.listView.forceActiveFocus()
                goFolders()
            } },

            // G then F, and Esc back to the list.
            { what: "G then F goes to the open folder", until: () => focused() === "Signed", then: () => {
                key(Qt.Key_Escape)
                is(shell.listPane.listView.activeFocus, true, "Esc goes back to the list")
                shell.chooseAccount(-1)
                shell.openAccounts = {}
                goFolders()
            } },
            { what: "all accounts", until: () => calm() && focused() === "Unified Inbox", then: () => type("tra") },
            { what: "letters find a folder in a closed group", until: () => calm() && focused() === "Travel", then: () => {
                key(Qt.Key_Escape)
                key(Qt.Key_Escape)
                shell.goAccount(test.stored.accounts.indexOf(test.work))
                shell.go(test.work.id, "", test.work.rows.find(row => row.id === test.signed))
            } },
            { what: "Signed again", until: () => calm() && listed("Signed") && current() === "Signed", then: () => {
                shell.listPane.listView.forceActiveFocus()
                shell.sidebarExpanded = false
            } },
            { what: "a closed panel", until: () => !shell.panelShown, then: () => goFolders() },
            { what: "opens for it", until: () => shell.panelShown && focused() === "Signed", then: () => {
                key(Qt.Key_Escape)
                test.width = 1000
            } },
            { what: "a window with the panel over the list", until: () => !shell.docked && !shell.compact && !shell.panelShown, then: () => {
                shell.listPane.listView.forceActiveFocus()
                goFolders()
            } },
            { what: "the panel opens over the list", until: () => shell.panelShown && calm() && focused() === "Signed", then: () => arrow("North") },
            { what: "an arrow leaves it there", until: () => calm() && names() === "Clients North Contracts/Renewals/Q1/Signed Invoices Projects Travel", then: () => {
                is(shell.panelShown, true, "the panel is open")
                is(shell.mailboxTitle, "Signed", "the same list")
                tap("Projects")
            } },
            { what: "a folder without mail too", until: () => calm() && names().endsWith("Projects Website Travel"), then: () => {
                is(shell.panelShown, true, "the panel is open")
                tap("North")
            } },
            { what: "a folder opens its list and the panel goes", until: () => listed("North") && !shell.panelShown, then: () => {
                is(shell.openFolders[test.work.id][test.north], undefined, "its branch stays closed")
                test.width = 800
            } },

            // The narrow window: the folders are a page before the list.
            { what: "a narrow window", until: () => shell.compact && shell.page === 1, then: () => {
                shell.listPane.listView.forceActiveFocus()
                goFolders()
            } },
            { what: "the page of the folders", until: () => shell.page === 0 && calm() && focused() === "North", then: () => {
                is(names(), "Clients North Invoices Projects Website Travel", "the same branches")
                tap("Clients")
            } },
            { what: "a folder opens the page of its list", until: () => shell.page === 1 && listed("Clients"), then: () => shell.toggleSidebar() },
            { what: "back to the folders", until: () => shell.page === 0 && calm(), then: () => {
                is(names(), "Clients North Invoices Projects Website Travel", "the same branches")
                tap("North")
            } },
            { what: "a closed folder opens its list too", until: () => shell.page === 1 && listed("North"), then: () => shell.toggleSidebar() },
            { what: "its branch is closed", until: () => shell.page === 0 && calm() && current() === "North", then: () => {
                is(names(), "Clients North Invoices Projects Website Travel", "the same branches")
                arrow("Clients")
            } },
            { what: "the arrow stays on the page, and the open folder has its own row", until: () => calm() && names() === "Clients North Invoices Projects Website Travel" && row("North").lead.length === 0 && !shell.openFolders[test.work.id][test.clients], then: () => {
                is(shell.page, 0, "the page of the folders")
                tap("North")
            } },
            { what: "that row opens its list", until: () => shell.page === 1 && listed("North"), then: () => shell.toggleSidebar() },
            { what: "and leaves the parent closed", until: () => shell.page === 0 && calm(), then: () => {
                is(shell.openFolders[test.work.id][test.clients], undefined, "Clients is closed")
                arrow("Clients")
                test.height = 400
            } },
            { what: "a panel that scrolls", until: () => calm() && tree().flickable.contentHeight > tree().flickable.height, then: () => {
                test.scrolled = tree().flickable.contentHeight - tree().flickable.height
                tree().flickable.contentY = test.scrolled
            } },
            { what: "the end of the panel", until: () => row("Travel") !== null, then: () => tap("Invoices") },
            { what: "the list of Invoices", until: () => shell.page === 1 && listed("Invoices"), then: () => shell.toggleSidebar() },
            { what: "the folders again", until: () => shell.page === 0 && calm() && current() === "Invoices", then: () => {
                is(tree().flickable.contentY, test.scrolled, "the same place in the panel")
                shell.setBranches(test.work.id, Object.keys(shell.openFolders[test.work.id]), false)
            } }
        ]
    }
}
