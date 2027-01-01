import QtQuick
import Hyperbox

// Run by crates/app/tests/qml.rs. Where a move of a thread, or of several, changes nothing, and
// what a move to the folder on screen takes. Every email of the thread counts, not one of them.
Item {
    id: test
    property real scope: 1
    property real folderId: -1
    property string mailbox: ""
    readonly property bool draftsView: false
    readonly property var selection: ({ ids: [] })
    readonly property real currentThread: -1
    readonly property QtObject threads: QtObject { property bool searching: false }
    ReaderActions { id: actions; shell: test; stack: null }

    readonly property int inbox: 1
    readonly property int travel: 5
    readonly property int legal: 6
    // `mail`: for each email, the folders that it is in, and whether a move without a source takes it.
    function thread(...mail) {
        return { id: 7, accountId: 1, inboxId: inbox, archiveId: 9, spamId: 3, trashId: 4,
                 folders: [[1, "inbox"], [5, ""], [6, ""], [9, "archive"]].map(f => ({ id: f[0], role: f[1], path: ["F"], off: "" })),
                 mail, in: [...new Set([].concat(...mail.map(m => m.in)))] }
    }
    function email(first, ...places) { return { first, in: places } }
    function same(what, got, wanted) {
        if (JSON.stringify(got) !== JSON.stringify(wanted)) console.error(`FAIL: ${what}: ${JSON.stringify(got)}, not ${JSON.stringify(wanted)}`)
    }
    function at(folder, box = "") { folderId = folder; mailbox = box }
    function present(...threads) { return actions.presentIn(threads).sort() }

    Component.onCompleted: {
        // IMAP: one email of the thread is in Travel, and the other in the Inbox.
        const parted = thread(email(true, inbox), email(true, travel))
        at(-1, "inbox")
        same("from the Inbox, a part is in Travel", present(parted), [])
        same("the move takes the email of the Inbox", actions.move(parted, travel).from, inbox)
        at(travel)
        same("from Travel, the rest is in the Inbox", present(parted), [])
        same("a move to the open folder brings the rest", actions.move(parted, travel).from, -1)
        same("and its row stays", actions.move(parted, travel).leaves, false)

        const whole = thread(email(true, travel), email(true, travel))
        same("all of it is in Travel", present(whole), [travel])
        same("two threads of Travel", present(whole, whole), [travel])
        same("one of two threads has a part elsewhere", present(whole, parted), [])

        // Gmail: an email has more than one label.
        const labels = thread(email(true, inbox, travel), email(true, inbox, travel))
        at(-1, "inbox")
        same("from the Inbox, all has Travel too", present(labels), [inbox, travel].sort())
        at(legal)
        same("a folder that the thread left by now", present(thread(email(true, travel))), [travel])

        // An email in the Trash does not come along.
        const thrown = thread(email(true, travel), email(false, 4))
        at(travel)
        same("the email in the Trash does not count", present(thrown), [travel])
        at(-1)
        same("no folder on screen", present(thrown), [travel])
        threads.searching = true
        same("a search", present(parted), [])
        same("nothing that can move", present(thread(email(false, 4))), [])
    }
}
