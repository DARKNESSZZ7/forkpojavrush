import QtQuick
import QtTest
import Hyperbox.Ui
import "support"

// Run by crates/app/tests/qml.rs. The folders in the panel are a tree: an arrow, a click and the
// keys open and close a folder, a closed one keeps the open folder in sight, the numbers follow
// "Sidebar counts", and a new folder list of the server waits while the pointer is in the panel.
Item {
    id: test
    width: 700
    height: 900
    readonly property bool busy: driver.busy

    // ---- Two accounts, as `Mailboxes.json` gives them.
    // [the way to the folder, its unread mail, true when it holds no mail of its own]
    property var work: [
        ["Clients", 0], ["Clients/North", 2], ["Clients/North/Contracts", 1], ["Clients/North/Contracts/2026", 0],
        ["Clients/North/Contracts/2026/Q1", 0], ["Clients/North/Contracts/2026/Q1/Signed", 4],
        ["Clients/South", 0], ["École", 0], ["Projects", -1, true], ["Projects/New website", 0], ["Taxes", 3]]
    // The folders' ids; changed in place, so no binding runs again.
    readonly property var ids: ({})
    property bool listed: true
    // The folder that the provider did not open.
    property string shut
    function idOf(way) { return ids[way] ?? (ids[way] = 100 + Object.keys(ids).length) }
    function rowsOf(ways) {
        const boxes = [["inbox", "Inbox"], ["trash", "Trash"]].map(([key, label]) =>
            ({ key, id: -1, folder: "", path: [label], label, icon: key, depth: 0, count: 0, parent: "", holdsMail: true }))
        const own = ways.map(([way, count, bare]) => {
            const path = way.split("/")
            const around = path.slice(0, -1)
            const box = around.length === 1 ? { Inbox: "inbox", Trash: "trash" }[around[0]] : undefined
            return { key: "", id: idOf(way), folder: way, path, label: path[path.length - 1], icon: "folder", depth: around.length,
                count, parent: box ?? (around.length ? String(idOf(around.join("/"))) : ""), holdsMail: !bare,
                problem: way === test.shut ? "Example did not open this folder" : "" }
        })
        const inside = box => own.filter(row => row.folder.startsWith(box + "/"))
        return [boxes[0], ...inside("Inbox"), boxes[1], ...inside("Trash"),
            ...own.filter(row => !row.folder.startsWith("Inbox/") && !row.folder.startsWith("Trash/"))]
    }
    readonly property var workRows: listed ? rowsOf([["Inbox/Rules", 5], ["Trash/Old", 6]].concat(work)) : rowsOf([])
    readonly property var homeRows: rowsOf([["Trips", 0]])
    property var groups: ({ 1: true })
    property var open: ({ 1: { inbox: true }, 2: { inbox: true } })

    // What the panel said, in order.
    property var chosen: []
    function set(account, keys, on) {
        const now = Object.assign({}, open[account])
        for (const key of keys) {
            if (on) now[key] = true
            else delete now[key]
        }
        open = Object.assign({}, open, { [account]: now })
    }

    // The list has the focus, as in the app.
    TextInput { id: list; objectName: "list"; x: 400; focus: true }
    Item {
        width: 250
        height: parent.height
        Sidebar {
            id: panel
            anchors.fill: parent
            accounts: [
                { id: 1, name: "Work", tone: 3, address: "work@example.com", new: 2, unread: 7, listed: test.listed, rows: test.workRows, open: test.groups[1] ?? false },
                { id: 2, name: "Home", tone: 1, address: "home@example.com", new: 0, unread: 0, listed: true, rows: test.homeRows, open: test.groups[2] ?? false }]
            openFolders: test.open
            scopeAccount: 1
            selectedAccount: 1
            onAccountToggled: (index, open) => { test.groups = Object.assign({}, test.groups, { [index + 1]: open }) }
            onBranchToggled: (account, keys, open) => test.set(account, keys, open)
            onMailboxActivated: (account, key, folder) => {
                test.chosen.push(folder ? folder.folder : key)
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
    // No branch is on its way.
    function calm() { return tree !== null && !tree.stale && tree.moving === null }
    // The lines on screen from the top, without the rows that go, as { text, lead, count, strong, item }.
    function lines() {
        return all(panel, item => item.line !== undefined && item.turn !== undefined && item.parent.run >= 0)
            .map(item => ({ text: item.text, lead: (item.lead ?? []).join("/"), count: item.count, strong: item.unread ?? item.strong,
                x: item.leftPadding, y: item.mapToItem(test, 0, 0).y, item }))
            .sort((a, b) => a.y - b.y)
    }
    function names(from = "") {
        const all = lines().map(line => (line.lead ? line.lead + "/" : "") + line.text)
        return all.slice(from ? all.indexOf(from) : 0).join(" ")
    }
    function line(text) { return lines().find(line => line.text === text) ?? null }
    function folder(text) { return line(text)?.item ?? null }
    function arrow(text) { return all(folder(text), item => item.objectName === "sidebarArrow")[0] ?? null }
    function click(item, modifiers = Qt.NoModifier) { events.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, modifiers, -1) }
    // On the icon, away from the wide arrow.
    function tap(text) { events.mouseClick(folder(text), 18, 15, Qt.LeftButton, Qt.NoModifier, -1) }
    function key(code, modifiers = Qt.NoModifier) { events.keyClick(code, modifiers, -1) }
    function type(text) { for (const letter of text) events.keyClickChar(letter, Qt.NoModifier, -1) }
    // The name of the line with the focus, "" when the panel does not have it.
    function focused() { return lines().find(line => line.item.activeFocus)?.text ?? "" }
    function check(ok, what) { if (!ok) driver.fail(what) }
    function is(got, wanted, what) { check(got === wanted, what + ": wanted \"" + wanted + "\", got \"" + got + "\"") }
    function away() { events.mouseMove(test, 600, 500, -1, Qt.NoButton, Qt.NoModifier) }
    function without(way) { return work.filter(([other]) => other !== way && !other.startsWith(way + "/")) }

    TestEvent { id: events }
    // Undo, as the page and as the panel ask for it.
    property int undone: 0
    KeyAction { action: "app.undo"; enabled: panel.undoOffered; onActivated: ++test.undone }
    Connections {
        target: panel
        function onUndoAsked() { ++test.undone }
    }
    readonly property string closed: "Clients École Projects Taxes"
    StepDriver {
        id: driver
        steps: [
            { what: "at the first start only the Inbox is open", until: () => tree && lines().length > 0, then: () => {
                is(names(), "Inbox Rules Trash " + closed, "the lines")
                check(arrow("Clients") && !arrow("Taxes") && !arrow("École"), "only a folder with folders inside has an arrow")
                is(names().includes("Old"), false, "the folders in Trash")
                list.forceActiveFocus()
                click(folder("Clients"))
            } },
            { what: "a click shows the mail and opens the branch", then: () => {
                is(chosen.join(), "Clients", "the choice")
                is(names("Clients"), "Clients North South École Projects Taxes", "the lines")
                is(list.activeFocus, true, "the list keeps the focus")
                click(folder("Clients"))
            } },
            { what: "a second click does not close it", then: () => {
                is(names("Clients"), "Clients North South École Projects Taxes", "the lines")
                chosen = []
                click(arrow("Clients"))
            } },
            { what: "the arrow closes it and shows no other mail", then: () => {
                is(names("Clients"), closed, "the lines")
                is(chosen.length, 0, "choices")
                click(arrow("Clients"), Qt.AltModifier)
            } },
            { what: "Alt opens everything inside", then: () => {
                is(names("Clients"), "Clients North Contracts 2026 2026/Q1 Q1/Signed South École Projects Taxes", "the lines")
                const at = ["Clients", "North", "Contracts", "2026", "Q1", "Signed"].map(name => line(name).x - line("Clients").x)
                is(at.join(), "0,16,32,48,48,48", "the indent, at most of four levels")
                is(folder("Signed").spoken, "Clients, North, Contracts, 2026, Q1, Signed", "the screen reader's name")
                is(folder("Signed").tip, "Clients › North › Contracts › 2026 › Q1 › Signed", "the tooltip")
                click(folder("Signed"))
            } },
            { what: "a click on a folder far inside", then: () => {
                is(folder("Signed").current, true, "Signed is the open folder")
                click(arrow("Contracts"))
            } },
            { what: "a closed branch keeps the row of the open folder", then: () => {
                is(names("Clients"), "Clients North Contracts 2026/Q1/Signed South École Projects Taxes", "the lines")
                is(folder("Signed").current, true, "Signed is still selected")
                click(arrow("Clients"))
            } },
            { what: "one row, also behind more closed folders", then: () => {
                is(names("Clients"), "Clients North/Contracts/2026/Q1/Signed École Projects Taxes", "the lines")
                const row = folder("Signed")
                const name = all(row, item => item.text === "Signed" && item.elide !== undefined)[0]
                check(name && !name.truncated && name.mapToItem(row, name.implicitWidth, 0).x <= row.width, "a long way leaves the name its room")
                click(arrow("Clients"), Qt.AltModifier)
            } },
            { what: "Alt opens it whole again", then: () => {
                is(names("Clients"), "Clients North Contracts 2026 2026/Q1 Q1/Signed South École Projects Taxes", "the lines")
                click(arrow("Clients"), Qt.AltModifier)
            } },
            { what: "Alt closes everything inside", then: () => {
                is(Object.keys(open[1]).join(), "inbox", "the open folders")
                panel.selectedFolder = idOf("Taxes")
            } },
            { what: "another folder opens: the row behind the closed one goes", until: () => names("Clients") === closed, then: () => {
                // A folder without mail of its own.
                chosen = []
                click(folder("Projects"))
            } },
            { what: "a click on a folder without mail opens it", then: () => {
                is(names("Projects"), "Projects New website Taxes", "the lines")
                click(folder("Projects"))
            } },
            { what: "and closes it", then: () => {
                is(names("Projects"), "Projects Taxes", "the lines")
                is(chosen.length, 0, "it is never the open folder")
                is(folder("Taxes").current, true, "the open folder stays")
            } },

            // The numbers.
            { what: "New mail: only the Inbox has a number", then: () => {
                is(lines().filter(line => line.count > 0).map(line => line.text + line.count).join(), "Inbox2", "the numbers")
                is(lines().filter(line => line.strong).map(line => line.text).join(), "Inbox,Rules,Trash,Clients,Taxes", "the bold names")
                panel.countUnread = true
            } },
            { what: "Unread: a closed folder counts what is inside", until: () => line("Clients").count > 0, then: () => {
                is(lines().filter(line => line.count > 0).map(line => line.text + line.count).join(), "Inbox7,Rules5,Clients7,Taxes3",
                    "the numbers, none in Trash")
                is(folder("Clients").countWords, "7 unread inside", "the words")
                click(arrow("Clients"))
            } },
            { what: "an open folder counts its own mail", then: () => {
                is(line("Clients").count + " " + line("North").count, "0 7", "Clients and the closed North")
                is(line("Clients").strong, false, "an open folder without unread mail of its own is not bold")
                click(arrow("Clients"))
                click(arrow("Trash"))
            } },
            { what: "the folders in Trash", then: () => {
                is(line("Trash").count, 0, "Trash has no number")
                is(names("Trash"), "Trash Old " + closed, "the lines")
                click(arrow("Trash"))
                panel.scopeAccount = -1
            } },
            { what: "All accounts: the groups", until: () => folder("Work") !== null, then: () => {
                is(names("Work"), "Work Inbox Rules " + closed + " Home", "the lines")
                click(folder("Work"))
            } },
            { what: "a closed group keeps the open folder and counts the account", then: () => {
                is(names("Work"), "Work Taxes Home", "the lines")
                is(line("Work").count, 15, "the unread mail in its folders, without Trash")
                panel.selectedFolder = idOf("Clients/North/Contracts")
            } },
            { what: "its row shows the whole way", until: () => folder("Contracts") !== null, then: () => {
                is(names("Work"), "Work Clients/North/Contracts Home", "the lines")
                click(folder("Contracts"))
            } },
            { what: "a click on that row opens no group", then: () => {
                is(names("Work"), "Work Clients/North/Contracts Home", "the lines")
                panel.countUnread = false
                panel.scopeAccount = 1
                panel.selectedFolder = idOf("Taxes")
                set(1, Object.keys(open[1]), false)
            } },

            // The keys.
            { what: "all is closed", until: () => names() === "Inbox Trash " + closed, then: () => {
                chosen = []
                panel.focusCurrent(Qt.TabFocusReason)
                is(focused(), "Taxes", "the focus goes to the open folder")
                is(folder("Taxes").visualFocus, true, "with a ring")
                key(Qt.Key_Home)
                is(focused(), "Inbox", "Home")
                key(Qt.Key_Down); key(Qt.Key_Down)
                is(focused(), "Clients", "Down")
                key(Qt.Key_End)
                is(focused(), "Taxes", "End")
                key(Qt.Key_Up)
                is(focused(), "Projects", "Up")
                key(Qt.Key_Home); key(Qt.Key_Down); key(Qt.Key_Down)
                key(Qt.Key_Right)
                is(names("Clients"), "Clients North South École Projects Taxes", "Right opens")
                is(focused(), "Clients", "and stays")
                key(Qt.Key_Right)
                is(focused(), "North", "Right again goes inside")
                key(Qt.Key_Right, Qt.ShiftModifier)
                is(names("Clients"), "Clients North Contracts 2026 2026/Q1 Q1/Signed South École Projects Taxes", "Shift Right opens all inside")
                key(Qt.Key_Down)
                key(Qt.Key_Left)
                is(names("Clients"), "Clients North Contracts South École Projects Taxes", "Left closes")
                key(Qt.Key_Right)
                key(Qt.Key_Left, Qt.ShiftModifier)
                key(Qt.Key_Right)
                is(names("Clients"), "Clients North Contracts 2026 South École Projects Taxes", "one level is open")
                key(Qt.Key_Right, Qt.ShiftModifier)
                is(names("Clients"), "Clients North Contracts 2026 2026/Q1 Q1/Signed South École Projects Taxes", "Shift Right opens the rest of an open folder")
                key(Qt.Key_Left)
                key(Qt.Key_Left)
                is(focused(), "North", "Left again goes to the folder around it")
                key(Qt.Key_Left, Qt.ShiftModifier)
                is(names("Clients"), "Clients North South École Projects Taxes", "Shift Left closes")
                is(Object.keys(open[1]).length, 1, "all inside")
                is(chosen.length, 0, "the arrow keys show no mail")
                key(Qt.Key_Space)
                is(chosen.join(), "Clients/North", "Space shows the mail")
                is(names("Clients"), "Clients North Contracts South École Projects Taxes", "and opens the branch")
                key(Qt.Key_Return)
                is(names("Clients"), "Clients North Contracts South École Projects Taxes", "a second one does not close it")
                is(focused(), "North", "the focus stays")
                check(tree.inside, "the panel is in use")
                chosen = []
                for (const code of [Qt.Key_Return, Qt.Key_Space])
                    tree.key({ key: code, modifiers: 0, text: "", isAutoRepeat: true }, "f:1:" + idOf("Clients"))
                is(chosen.length, 0, "a held key acts once")
                key(Qt.Key_End); key(Qt.Key_Up); key(Qt.Key_Return)
                is(names("Projects"), "Projects New website Taxes", "Enter opens a folder without mail")
                key(Qt.Key_Return)
                is(names("Projects"), "Projects Taxes", "and closes it")
            } },

            // Letters.
            { what: "letters find a folder", then: () => {
                type("t")
                is(focused(), "Taxes", "t")
                key(Qt.Key_Escape)
                type("cl")
                is(focused(), "Clients", "cl, from the start again")
                key(Qt.Key_Escape)
                is(focused(), "Clients", "Esc ends the search and stays")
                type("eco")
                is(focused(), "École", "a letter with an accent")
                key(Qt.Key_Escape)
                type("web")
                is(focused(), "New website", "a word inside the name, in a closed folder")
                is(names("Projects"), "Projects New website Taxes", "which opens")
                is(folder("New website").mark.join(), "4,7", "the found letters are marked")
                key(Qt.Key_Backspace)
                is(folder("New website").mark.join(), "4,6", "one letter less")
                key(Qt.Key_Escape)
                type("x")
                is(focused(), "New website", "no folder: nothing moves")
                key(Qt.Key_Escape)
                type("s")
                is(focused(), "South", "s")
            } },
            { what: "after a second the search is over", timeout: 2000, until: () => tree.letters === "", then: () => {
                is(folder("South").mark.length, 0, "no mark")
                set(1, [String(idOf("Clients")), String(idOf("Projects"))], false)
            } },
            { what: "a folder with the focus goes behind a closed one", until: () => folder("South") === null, then: () => {
                is(focused(), "Clients", "the folder around it takes the focus")
                key(Qt.Key_Escape)
                list.forceActiveFocus()
                panel.selectedFolder = idOf("Taxes")
            } },

            // The folder list of the server.
            { what: "a folder goes while the pointer is in the panel", then: () => {
                events.mouseMove(folder("Clients"), 20, 10, -1, Qt.NoButton, Qt.NoModifier)
                check(tree.busy, "the pointer is in the panel")
                work = without("École").map(row => row[0] === "Taxes" ? ["Taxes", 0] : row)
            } },
            { what: "its number is new and the rows wait", until: () => line("Taxes").strong === false, then: () => {
                is(names("Clients"), closed, "the lines")
                chosen = []
                click(folder("École"))
            } },
            { what: "a click on the folder that is gone shows the new list", until: () => names("Clients") === "Clients Projects Taxes", then: () => {
                is(chosen.length, 0, "and opens nothing")
                // Undo by its key, with the focus in the panel.
                tree.focusLine(folder("Clients").line.id)
                type("z")
                is(undone, 0, "without a toast the key is a letter")
                panel.undoOffered = true
                type("z")
                is(undone, 1, "no folder starts with z: at once")
                is(focused(), "Clients", "the focus stays")
                type("tz")
                is(undone, 1, "not while letters are typed")
                key(Qt.Key_Escape)
                work = work.concat([["Zoo", 0]])
            } },
            { what: "the next change waits too", then: () => {
                is(names("Clients"), "Clients Projects Taxes", "the lines")
                away()
            } },
            { what: "until the pointer leaves", until: () => names("Clients") === "Clients Projects Taxes Zoo", then: () => {
                type("z")
                is(undone, 1, "a folder starts with z: the key waits")
                type("o")
                is(focused(), "Zoo", "a second letter finds it")
                is(undone, 1, "no Undo")
                key(Qt.Key_Escape)
                type("z")
                key(Qt.Key_Home)
                is(undone, 2, "another key ends the wait")
                is(focused(), "Inbox", "and does its own work")
                type("z")
            } },
            { what: "no second letter", until: () => undone === 3, then: () => {
                is(focused(), "Inbox", "Undo after the wait, and the focus stays")
                panel.undoOffered = false
                type("z")
                is(focused(), "Zoo", "no toast: z finds the folder")
                key(Qt.Key_Escape)
                events.mouseMove(folder("Clients"), 20, 10, -1, Qt.NoButton, Qt.NoModifier)
                tree.longestWait = 200
                work = without("Zoo")
            } },
            { what: "or for the longest wait", until: () => names("Clients") === "Clients Projects Taxes", then: () => {
                check(tree.busy, "the pointer is still there")
                away()
                // Another name on the server, the same folder.
                set(1, [String(idOf("Clients"))], true)
                const id = idOf("Clients")
                ids["Customers"] = id
                work = work.map(([way, ...rest]) => [way.replace(/^Clients/, "Customers"), ...rest])
                for (const inner of ["North", "South"]) ids["Customers/" + inner] = idOf("Clients/" + inner)
            } },
            { what: "a renamed folder stays open", until: () => names("Customers") === "Customers North South Projects Taxes" },

            // The panel that goes away after a choice.
            { what: "a panel over the list", then: () => {
                panel.panelLeaves = true
                chosen = []
                tap("Customers")
                set(1, Object.keys(open[1]), false)
            } },
            { what: "a click shows the mail and leaves the branches", until: () => names("Customers") === "Customers Projects Taxes", then: () => {
                is(chosen.join(), "Customers", "the choice")
                tap("Customers")
            } },
            { what: "also of a closed folder", then: () => {
                is(names("Customers"), "Customers Projects Taxes", "the lines")
                const hit = arrow("Customers"), row = folder("Customers")
                is(hit.width + "x" + hit.height, "44x30", "the arrow's hit area")
                chosen = []
                events.mouseClick(hit, 43, 15, Qt.LeftButton, Qt.NoModifier, -1)
            } },
            { what: "its far end opens the branch only", then: () => {
                is(names("Customers"), "Customers North South Projects Taxes", "the lines")
                is(chosen.length, 0, "choices")
                tap("Projects")
            } },
            { what: "a folder without mail opens with the whole row", then: () => {
                is(names("Projects"), "Projects New website Taxes", "the lines")
                is(chosen.length, 0, "choices")
                panel.panelLeaves = false
            } },

            // Problems.
            { what: "a folder that did not load", then: () => {
                panel.folderError = "The server did not open this folder."
                is(folder("Customers").problem, "The server did not open this folder.", "the open folder has the sign")
                is(folder("Taxes").problem, "", "and no other")
                panel.folderError = ""
                panel.selectedKey = "inbox"
                panel.selectedFolder = -1
            } },
            { what: "a folder that the provider did not open", then: () => {
                shut = "Taxes"
            } },
            { what: "its row has the sign, also when it is not on screen", until: () => folder("Taxes")?.problem === "Example did not open this folder", then: () => {
                is(folder("Customers").problem, "", "and no other")
                is(folder("Taxes").Accessible.name.includes("Example did not open this folder"), true, "a screen reader hears it")
                shut = ""
            } },
            { what: "it opens again", until: () => folder("Taxes")?.problem === "", then: () => {
                panel.selectedFolder = -1
                listed = false
            } },
            { what: "a folder list that is not here yet", until: () => tree.lines.some(line => line.kind === "wait"), then: () => {
                is(names(), "Inbox Trash", "the lines")
                listed = true
            } },
            { what: "it comes", until: () => names("Customers").startsWith("Customers") }
        ].map(step => Object.assign({}, step, { until: () => calm() && (step.until?.() ?? true) }))
    }
}
