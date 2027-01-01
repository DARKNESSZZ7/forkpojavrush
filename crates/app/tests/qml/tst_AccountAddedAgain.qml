// env: HYPERBOX_DATA_DIR=.
// env: QV4_GC_TIMELIMIT=0
import QtQuick
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The only account is removed after Settings opened its page, and
// added again: Main makes the Settings view again while the account list is empty, so its bindings
// on the list run in another order. The page of the new account must read its "Archive folder" choice again, not stay at "Loading…". The
// account comes in with a Hyperbox file on the real bridge and an empty store (the test's own
// TMPDIR, offline).
// The incremental collector is off for the reason in tst_HyperboxFileFirstStart.qml.
Item {
    id: test
    readonly property bool busy: driver.busy
    onBusyChanged: if (!busy) app.close()
    BookingHarness { id: app }
    readonly property string file: Qt.resolvedUrl("../../../migrate/tests/fixtures/file/v1.hyperbox")
    readonly property var accounts: JSON.parse(MailService.accountsJson)
    readonly property var settings: app.main?.contentItem.children[0].children.find(c => c.item && c.item.removeDialog)?.item ?? null
    readonly property var page: settings?.pages.accountPage ?? null

    function setup() { return app.find(i => i.fileImport !== undefined && i.chooseImports !== undefined) }
    function into() { return setup()?.fileImport.item ?? null }
    function confirmButton() {
        return app.findIn(settings.removeDialog.contentItem, i => i.clicked !== undefined && i.text === "Remove account")
    }
    function chooseFile() {
        setup().openFileDialog = () => Qt.callLater(() => into().open(test.file))
        app.click(setup().fileButton)
    }
    readonly property bool inboxShows: !!app.main && !app.main.setupShown && setup() === null
        && !!app.shell()?.compose && accounts.length === 1
    readonly property bool choiceReady: page !== null && page.visible && accounts.length === 1
        && page.account.id === accounts[0].id && page.archiveSelect.visible && page.archiveSelect.enabled

    StepDriver {
        id: driver
        windows: app.main ? [app.main] : []
        timeout: 15000
        steps: [
            { what: "the first page", until: () => !!app.main && !!test.setup() && app.settled(setup().fileButton), then: () => test.chooseFile() },
            { what: "what is in the file", until: () => into()?.shownView === "choose" && app.settled(into().primaryButton), then: () => app.click(into().primaryButton) },
            { what: "the account came in", until: () => into()?.shownView === "summary" && app.settled(into().primaryButton), then: () => app.click(into().primaryButton) },
            { what: "the inbox", until: () => test.inboxShows && app.settled(app.shell()), then: () => app.shell().openAccountSettings(test.accounts[0].id) },
            { what: "the folder choice is ready", until: () => test.choiceReady, then: () => {
                test.settings.pages.askRemove(test.accounts[0])
            } },
            { what: "Remove account asks", until: () => test.settings.removeDialog.opened && app.settled(test.confirmButton()), then: () => app.click(test.confirmButton()) },
            { what: "no account: the first page again", until: () => test.accounts.length === 0 && !!test.setup() && app.settled(setup().fileButton), then: () => test.chooseFile() },
            { what: "the file again", until: () => into()?.shownView === "choose" && app.settled(into().primaryButton), then: () => app.click(into().primaryButton) },
            { what: "the account came in again", until: () => into()?.shownView === "summary" && app.settled(into().primaryButton), then: () => app.click(into().primaryButton) },
            { what: "the inbox again", until: () => test.inboxShows && app.settled(app.shell()), then: () => app.shell().openAccountSettings(test.accounts[0].id) },
            { what: "the folder choice of the new account is ready", until: () => test.choiceReady },
        ]
    }
}
