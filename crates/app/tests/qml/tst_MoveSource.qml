import QtQuick
import Hyperbox

// Run by crates/app/tests/qml.rs. A move gives the engine the folder on screen, or none where the
// list is not one folder, and says whether the thread leaves the list. The demo has no account with
// an Archive folder and no thread that is in Spam and in the Inbox: the screen is a stand-in here.
Item {
    id: test
    property real scope: 1
    property real folderId: -1
    property string mailbox: ""
    readonly property bool draftsView: false
    readonly property var selection: ({})
    readonly property real currentThread: thread.id
    readonly property QtObject threads: QtObject {
        property bool searching: false
        property var move: null
        function moveThreads(moves, name) { move = JSON.parse(moves)[0] }
    }
    function readerUsed() {}

    readonly property int inbox: 1
    readonly property int done: 2
    readonly property int spam: 3
    readonly property int travel: 5
    readonly property int label: 6
    // Messages of the thread are in the Inbox, in Spam, in Travel, in "Done", the folder that
    // the person chose for the archive, and have a label.
    readonly property var thread: ({ id: 7, inboxId: inbox, archiveId: done, spamId: spam, trashId: 4, in: [inbox, done, spam, travel, label], folders: [
        { id: inbox, role: "inbox" }, { id: done, role: "" }, { id: spam, role: "spam" }, { id: 4, role: "trash" }, { id: travel, role: "" }, { id: label, role: "", label: true }] })

    ReaderActions { id: actions; shell: test; stack: null }
    ReaderActions { id: windowActions; shell: test; stack: null; windowed: true }

    function at(place) {
        scope = place.scope ?? 1
        folderId = place.folderId ?? -1
        mailbox = place.mailbox ?? ""
        threads.searching = place.searching ?? false
    }
    function same(what, move, from, leaves) {
        if (move.from !== from || move.leaves !== leaves) console.error(`FAIL: ${what}: from ${move.from}, leaves ${move.leaves}`)
    }
    function gives(what, place, to, from, leaves) {
        at(place)
        same(what, actions.move(thread, to), from, leaves)
    }
    function runs(id, place, to, from, leaves) {
        at(place)
        actions.targets = [thread]
        actions.run(id)
        same(`${id} at ${JSON.stringify(place)}`, threads.move, from, leaves)
        if (threads.move.to !== to) console.error(`FAIL: ${id} goes to ${threads.move.to}`)
    }

    Component.onCompleted: {
        gives("the Inbox", { mailbox: "inbox" }, travel, inbox, true)
        // The rest of the thread comes to the folder on screen, from where the engine finds it.
        gives("the Inbox to itself", { mailbox: "inbox" }, inbox, -1, false)
        gives("a folder", { folderId: travel }, inbox, travel, true)
        gives("a label, which the mail keeps", { folderId: label }, travel, -1, false)
        gives("a folder of another account", { folderId: 99 }, inbox, -1, false)
        gives("a mailbox that the thread left", { mailbox: "trash" }, inbox, -1, false)
        gives("Starred", { mailbox: "starred" }, travel, -1, false)
        gives("the Archive of one account", { mailbox: "archive" }, travel, done, true)
        gives("the Archive of all accounts", { mailbox: "archive", scope: -1 }, travel, -1, false)
        gives("the Archive of all accounts to the Inbox", { mailbox: "archive", scope: -1 }, inbox, -1, true)
        gives("a search", { mailbox: "inbox", searching: true }, travel, -1, false)
        gives("a search from the Archive", { mailbox: "archive", scope: -1, searching: true }, inbox, -1, false)
        gives("a search in a folder", { folderId: travel, searching: true }, inbox, travel, true)

        runs("inbox", { folderId: travel }, inbox, travel, true)
        runs("spam", { mailbox: "inbox" }, spam, inbox, true)
        runs("notSpam", { mailbox: "spam" }, inbox, spam, true)
        // Only the messages in Spam move, also where the list is another folder or a search.
        runs("notSpam", { mailbox: "inbox" }, inbox, spam, false)
        runs("notSpam", { mailbox: "inbox", searching: true }, inbox, spam, false)

        at({ mailbox: "inbox" })
        same("a reader window has no list", windowActions.move(thread, travel), inbox, false)
    }
}
