import QtCore
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// The new folder over the demo: the dialog, the picker "New folder in", the move picker that creates
// one, the new row, and an account without folders. The out file names the theme and the size:
//   hb capture crates/app/tests/capture/NewFolder.qml dark-1440x900.png 1440 900
// Each state is a picture beside it, <theme>-<size>-<state>.png: the app has a window of its own.
Item {
    id: test
    // It ends by itself.
    readonly property bool busy: true
    readonly property int timeout: 90000
    readonly property string out: Qt.application.arguments.filter(a => !a.startsWith("-qmljsdebugger="))[2].replace(/\.png$/, "")
    readonly property var parts: out.split("/").pop().split("-")
    readonly property var size: parts[1].split("x").map(Number)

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
    Mailboxes { id: boxes }
    TestEvent { id: events }

    readonly property var main: mainLoader.item
    readonly property var shell: main ? find(main.contentItem, i => i.compose !== undefined && i.readingVisible !== undefined) : null
    readonly property var creation: shell?.folderCreation ?? null
    readonly property var dialog: creation?.dialog ?? null
    readonly property var picker: shell?.readerActions.picker ?? null
    readonly property var work: shell?.nav.accounts.find(a => a.name === "Work") ?? null
    readonly property var clients: work?.rows.find(r => r.label === "Clients") ?? null
    property int asked: -1

    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) { const hit = find(child, match); if (hit) return hit }
        return null
    }
    function field() { return find(dialog.contentItem, i => i.objectName === "newFolderName") }
    function key(code) { events.keyClick(code, Qt.NoModifier, -1) }
    function open(base, text) {
        creation.openWith(work.id, base, "", "")
        Qt.callLater(() => field().input.insert(0, text))
    }
    function typePicker(text) { picker.input.selectAll(); picker.input.insert(picker.input.cursorPosition, text); picker.query = text }

    // [name, what makes it, what must be true]
    readonly property var states: [
        ["new", () => open(null, ""), () => true],
        ["new-inside", () => open(clients, "Acme"), () => true],
        ["new-empty", () => { open(null, ""); Qt.callLater(() => key(Qt.Key_Return)) }, () => field().error !== ""],
        ["new-exists", () => open(null, "Invoices"), () => field().error !== ""],
        ["new-long", () => open(null, "Minutes and contracts of the northern regions ".repeat(5).slice(0, work.nameLimit - 9)), () => field().hint !== ""],
        ["new-wait", () => { creation.send = ask => asked = ask; open(null, "House"); Qt.callLater(() => key(Qt.Key_Return)) }, () => dialog.busy],
        ["new-slow", () => {}, () => field().hint !== ""],
        ["new-refuse", () => creation.answer(asked, -1, "refused", "Too many folders."), () => field().error !== ""],
        ["new-left", () => { key(Qt.Key_Return); key(Qt.Key_Escape) }, () => !dialog.visible],
        ["new-done", () => { creation.answer(asked, -1, "later", ""); creation.send = real; shell.toast.dismiss(); shell.focusFolders(); open(clients, "Acme"); Qt.callLater(() => key(Qt.Key_Return)) },
            () => !dialog.visible && work.rows.some(r => r.label === "Acme")],
        ["new-offline", () => { creation.sidebarState.offlineAccounts = [work.id]; open(null, "House"); Qt.callLater(() => key(Qt.Key_Return)) }, () => dialog.visible],
        ["new-choose", () => { dialog.close(); creation.sidebarState.offlineAccounts = []; creation.choose() }, () => creation.place.opened],
        ["move-create", () => { creation.place.close(); shell.listPane.currentIndex = 0; shell.readerActions.runCurrent("move"); wanted = "House" }, () => picker.opened && picker.items.length === 1],
        ["move-create-in", () => { wanted = "Clients/House" }, () => picker.items[0].label.includes("Clients")],
        ["none", () => { picker.close(); shell.chooseAccount(shell.nav.accounts.findIndex(a => a.id === work.id)); shell.nav = Qt.binding(() => bare) }, () => !picker.visible]
    ]
    property var real: null
    property string wanted: ""
    onWantedChanged: typeLater.restart()
    Timer { id: typeLater; interval: 300; onTriggered: test.typePicker(test.wanted) }
    readonly property var bare: {
        const stored = JSON.parse(boxes.json)
        return Object.assign({}, stored, { accounts: stored.accounts.map(a => a.name === "Work" ? Object.assign({}, a, { rows: a.rows.filter(r => r.folder === "") }) : a) })
    }

    property int at: 0
    property real since: 0
    property bool made: false
    Timer {
        interval: 50; repeat: true
        running: test.work !== null && test.shell.threads.threadCount > 0
        property bool started: false
        onTriggered: {
            if (!started) {
                started = true
                test.main.width = test.size[0]
                test.main.height = test.size[1]
                test.real = test.creation.send
                test.shell.go(test.work.id, "inbox")
                test.since = Date.now()
                return
            }
            if (Date.now() - test.since < 900) return
            const [name, make, ready] = test.states[test.at]
            if (!test.made) {
                make()
                test.made = true
                test.since = Date.now()
            } else if (ready()) {
                test.since = Date.now() + 1e6
                test.main.contentItem.grabToImage(r => {
                    r.saveToFile(test.out + "-" + name + ".png")
                    test.made = false
                    test.since = 0
                    if (++test.at === test.states.length) Qt.exit(0)
                })
            } else if (Date.now() - test.since > 9000) {
                console.error(name + " did not come")
                Qt.exit(1)
            }
        }
    }
}
