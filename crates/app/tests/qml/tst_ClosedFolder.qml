// env: HYPERBOX_DEMO_STATE=folder-closed
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Gmail does not open Travel (artboard Folders, state error): its
// row has a sign, a note is over its list, and its mail stays. "Try again" syncs the account: the
// first time there is no network, so the button is off and says why; the second time the folder
// opens, and the sign and the note go.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    readonly property var shell: workspace.shell
    readonly property var note: shell.closedFolderNote
    readonly property var gmail: shell.nav.accounts.find(a => a.name === "Gmail")
    readonly property real travel: idOf("Label_1")
    readonly property real receipts: idOf("Label_3")
    readonly property string words: "Gmail did not open this folder"

    function idOf(remoteId) { return gmail?.rows.find(r => r.remoteId === remoteId)?.id ?? -1 }
    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function find(item, match) {
        if (!item || !item.visible) return null
        if (match(item)) return item
        for (const child of item.children) {
            const found = find(child, match)
            if (found) return found
        }
        return null
    }
    function click(item) {
        check(item !== null, "a control to click")
        if (item) events.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
    }
    function folder(id) { return find(shell, c => c.modelData?.id === id && c.current !== undefined) }
    function settled(id) { return shell.folderId === id && !shell.threads.folderLoading && shell.localRead }

    TestEvent { id: events }
    RailedShell {
        id: workspace
        anchors.fill: parent
        Component.onCompleted: { shell.sidebarExpanded = true; shell.openAccounts = {} }
    }

    StepDriver {
        id: driver
        windows: shell.readerWindows
        timeout: 5000
        steps: [
            { what: "the sync said which folder did not open", until: () => test.gmail?.rows.some(r => r.unopened) && shell.threads.threadCount > 0, then: () => {
                check(test.gmail.rows.filter(r => r.unopened).map(r => r.remoteId).join() === "Label_1", "only Travel")
                shell.go(test.gmail.id, "", test.gmail.rows.find(r => r.id === test.receipts))
            } },
            { what: "a folder that opens", until: () => test.settled(test.receipts) && test.folder(test.travel) !== null, then: () => {
                check(test.folder(test.travel).problem === test.words, "Travel has the sign, got " + test.folder(test.travel).problem)
                check(test.folder(test.receipts).problem === "", "Receipts has none")
                check(!test.note.visible, "and no note")
                test.click(test.folder(test.travel))
            } },
            { what: "Travel keeps its mail", until: () => test.settled(test.travel) && shell.threads.threadCount === 3 && test.note.visible && shell.listEnd.state === "error", then: () => {
                check(test.find(shell, c => c.objectName === "listEndLine" && c.shown) === null, "the end of the list does not say it again")
                check(test.note.text === test.words, "the note says it, got " + test.note.text)
                check(test.note.detail === "Its mail is still here.", "and that the mail stays")
                check(!shell.banner.visible, "one note, not two")
                test.click(test.note.actionItem)
            } },
            { what: "no network", until: () => shell.problem?.state === "offline" && !test.note.busy, then: () => {
                check(test.note.visible && shell.threads.threadCount === 3, "the note and the mail stay")
                check(!test.note.actionItem.enabled && test.note.actionItem.tooltip === "Connect to the internet to try again.", "Try again is off and says why")
                test.click(shell.banner.actionItem)
            } },
            { what: "the folder opens and its sign goes", until: () => shell.problem === null && !test.note.visible && test.settled(test.travel)
                && test.folder(test.travel).problem === "", then: () => {
                check(shell.threads.threadCount === 3, "its mail is here")
                check(shell.threads.folderError === "", "and the error of its page is gone")
                check(!shell.banner.visible, "no note")
            } },
        ]
    }
}
