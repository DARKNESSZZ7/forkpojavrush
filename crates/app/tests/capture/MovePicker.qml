import QtCore
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// The move picker over the demo, with the folders of the board Folders. The out file names the
// theme, the state and the size:
//   hb capture crates/app/tests/capture/MovePicker.qml dark-filter-1440x900.png 1440 900
// The still is <name>-app.png beside it, because the app has a window of its own.
// The states: idle, filter, here, readonly, sent, none, many (2,000 folders), names (any text of a
// server), done (the toast), search (the
// suggestions of in:), mixed (a selection of two accounts) and mixedmenu (its menu). `many` prints the time to open the picker and for each letter.
Item {
    id: test
    readonly property bool busy: driver.busy || saving
    property bool saving: false
    readonly property string out: Qt.application.arguments.filter(a => !a.startsWith("-qmljsdebugger="))[2]
    readonly property var parts: out.split("/").pop().replace(/\.png$/, "").split("-")
    readonly property string state_: parts[1]
    readonly property var size: parts[2].split("x").map(Number)

    Settings { id: look; location: AppInfo.settingsFile; category: "appearance" }
    Component.onCompleted: {
        look.setValue("mode", parts[0])
        look.setValue("theme", "hyperbox")
        look.setValue("motion", "reduced")
        look.sync()
        mainLoader.active = true
    }
    Loader {
        id: mainLoader
        active: false
        sourceComponent: Main { width: test.size[0]; height: test.size[1] }
    }
    readonly property var main: mainLoader.item
    readonly property var shell: main ? find(main.contentItem, i => i.compose !== undefined && i.readingVisible !== undefined) : null
    readonly property var picker: shell?.readerActions.picker ?? null
    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) { const hit = find(child, match); if (hit) return hit }
        return null
    }

    readonly property bool mixed: state_.startsWith("mixed")
    TestEvent { id: events }

    property int next: 0
    function folder(path, role = "", off = "") { return { id: ++next, path: path.split("/"), role, off } }
    readonly property var work: ["Inbox", "Inbox/Follow up", "Inbox/Waiting", "Archive", "Clients", "Clients/Acme", "Clients/Acme/2025",
        "Clients/Acme/2026", "Clients/Acme/2026/Q1", "Clients/Acme/2026/Q1/Contracts", "Clients/Acme/2026/Q1/Contracts/Signed",
        "Clients/North", "Clients/North/2026", "Invoices", "Invoices/2026", "Dalia Nassar", "Old press", "Travel"]
    function board() {
        const roles = { "Inbox": "inbox", "Archive": "archive" }
        const off = { "Dalia Nassar": "readOnly", "Old press": "unopened" }
        return work.map(p => folder(p, roles[p] ?? "", off[p] ?? ""))
            .concat([folder("Sent", "sent", "never"), folder("Drafts", "drafts", "never"), folder("Spam", "spam"), folder("Trash", "trash")])
    }
    // 2,000 folders in 6 levels.
    function many() {
        const all = [folder("Inbox", "inbox")]
        const names = ["Clients", "Acme", "2026", "Contracts", "Signed", "Final"]
        for (let i = 0; all.length < 1998; ++i)
            all.push(folder(names.slice(0, i % 6 + 1).map((n, level) => n + " " + Math.floor(i / 6 ** (level > 2 ? 1 : 2))).join("/") + " " + i))
        return all.concat([folder("Spam", "spam"), folder("Trash", "trash")])
    }
    function odd() {
        return [["Inbox"], ["<b>Bold</b> & <img src=x>"], ["   "], ["R/D", "a/b"], ["100%", "%1 %2"], ["مشاريع", "٢٠٢٦"],
                ["Clients", "Minutes, contracts, invoices, photos and travel documents of the northern regions, from March to November"],
                Array.from({ length: 30 }, (_, i) => "Level " + i), ["Line\nbreak"], ["👩‍👩‍👧 Family", "Été"]]
            .map((path, i) => ({ id: ++next, path, role: i ? "" : "inbox", off: "" }))
    }
    readonly property var typed: ({ filter: "2026", here: "travel", readonly: "dalia", sent: "sent", none: "zenith" })

    function open() {
        const folders = state_ === "many" ? many() : state_ === "names" ? odd() : board()
        const id = path => folders.find(f => f.path.join("/") === path)?.id ?? -1
        const present = [id(state_ === "here" ? "Travel" : "Inbox")]
        const start = Date.now()
        picker.show([{ id: 1 }], { accountId: 1, accountName: "Work", folders }, false, present, [id("Clients/Acme/2026"), id("Invoices")])
        if (state_ !== "many") {
            picker.query = typed[state_] ?? ""
            return
        }
        console.log("time: open", Date.now() - start, "ms,", folders.length, "folders")
        for (const text of ["c", "cl", "cli", "clie", "clien", "a", "ac", "acm", "2", "20", "202", "2026", "acme 2026", "z", ""]) {
            const from = Date.now()
            picker.query = text
            const rows = picker.items.length
            console.log("time: \"" + text + "\"", Date.now() - from, "ms,", rows, "rows")
        }
    }

    property real since: 0
    StepDriver {
        id: driver
        timeout: 20000
        steps: [
            { what: "the demo", until: () => test.shell !== null && test.shell.nav.accounts.length === 3 && test.shell.threads.threadCount > 0,
              then: () => {
                  // The app keeps its first size inside the screen of the offscreen platform.
                  test.main.width = test.size[0]
                  test.main.height = test.size[1]
                  test.shell.go(test.mixed ? -1 : test.shell.nav.accounts.find(a => a.name === "Work").id, "inbox")
              } },
            { what: "the Inbox of Work", until: () => test.shell.mailbox === "inbox" && !test.shell.threads.folderLoading && test.shell.localRead && (test.mixed || test.shell.threads.threadCount === 3), then: () => {
                if (test.mixed) {
                    for (let i = 0; i < 8; ++i) test.shell.threads.toggleChecked(i)
                } else if (test.state_ === "search") {
                    test.shell.listPane.search.input.forceActiveFocus(Qt.ShortcutFocusReason)
                    test.shell.listPane.search.input.insert(0, "in:2026")
                } else if (test.state_ === "done") {
                    for (const i of [1, 2]) test.shell.threads.toggleChecked(i)
                    test.shell.readerActions.request(test.shell.threads.threadId(1), "action", null, 0, 0, false, "move", true)
                } else {
                    test.open()
                }
            } },
            { what: "the picker", until: () => test.mixed ? test.shell.actionBar.opened : test.state_ === "search" ? test.shell.searchAssistant.popover.opened : test.picker.opened, then: () => {
                if (test.mixed) {
                    const button = test.find(test.shell.actionBar.contentItem, i => i.clicked !== undefined && i.icon?.name === (test.state_ === "mixed" ? "move" : "more"))
                    if (test.state_ === "mixed") events.mouseMove(button, button.width / 2, button.height / 2, -1, Qt.NoButton, Qt.NoModifier)
                    else button.clicked()
                }
                if (test.state_ === "done") {
                    test.picker.query = "north 2026"
                    test.picker.activated(test.picker.items[0])
                    test.picker.close()
                }
                test.since = Date.now()
            } },
            { what: "it settles", until: () => Date.now() - test.since > 700 && (test.state_ !== "done" || test.shell.toast.visible), then: () => {
                test.saving = true
                test.main.contentItem.grabToImage(r => {
                    r.saveToFile(test.out.replace(/\.png$/, "-app.png"))
                    test.saving = false
                })
            } }
        ]
    }
}
