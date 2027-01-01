import QtQuick
import Hyperbox

// Run by crates/app/tests/qml.rs. Where "Delete forever" takes the place of Delete, which messages
// its question holds, and what the question says. The demo has no thread that is in the Trash and in
// another folder, and no two folders with the role Trash: the screen is a stand-in here.
Item {
    id: test
    property real scope: 1
    property real folderId: -1
    property string mailbox: ""
    property var checked: []
    readonly property bool draftsView: false
    readonly property bool canSelectUnread: false
    readonly property var selection: ({ ids: checked })
    readonly property real currentThread: -1
    readonly property QtObject threads: QtObject {
        property bool searching: false
        property var deleted: null
        function codeOf(id) { return "" }
        function deleteForever(rows) { deleted = JSON.parse(rows) }
    }
    readonly property QtObject checks: QtObject {
        property var listed: []
        function rowOf(id) { return listed.indexOf(id) }
    }
    readonly property QtObject compose: QtObject {
        readonly property bool defaultReplyAll: false
        readonly property bool offline: false
    }
    property var together: null
    property var told: null
    property var gone: null
    function removeTogether(rows, kind) { together = { rows, kind } }
    function showDeletedForever(ids) { told = ids }
    function readerUsed() {}

    // A thread of `account`; `bins` as MailService.requestThreadMenu gives them.
    function thread(id, provider, bins, more = {}) {
        return Object.assign({ id, provider, bins, onlyInBins: false, canDelete: true, accountId: 1, accountAddress: "me@example.com",
                               inboxId: 1, spamId: 3, trashId: 4, folders: [] }, more)
    }
    readonly property var trashed: thread(7, "Gmail", [{ id: 4, role: "trash", messages: [70, 71], others: false }], { onlyInBins: true, canDelete: false })
    readonly property var spam: thread(8, "Fastmail", [{ id: 3, role: "spam", messages: [80], others: false }], { onlyInBins: true, canDelete: false })
    // Message 91 is in the Trash and in the folder 9, and message 92 is only in the Inbox.
    readonly property var parted: thread(9, "Outlook", [{ id: 4, role: "trash", messages: [90, 91], others: true }])
    // As MailService.requestSelectionMenu: the bins that each of the threads has. One of them has no
    // mail outside the Trash and Spam, so Delete is not for all.
    function both(bins, more) {
        return Object.assign({ count: 2, bins, canDelete: false, accountId: 1, accountAddresses: ["me@example.com"], inboxId: 1, spamId: 3, folders: [] }, more)
    }
    // The Trash of the account and one of a shared folder have the same message.
    readonly property var twice: thread(11, "Work", [{ id: 4, role: "trash", messages: [110], others: true }, { id: 5, role: "trash", messages: [110, 111], others: true }])
    ReaderActions { id: actions; shell: test; stack: null; onMoved: ids => test.gone = ids }

    function same(what, got, wanted) {
        if (JSON.stringify(got) !== JSON.stringify(wanted)) console.error(`FAIL: ${what}: ${JSON.stringify(got)}, not ${JSON.stringify(wanted)}`)
    }
    function at(place) {
        folderId = place.folderId ?? -1
        mailbox = place.mailbox ?? ""
        threads.searching = place.searching ?? false
    }
    // `c`: one thread, or what is true of the threads of a selection.
    function offers(what, place, c, id) {
        at(place)
        checked = []
        const items = actions.threadItems(c, c.count, c.count > 1).filter(i => (i.id ?? "").startsWith("delete"))
        same(what, items.map(i => i.id), id ? [id] : [])
    }
    function asks(what, place, rows, title, body) {
        at(place)
        actions.targets = rows
        actions.run("deleteForever")
        same(what + ", the title", actions.foreverDialog.title, title)
        same(what + ", the text", actions.foreverDialog.body, body)
    }

    Component.onCompleted: {
        const trash = { mailbox: "trash" }, junk = { mailbox: "spam" }, search = { mailbox: "inbox", searching: true }
        offers("the Trash", trash, trashed, "deleteForever")
        offers("Spam", junk, spam, "deleteForever")
        offers("many in the Trash", trash, both([{ id: 4, role: "trash" }], { onlyInBins: false }), "deleteForever")
        offers("a thread that left the Trash", trash, both([], { onlyInBins: false }), "")
        offers("a thread of the Inbox with mail in the Trash", { mailbox: "inbox" }, parted, "delete")
        offers("a folder that shows mail of the Trash", { folderId: 9 }, parted, "delete")
        offers("a folder that shows mail that is also in the Trash alone", { folderId: 9 }, trashed, "")
        offers("a search, all in the Trash and Spam", search, both([], { onlyInBins: true }), "deleteForever")
        offers("a search, one with other mail", search, both([{ id: 4, role: "trash" }], { onlyInBins: false }), "")
        offers("a search from the Trash", { mailbox: "trash", searching: true }, parted, "delete")

        asks("one", trash, [trashed], "Delete this thread forever?", "It will be removed from Gmail and cannot be restored.")
        asks("two providers", search, [trashed, spam], "Delete 2 threads forever?", "They will be removed from Gmail and Fastmail and cannot be restored.")
        asks("three providers", trash, [trashed, trashed, Object.assign({}, trashed, { provider: "Outlook" }), Object.assign({}, trashed, { provider: "Fastmail" })],
             "Delete 4 threads forever?", "They will be removed from Gmail, Outlook and Fastmail and cannot be restored.")
        asks("a thread with other mail", trash, [parted], "Delete this thread forever?",
             "This thread also has messages in other folders. Only its messages in Trash will be removed from Outlook, and they cannot be restored.")
        asks("many, one with other mail", trash, [trashed, parted], "Delete 2 threads forever?",
             "Some of these threads also have messages in other folders. Only the messages in Trash will be removed from Gmail and Outlook, and they cannot be restored.")
        asks("a thread with other mail in Spam", junk, [Object.assign({}, parted, { bins: [{ id: 3, role: "spam", messages: [90], others: true }] })],
             "Delete this thread forever?", "This thread also has messages in other folders. Only its messages in Spam will be removed from Outlook, and they cannot be restored.")

        // The question holds the messages of the open mailbox, each once, and nothing goes before
        // the answer.
        same("nothing goes before the answer", threads.deleted, null)
        at(trash)
        actions.targets = [twice]
        actions.run("deleteForever")
        actions.targets = [trashed]
        actions.foreverDialog.reject()
        same("Cancel", [threads.deleted, told], [null, null])
        actions.targets = [twice]
        actions.run("deleteForever")
        actions.targets = [trashed]
        actions.foreverDialog.confirm()
        same("the messages", threads.deleted, [{ id: 11, messages: [110, 111] }])
        same("the toast and the list hear of it", [told, gone], [[11], [11]])

        // A selection leaves together, unless its rows left the list while the question was open.
        checked = [7, 9]
        checks.listed = [5, 7, 9]
        threads.deleted = null
        actions.targets = [trashed, parted]
        actions.run("deleteForever")
        actions.foreverDialog.confirm()
        same("a selection", together, { rows: [{ id: 7, messages: [70, 71] }, { id: 9, messages: [90, 91] }], kind: "forever" })
        same("its rows take it to the engine", threads.deleted, null)
        actions.run("deleteForever")
        checks.listed = []
        actions.foreverDialog.confirm()
        same("a selection that left the list", threads.deleted?.map(row => row.id), [7, 9])
    }
}
