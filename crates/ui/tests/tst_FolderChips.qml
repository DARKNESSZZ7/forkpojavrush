import QtQuick
import QtTest
import Hyperbox.Ui
import "support"

// The folders in the head of the reader: how many show in a width, the list of "+N", and each
// control with the mouse and with the keys. The focus never falls out of the line, and a second
// click at the same place takes no other folder.
Item {
    id: test
    readonly property bool busy: driver.busy
    width: 700
    height: 500

    property var folders: []
    property var removed: []
    property int adds: 0

    function folder(id, path, removal = "offered") { return { id, path, name: path[path.length - 1], role: path[0] === "Inbox" ? "inbox" : "", removal } }
    readonly property var six: [folder(1, ["Inbox"]), folder(2, ["Legal"]), folder(3, ["Clients", "Acme", "2026"]),
                                folder(4, ["Travel", "2026"]), folder(5, ["Receipts"]), folder(6, ["Clients", "North"])]
    function some(count) { return Array.from({ length: count }, (_, i) => folder(i + 1, ["Folder " + (i + 1)])) }

    ThreadHeader {
        id: header
        x: 20
        y: 20
        width: 624
        subject: "Contract draft v3"
        account: "Gmail"
        address: "sam@example.com"
        provider: "Fastmail"
        canAdd: true
        thread: 1
        folders: test.folders
        onRemoveFolder: folder => {
            test.removed = [...test.removed, folder.id]
            test.folders = test.folders.filter(f => f.id !== folder.id)
        }
        onAddFolder: test.adds++
    }
    TestEvent { id: events }

    function check(ok, message) { if (!ok) console.error("FAIL: " + message) }
    function same(got, wanted, what) { check(JSON.stringify(got) === JSON.stringify(wanted), `${what}: ${JSON.stringify(got)}, not ${JSON.stringify(wanted)}`) }
    function all(item, name, acc = []) {
        if (item.objectName === name && item.visible && item.enabled) acc.push(item)
        for (const child of item.children) all(child, name, acc)
        return acc
    }
    function named(name) { return all(header, name) }
    function inList(name) { return all(test.Window.window.contentItem, name) }
    function click(item, dx = 0) { events.mouseClick(item, item.width / 2 + dx, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1) }
    function press(key) { events.keyClick(key, Qt.NoModifier, -1) }
    function focused() { return test.Window.window.activeFocusItem }
    function focusName() { return focused()?.Accessible.name ?? "" }
    function start(list, width = 624) {
        header.thread++
        header.width = width
        test.folders = list
        test.removed = []
    }
    // The chips stand side by side inside the header, each wide enough to read.
    function lineIsWhole(what) {
        let end = 0
        for (const item of named("folderChip").concat(named("moreFolders"), named("addFolder"))) {
            const left = item.mapToItem(header, 0, 0).x
            check(left >= end - 0.5, `${what}: ${item.objectName} starts at ${left}, before ${end}`)
            check(item.width >= 20, `${what}: ${item.objectName} is ${item.width} px wide`)
            end = left + item.width
        }
        check(end <= header.width + 0.5, `${what}: the line ends at ${end} of ${header.width}`)
        const account = all(header, "accountAddress")[0]
        check(account.width > 20, `${what}: the address keeps ${account.width} px`)
    }

    StepDriver {
        id: driver
        steps: [
            { what: "one folder", then: () => start(some(1)) },
            { what: "one folder shows", until: () => named("folderChip").length === 1, then: () => {
                  lineIsWhole("one folder")
                  same(named("moreFolders").length, 0, "no +N")
                  start(some(4))
              } },
            { what: "four folders show", until: () => named("folderChip").length === 4, then: () => {
                  lineIsWhole("four folders")
                  start(some(20))
              } },
            { what: "twenty folders", until: () => named("moreFolders").length === 1, then: () => {
                  lineIsWhole("twenty folders")
                  const chips = named("folderChip").length
                  check(chips >= 4 && chips < 20, `as many as fit: ${chips}`)
                  same(named("moreFolders")[0].Accessible.name, `${20 - chips} more folders`, "the name of +N")
                  test.before = chips
                  header.width = 280
              } },
            { what: "a narrow reader", until: () => named("folderChip").length < test.before, then: () => {
                  lineIsWhole("a narrow reader")
                  check(named("folderChip").length >= 1, "at least one folder shows")
                  header.width = 1200
              } },
            { what: "a wide reader", until: () => named("folderChip").length > test.before, then: () => {
                  lineIsWhole("a wide reader")
                  start([folder(1, ["Clients", "A folder with a very long name that does not end here", "And one more below it", "2026"])], 320)
              } },
            { what: "a long path", until: () => named("folderChip").length === 1 && named("folderChip")[0].width < 200, then: () => {
                  lineIsWhole("a long path")
                  const path = named("chipPath")[0]
                  check(path.cut, "the path is cut")
                  same(path.pieces.map(p => p.part), [0, -1, 3], "it loses its middle")
                  start([folder(1, ["<b>Bold</b> & co"]), folder(2, ["فواتير", "عملاء"])])
              } },
            { what: "names are no markup", until: () => named("folderChip").length === 2, then: () => {
                  lineIsWhole("names")
                  same(named("removeFolder").map(b => b.Accessible.name), ["Remove from <b>Bold</b> & co", "Remove from فواتير › عملاء"], "the names")
                  start(six)
              } },

            // The mouse.
            { what: "chips of one width", until: () => named("moreFolders").length === 1, then: () => start(some(4)) },
            { what: "four of them", until: () => named("folderChip").length === 4, then: () => {
                  const second = named("removeFolder")[1]
                  test.at = second.mapToItem(test, second.width / 2, second.height / 2)
                  click(second)
                  same(removed, [2], "the click removes its folder")
              } },
            { what: "the next one moved under the pointer", until: () => named("folderChip").length === 3, then: () => {
                  const next = named("removeFolder")[1]
                  check(next.contains(next.mapFromItem(test, test.at.x, test.at.y)), "the next button is at the same place")
                  events.mouseClick(test, test.at.x, test.at.y, Qt.LeftButton, Qt.NoModifier, -1)
                  same(removed, [2], "a second click there removes nothing")
                  click(named("addFolder")[0])
                  same(adds, 1, "+ asks for a folder")
                  start(six)
              } },
            { what: "six folders", until: () => named("moreFolders").length === 1 && named("folderChip").length === 4, then: () => click(named("moreFolders")[0]) },
            { what: "the list opens", until: () => header.chips.held > 0 && inList("folderRow").length > 0, then: () => {
                  test.before = named("folderChip").length
                  same(inList("folderRow").length + test.before, 6, "the line and the list hold all folders")
                  header.width = 400
              } },
            { what: "the line stays", then: () => {
                  same(named("folderChip").length, test.before, "the line does not change while the list is open")
                  header.width = 624
                  click(inList("removeRow")[0])
                  same(removed.length, 1, "a row removes its folder")
                  same(named("folderChip").length, test.before, "and the line stays")
              } },
            { what: "a second row", until: () => inList("folderRow").length === 5 - test.before, then: () => {
                  if (inList("removeRow").length > 0) {
                      inList("removeRow")[0].forceActiveFocus(Qt.TabFocusReason)
                      press(Qt.Key_Space)
                  }
              } },
            { what: "the empty list closes", until: () => header.chips.held < 0, then: () => {
                  same(named("moreFolders").length, 0, "+N is gone")
                  start(six)
              } },

            // The keys.
            { what: "six folders again", until: () => named("folderChip").length === 4, then: () => {
                  const first = named("removeFolder")[0]
                  first.forceActiveFocus(Qt.TabFocusReason)
                  const stops = [focusName()]
                  for (let i = 0; i < 5; i++) { press(Qt.Key_Tab); stops.push(focusName()) }
                  same(stops, ["Remove from Inbox", "Remove from Legal", "Remove from Clients › Acme › 2026", "Remove from Travel › 2026", "2 more folders", "Add to folder"], "Tab goes through the line")
                  press(Qt.Key_Space)
                  same(adds, 2, "Space on + asks for a folder")
                  named("removeFolder")[1].forceActiveFocus(Qt.TabFocusReason)
                  press(Qt.Key_Space)
                  same(removed, [2], "Space removes the folder")
              } },
            { what: "the next button has the focus", until: () => focusName() === "Remove from Clients › Acme › 2026", then: () => {
                  check(focused().visualFocus, "and shows it")
                  press(Qt.Key_Space)
                  same(removed, [2, 3], "the keys have no wait")
              } },
            { what: "and the one after it", until: () => focusName() === "Remove from Travel › 2026", then: () => start([six[0], six[1]]) },
            { what: "two folders", until: () => named("folderChip").length === 2, then: () => {
                  named("removeFolder")[1].forceActiveFocus(Qt.TabFocusReason)
                  press(Qt.Key_Space)
              } },
            { what: "after the last button comes +", until: () => focusName() === "Add to folder", then: () => start(some(20)) },
            { what: "many folders", until: () => named("moreFolders").length === 1, then: () => {
                  named("moreFolders")[0].forceActiveFocus(Qt.TabFocusReason)
                  press(Qt.Key_Space)
              } },
            { what: "the list opens with a key", until: () => focused()?.objectName === "removeRow", then: () => {
                  test.before = inList("removeRow").length
                  inList("removeRow")[test.before - 1].forceActiveFocus(Qt.TabFocusReason)
                  press(Qt.Key_Space)
              } },
            { what: "the row before it has the focus", until: () => inList("removeRow").length === test.before - 1 && focused()?.objectName === "removeRow", then: () => {
                  same(focusName(), inList("removeRow")[test.before - 2].Accessible.name, "the last row left has the focus")
                  press(Qt.Key_Escape)
              } },
            { what: "Escape closes the list", until: () => header.chips.held < 0 && focused() === named("moreFolders")[0], then: () => {
                  start([folder(1, ["Inbox"]), folder(2, ["Legal"])])
              } },

            // The folder that the server keeps, and an account with one folder for each email.
            { what: "a folder that must stay", until: () => named("folderChip").length === 2, then: () => start([folder(1, ["House"], "last")]) },
            { what: "it has no button", until: () => named("folderChip").length === 1 && named("removeFolder").length === 0, then: () => {
                  named("addFolder")[0].forceActiveFocus(Qt.TabFocusReason)
                  press(Qt.Key_Backtab)
                  same(focusName(), "House", "Tab reaches it")
                  same(focused().Accessible.description, "An email at Fastmail must stay in at least one folder.", "and it says why")
                  same(focused().parent.tip, "An email at Fastmail must stay in at least one folder.", "in the tooltip too")
                  header.canAdd = false
                  start([folder(1, ["Clients", "Acme"], "none")])
              } },
            { what: "a place without controls", until: () => named("chipPath")[0]?.text === "Clients › Acme", then: () => {
                  same(named("removeFolder").length + named("addFolder").length + named("moreFolders").length, 0, "no control shows")
              } },
        ]
    }
    property int before: 0
    property point at
}
