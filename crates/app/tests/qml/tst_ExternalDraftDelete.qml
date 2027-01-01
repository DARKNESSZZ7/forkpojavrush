import QtQuick
import Hyperbox
import "../../../ui/tests/support"

// The agent and Composer.discardDraft use the same engine discard. Bypass the form so it
// learns of the deletion only from the list of drafts, as it does for an agent.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property var flow: shell.compose
    readonly property var sheet: flow.sheet
    property string key
    readonly property var saved: flow.savedDraft(key)
    readonly property var current: flow.savedDraft(flow.sheetState?.draftId)
    AppShell { id: shell; anchors.fill: parent }

    function make() {
        return [
            { what: "new message", then: () => flow.newMessage() },
            { what: "save the draft", until: () => sheet.opened, then: () => {
                test.key = flow.sheetState.draftId
                flow.editRecipients(false, [{ name: "Jo", email: "jo@example.com", invalid: false }], "to")
                sheet.subject = "Travel plans"
                sheet.bodyEditor.insert(0, "Meet at noon.")
                sheet.close()
            } },
            { what: "open the saved draft", until: () => !sheet.visible && test.saved,
              then: () => { flow.toast.close(); flow.resumeDraft(test.key) } },
            { what: "the saved text", until: () => sheet.opened && sheet.sendButton.sendButton.enabled && sheet.bodyEditor.content().text === "Meet at noon." },
        ]
    }
    function removeOutside() {
        Composer.discardDraft(key, saved.revision + 1)
    }
    StepDriver {
        id: driver
        steps: [
            { what: "the inbox", until: () => shell.threads.threadCount > 0 },
            ...test.make(),
            { what: "an agent deletes the open draft", then: () => test.removeOutside() },
            { what: "the sheet closes without saving it again", until: () => !test.saved && !flow.sheetState && !sheet.visible },
            ...test.make(),
            { what: "pop the draft out", then: () => flow.popOut(sheet) },
            { what: "delete it in its window", until: () => !sheet.visible && flow.windowOf(test.key),
              then: () => test.removeOutside() },
            { what: "the window closes", until: () => !test.saved && !flow.windowOf(test.key) },
            ...test.make(),
            { what: "delete during typing", then: () => {
                sheet.bodyEditor.insert(0, "My note. ")
                test.removeOutside()
            } },
            { what: "the edit survives the deletion", until: () => sheet.opened && !test.saved && test.current
                  && test.current.snippet === "My note. Meet at noon.",
              then: () => {
                  test.key = test.current.id
                  test.removeOutside()
              } },
            { what: "the saved edit also survives", until: () => sheet.opened && !test.saved && test.current,
              then: () => {
                  test.key = test.current.id
                  sheet.close()
              } },
            { what: "reopen the saved text", until: () => !sheet.visible,
              then: () => { flow.toast.close(); flow.resumeDraft(test.key) } },
            { what: "the last edit is on disk", until: () => sheet.opened && sheet.bodyEditor.content().text === "My note. Meet at noon.",
              then: () => sheet.discardClicked() },
            { what: "the person can still discard it", until: () => !sheet.visible && !test.saved },
        ]
    }
}
