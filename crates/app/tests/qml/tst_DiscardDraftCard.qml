import QtQuick
import Hyperbox
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Discard on the card of a saved draft opens that draft out of sight
// and discards it, whatever the person does before it arrives: a new message does not bring the
// discarded one back, and a second press asks for nothing more. Discard on the card of a server draft
// never opens it, so it needs no download and no sign-in. The demo has no server draft, so the test
// gives the composer's answer for one (Composer.draftsDiscarded) before the real one, a failure.
Item {
    id: test
    readonly property bool busy: driver.busy
    width: 1280
    height: 800

    readonly property var compose: shell.compose
    readonly property var sheet: compose.sheet
    readonly property var drafts: JSON.parse(Composer.draftsJson || "[]")
    // The drafts by their text: { id, json }, `json` as the composer gives an opened draft.
    property var made: ({})
    property string asked: ""
    property string answer: ""
    property int opens: 0
    property int answers: 0
    property var toasts: []

    Connections {
        target: Composer
        function onDraftOpened(json) { test.answer = json }
        function onDraftOpenFailed() { test.opens++ }
        function onDraftsDiscarded() { test.answers++ }
    }
    Connections {
        target: compose.toast
        function onOpened() { test.toasts.push(compose.toast.message) }
    }
    AppShell { id: shell; anchors.fill: parent }

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function saved(id) { return drafts.some(d => d.id === id) }
    function body() { return sheet.bodyEditor.content().text }

    // Writes a message, closes it with its draft kept, and reads the draft as it opens.
    function make(text) {
        return [
            { what: "write " + text, then: () => compose.newMessage() },
            { what: text + " opens", until: () => sheet.opened, then: () => {
                sheet.bodyEditor.insert(0, text)
                test.asked = compose.sheetState.draftId
                sheet.close()
            } },
            { what: text + " is saved", until: () => !sheet.visible && test.saved(test.asked), then: () => {
                test.answer = ""
                compose.resumeDraft(test.asked)
            } },
            { what: text + " opens again", until: () => sheet.opened && test.answer !== "", then: () => {
                test.made[text] = { id: test.asked, json: test.answer }
                sheet.close()
            } },
            { what: text + " is closed", until: () => !sheet.visible },
        ]
    }

    StepDriver {
        id: driver
        timeout: 4000
        steps: [
            { what: "the shell loads", until: () => shell.nav.accounts.length > 0 },
            ...make("the other one"), ...make("a third"),
            // The two drafts leave "Draft saved" on screen.
            { what: "no toast is left before the discards", until: () => {
                if (compose.toast.opened) compose.toast.close()
                return !compose.toast.visible && compose.waitingToast === null
            } },
            { what: "Discard twice on a server draft, during a bulk discard", then: () => {
                test.toasts = []
                compose.bulks = { "0": { keys: [], kept: 0, undone: false } }
                compose.discardDraftMessage({ id: 999999, draft: true, draft_key: "" })
                compose.discardDraftMessage({ id: 999999, draft: true, draft_key: "" })
                Composer.draftsDiscarded("message:999999", 1, "[]", "")
                check(!!compose.bulks["0"], "the bulk discard still runs")
                compose.bulks = {}
            } },
            { what: "one toast, with Undo", until: () => compose.toast.opened && test.answers >= 2, then: () => {
                check(compose.undoAction !== null, "Undo is there")
            } },
            { what: "time for more answers", until: () => driver.waited >= 500, then: () => {
                check(test.toasts.join() === "Draft discarded", "the toast: " + test.toasts)
                check(compose.toast.message === "Draft discarded", "no other text takes its place: " + compose.toast.message)
                check(test.answers === 2, "Composer is asked once, got " + (test.answers - 1))
                check(test.opens === 0, "the server draft is not opened")
                check(!sheet.visible, "nothing opens")
                compose.toast.close()
            } },
            { what: "Discard on a server draft that is gone", until: () => !compose.toast.visible, then: () => {
                test.toasts = []
                compose.discardDraftMessage({ id: 999999, draft: true, draft_key: "" })
            } },
            { what: "the person is told", until: () => compose.toast.opened, then: () => {
                check(compose.toast.error && test.opens === 0, "an error, and nothing opens: " + test.toasts)
                compose.toast.close()
            } },
            { what: "Edit draft, then Discard, and the server draft does not come", until: () => !compose.toast.visible, then: () => {
                test.toasts = []
                test.answers = 0
                compose.editDraftMessage({ id: 999999, draft: true, draft_key: "" })
                compose.discardDraftMessage({ id: 999999, draft: true, draft_key: "" })
                check(test.answers === 0 && compose.discarding.join() === "999999", "Discard waits for the open")
            } },
            { what: "it is discarded unopened", until: () => test.opens === 1 && test.answers === 1 && compose.toast.opened, then: () => {
                check(!test.toasts.some(t => t.includes("could not open")), "no error about the open: " + test.toasts)
                check(!compose.discarding.length && !compose.asking.length, "nothing is left to wait for")
                compose.toast.close()
            } },
            { what: "Discard on a saved draft, then a new message", until: () => !sheet.visible && !compose.toast.visible, then: () => {
                compose.discardDraftMessage({ id: 7, draft: true, draft_key: test.made["a third"].id })
                compose.discardDraftMessage({ id: 7, draft: true, draft_key: test.made["a third"].id })
                compose.newMessage()
            } },
            { what: "the draft is discarded and the new message is on screen", until: () => sheet.opened && !test.saved(test.made["a third"].id), then: () => {
                check(test.body() === "", "the new message is empty, got " + test.body())
                check(compose.sheetState?.draftId !== test.made["a third"].id, "the discarded draft does not open")
                check(test.saved(test.made["the other one"].id), "the other draft is still kept")
                sheet.close()
            } },
            { what: "closed", until: () => !sheet.visible },
            // A toast that waited for the last one shows when that one closes.
            { what: "no toast is left", until: () => {
                if (compose.toast.opened) compose.toast.close()
                return !compose.toast.visible && compose.waitingToast === null
            } },
        ]
    }
}
