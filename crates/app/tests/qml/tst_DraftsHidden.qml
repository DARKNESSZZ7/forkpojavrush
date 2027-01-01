import QtQuick
import Hyperbox
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The drafts of a bulk discard leave the list together and stay
// out, however the store and the server follow: one page after another, the owned locations before
// the page, an Undo faster than both. One that could not go comes back with its check.
Item {
    id: test
    readonly property bool busy: driver.busy
    function server(id, remote) { return { id, account: 1, messageId: "m" + id + "@example.com", remote, updated: 100 - id, to: ["Lina"], subject: "Server " + id, snippet: "" } }
    function mail(id) { return { id, account: 1, thread: -1, kind: "new", updated: 200, to: ["Lina"], subject: "Local " + id, snippet: "" } }
    readonly property var all: [server(1, "r1"), server(2, "r2"), server(3, "r3"), server(4, "imported")]
    readonly property var imported: [{ account: 1, messageId: null, location: "imported" }]
    readonly property var keys: ["local/1/a", "server/1/1", "server/1/2"]
    function fill() {
        drafts.local = [mail("a")]
        drafts.owned = imported
        drafts.server = all
    }
    function shown() {
        const out = []
        for (let i = 0; i < drafts.count; i++) out.push(drafts.get(i).entryKey)
        return out.join(" ")
    }
    function expect(rows, what) { if (shown() !== rows) console.error("FAIL: " + what + ": " + shown()) }
    DraftListModel { id: drafts; active: true }

    StepDriver {
        id: driver
        steps: [
            { what: "a batch that goes page by page", then: () => {
                fill()
                expect("local/1/a server/1/1 server/1/2 server/1/3", "all the drafts")
                drafts.hide("1", keys)
                expect("server/1/3", "they leave together")
                drafts.server = all.slice(1)
                expect("server/1/3", "the first page after")
                drafts.local = []
                drafts.owned = []
                expect("server/1/3", "the server copy of the local draft does not show")
                drafts.settle("1", [])
                expect("server/1/3", "Composer is done, the page is old")
                drafts.server = [all[2]]
                expect("server/1/3", "the last page")
                if (drafts.hidden.length || drafts.hiddenOwned.length) console.error("FAIL: nothing is hidden any more")
                fill()
                expect("local/1/a server/1/1 server/1/2 server/1/3", "Undo brings them back")
            } },
            { what: "an Undo before the lists follow", then: () => {
                drafts.hide("2", keys)
                drafts.settle("2", [])
                drafts.giveBack("2")
                expect("local/1/a server/1/1 server/1/2 server/1/3", "they come back")
            } },
            { what: "one that stays", then: () => {
                drafts.checkAll()
                drafts.hide("3", keys)
                if (drafts.checkedKeys.join() !== "server/1/3") console.error("FAIL: a draft that left is checked")
                drafts.settle("3", ["server/1/2"])
                expect("server/1/2 server/1/3", "it comes back")
                if (drafts.checkedKeys.join() !== "server/1/3,server/1/2") console.error("FAIL: its check: " + drafts.checkedKeys)
            } },
        ]
    }
}
