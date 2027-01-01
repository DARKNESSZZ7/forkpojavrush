import QtQuick
import QtTest
import QtQuick.Controls.Basic
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The move picker with one account's folders: the groups and the
// paths, the folders used last, the rows that cannot be used, the find, the keys, the mouse and a
// narrow window. The names are any text of a server.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    property var picked: []

    function folder(id, path, role = "", off = "") { return { id, path, role, off } }
    readonly property var facts: ({ accountId: 1, accountName: "Work", folders: [
        folder(1, ["Inbox"], "inbox"), folder(2, ["Sent"], "sent", "never"), folder(3, ["Drafts"], "drafts", "never"),
        folder(4, ["Trash"], "trash"), folder(5, ["Spam"], "spam"),
        folder(10, ["Clients"]), folder(11, ["Clients", "Acme"]), folder(12, ["Clients", "Acme", "2026"]),
        folder(13, ["Clients", "Globex"]), folder(14, ["Clients", "Globex", "2026"]),
        folder(15, ["Board"], "", "readOnly"), folder(16, ["Old press"], "", "unopened"),
        folder(17, ["Folder 2"]), folder(18, ["Folder 10"]), folder(19, ["Legal"])] })
    // An account where mail is in one folder and can have labels.
    readonly property var labeled: ({ accountId: 1, accountName: "Proton", folders: [
        folder(1, ["Inbox"], "inbox"), folder(4, ["Trash"], "trash"), folder(6, ["Archive"], "archive"), folder(10, ["Clients"]),
        folder(20, ["Labels", "Legal"]), folder(21, ["Labels", "Travel"])].map(f => Object.assign({ label: f.id >= 20 }, f)) })
    readonly property var odd: ({ accountId: 1, accountName: "<b>Work</b> & %1", folders: [
        folder(1, ["<b>Bold</b> & <img src=x>"]), folder(2, ["   "]), folder(3, ["R/D"]), folder(4, ["100%", "%1 %2"]),
        folder(5, ["مشاريع", "٢٠٢٦"]), folder(6, ["x".repeat(4000)]), folder(7, ["Line\nbreak"]),
        folder(8, Array.from({ length: 40 }, (_, i) => "Level " + i))] })

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function same(got, wanted, what) {
        if (JSON.stringify(got) !== JSON.stringify(wanted)) console.error(`FAIL: ${what}: ${JSON.stringify(got)}, not ${JSON.stringify(wanted)}`)
    }
    function show(about, present = [], recent = []) { picker.show([{ id: 7 }], about, false, present, recent) }
    function groups() { return picker.groups.map(g => [g.title, g.items.map(i => i.folderId)]) }
    function key(k) { events.keyClick(k, Qt.NoModifier, -1) }
    function type(text) { for (const c of text) events.keyClickChar(c, Qt.NoModifier, -1) }
    function clear() { events.keyClick(Qt.Key_A, Qt.ControlModifier, -1); key(Qt.Key_Backspace) }
    function active() { return picker.items[picker.activeIndex]?.folderId ?? -1 }
    function rowOf(id) { return picker.itemAt(picker.items.findIndex(i => i.folderId === id)) }
    function texts(item) {
        if (!item || item.visible === false) return []
        const own = item.text !== undefined && item.textFormat !== undefined ? [item.text] : []
        return own.concat(...Array.from(item.children ?? []).map(texts))
    }
    function find(item, match) {
        if (!item || item.visible === false) return null
        if (match(item)) return item
        for (const c of item.children ?? []) { const hit = find(c, match); if (hit) return hit }
        return null
    }
    function note() { return find(picker.contentItem, c => c.objectName === "paletteNote")?.text ?? "" }

    TestEvent { id: events }
    MovePicker { id: picker; onActivated: item => test.picked.push(item.folderId) }

    StepDriver {
        id: driver
        timeout: 4000
        steps: [
            { what: "a start", then: () => test.show(test.facts, [10], [99, 14, 10, 15, 16, 4, 19, 13, 17, 18, 12]) },
            { what: "the picker opens", until: () => picker.opened && test.rowOf(14) !== null, then: () => {
                // 99 is gone, 10 is the present place, 15 and 16 take no mail, and 4 is the Trash.
                same(groups(), [["Recent", [14, 19, 13, 17, 18]], ["Work", [1, 10, 11, 12, 15, 16]], ["Spam and Trash", [4, 5]]], "the groups")
                same(texts(rowOf(14)).join(""), "Clients›Globex›2026", "a row has its path")
                check(active() === 14, "the folder used last is active, got " + active())
                const here = rowOf(10)
                check(here && !here.enabled && here.current, "the present place has a check")
                check(!rowOf(15).enabled && texts(rowOf(15)).includes("Read only"), "a folder that is read only: " + texts(rowOf(15)))
                check(!rowOf(16).enabled && texts(rowOf(16)).includes("Does not open"), "a folder that does not open")
                events.mouseMove(rowOf(15), 200, 10, -1, Qt.NoButton, Qt.NoModifier)
            } },
            { what: "a tooltip says why", until: () => find(test.Window.window.Overlay.overlay, c => c.text === "You can only read this folder.") !== null, then: () => {
                events.mouseClick(rowOf(15), 200, 10, Qt.LeftButton, Qt.NoModifier, -1)
                events.mouseClick(rowOf(10), 200, 10, Qt.LeftButton, Qt.NoModifier, -1)
                check(picker.opened && picked.length === 0, "a click on them does nothing")
                for (let i = 0; i < 5; ++i) key(Qt.Key_Down)
                check(active() === 1, "Down goes on in the next group, got " + active())
                key(Qt.Key_Down)
                check(active() === 11, "Down steps over the present place, got " + active())
                key(Qt.Key_Up)
                key(Qt.Key_Up)
                check(active() === 18, "Up goes back, got " + active())
                type("acme 2026")
            } },
            { what: "the words of a path", until: () => picker.query === "acme 2026", then: () => {
                same(groups(), [["Work", [12]]], "only the right 2026")
                const row = picker.itemAt(0)
                check(row !== null, "its row")
                same(picker.items[0].marks, [[], [[0, 4]], [[0, 4]]], "the marks")
                key(Qt.Key_Return)
                same(picked, [12], "Enter picks it")
            } },
            { what: "it closes", until: () => !picker.visible, then: () => test.show(test.facts, [10], [18]) },
            { what: "it opens with no text", until: () => picker.opened, then: () => {
                check(picker.query === "", "the text is empty")
                type("folder")
                same(groups(), [["Work", [18, 17]]], "a folder used last is before the others")
                clear()
                type("cli")
                same(groups(), [["Work", [10, 11, 12, 13, 14]]], "the exact own name, then the folders in it")
                check(!picker.itemAt(0).enabled && active() === 11, "the present place shows and is not active")
                same(picker.items[0].marks, [[[0, 3]]], "a mark in a row that is off")
                type("ents")
                check(note() === "This mail is already in Clients.", "the note, got " + note())
                check(picker.activeIndex === -1, "nothing is active")
                key(Qt.Key_Return)
                check(picker.opened && picked.length === 1, "Enter does nothing")
                key(Qt.Key_Down)
                check(active() === 11, "Down still goes to the first one, got " + active())
                clear()
                type("SENT")
                check(note() === "Mail cannot move to Sent." && !picker.itemAt(0).enabled, "Sent takes no mail: " + note())
                key(Qt.Key_Return)
                check(picker.opened && picked.length === 1, "Enter does nothing on Sent")
                clear()
                type("sen")
                check(picker.items.length === 0 && note() === "", "Sent shows only for its name")
                clear()
                type("tra")
                same(groups(), [["Spam and Trash", [4]]], "the bins keep their group")
                clear()
                type("read")
                check(texts(picker.contentItem).includes("Try the name of the folder or of its parent."), "no match says what to try")
                key(Qt.Key_Return)
                check(picker.opened && picked.length === 1, "Enter with no match does nothing")
                clear()
                type(" / ")
                check(picker.groups.length === 3, "signs alone find nothing and hide nothing")
                key(Qt.Key_Escape)
            } },
            { what: "Escape closes", until: () => !picker.visible, then: () => { test.Window.window.width = 400; test.show(test.odd) } },
            { what: "names of any text", until: () => picker.opened && test.rowOf(3) !== null, then: () => {
                check(picker.width === 368, "16 px at each side of a narrow window, got " + picker.width)
                same(texts(rowOf(1)).join(""), "<b>Bold</b> & <img src=x>", "a name is text")
                check(texts(picker.contentItem).includes("<b>Work</b> & %1"), "the name of the account is text")
                for (const item of picker.items) {
                    const row = rowOf(item.folderId)
                    check(row.width <= 356 && row.height === 34, "one line in the picker: " + item.folderId + " " + row.width + " x " + row.height)
                }
                check(rowOf(6).cut && rowOf(8).cut && !rowOf(3).cut, "a long path is cut")
                check(picker.nameOf(picker.items[0]) === picker.items[0].label, "one name")
                events.mouseClick(rowOf(4), 20, 10, Qt.LeftButton, Qt.NoModifier, -1)
                same(picked, [12, 4], "a click picks a folder")
            } },
            { what: "the click closes it", until: () => !picker.visible, then: () => { test.Window.window.width = 1280; test.show(test.facts) } },
            { what: "the name for the toast", until: () => picker.opened, then: () => {
                const name = id => picker.nameOf(picker.items.find(i => i.folderId === id))
                check(name(12) === "Clients › Acme › 2026", "another folder has this name: " + name(12))
                check(name(11) === "Acme", "the only one with this name: " + name(11))
                check(picker.prefix === "Move to", "the words before the text")
                key(Qt.Key_Escape)
            } },
            { what: "it closed", until: () => !picker.visible, then: () => picker.show([{ id: 7 }], test.facts, false, [1, 11], [11, 4, 19], true) },
            { what: "one more folder", until: () => picker.opened && test.rowOf(19) !== null, then: () => {
                check(picker.prefix === "Add to", "the words before the text: " + picker.prefix)
                same(groups(), [["Recent", [19]], ["Work", [1, 10, 11, 12, 13, 14, 15, 16, 17, 18]]], "no Trash and no Spam")
                same(picker.items.filter(i => i.current).map(i => i.folderId), [1, 11], "the folders that have it")
                check(!rowOf(1).enabled && !rowOf(11).enabled && !rowOf(15).enabled, "they cannot be chosen")
                type("trash")
                check(picker.items.length === 0, "nor by its name")
                clear()
                type("acme")
                check(note() === "This mail is already in Acme.", "the note, got " + note())
                key(Qt.Key_Return)
                same(picked, [12, 4], "Enter does nothing")
                key(Qt.Key_Down)
                key(Qt.Key_Return)
                same(picked, [12, 4, 12], "a folder in it")
            } },
            { what: "it closed again", until: () => !picker.visible, then: () => picker.show([{ id: 7 }], test.labeled, false, [10, 21], [20, 10], true) },
            { what: "a label", until: () => picker.opened && test.rowOf(20) !== null, then: () => {
                same(groups(), [["Recent", [20]], ["Proton", [21]]], "only labels come to mail")
                check(!rowOf(21).enabled && rowOf(21).current, "the label that it has")
                key(Qt.Key_Escape)
            } },
            { what: "no label", until: () => !picker.visible, then: () => picker.show([{ id: 7 }], test.labeled, false, [10, 21], [20]) },
            { what: "a move", until: () => picker.opened && test.rowOf(6) !== null, then: () => {
                same(groups(), [["Proton", [1, 6, 10]], ["Spam and Trash", [4]]], "mail moves only to folders")
                type("legal")
                check(picker.items.length === 0, "nor by its name")
            } }
        ]
    }
}
