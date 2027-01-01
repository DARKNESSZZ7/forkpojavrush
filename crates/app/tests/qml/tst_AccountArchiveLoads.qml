// env: HYPERBOX_DEMO_STATE=fastmail
import QtQuick
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. Settings › Accounts › "Archive folder" on the real MailService:
// the page of an account that archives to a folder reads its folders each time it opens, first
// from the account list and then after another account's page, so the choice never stays at
// "Loading…". The account is a Fastmail one signed in in the browser: its "Server" row names JMAP.
Item {
    id: test
    readonly property bool busy: driver.busy

    function check(ok, what) {
        if (!ok) console.error("FAIL: " + what)
    }
    function findBy(item, match) {
        for (const c of item.children) {
            if (c.visible && match(c)) return c
            const found = findBy(c, match)
            if (found) return found
        }
        return null
    }
    function row(title) {
        return findBy(page, c => c.title === title && c.status !== undefined)
    }

    Main { id: main }

    readonly property var shell: main.contentItem.children[0].children.find(c => c.item && c.item.compose)?.item ?? null
    readonly property var settings: main.contentItem.children[0].children.find(c => c.item && c.item.removeDialog)?.item ?? null
    readonly property var pages: settings ? settings.pages : null
    readonly property var page: pages ? pages.accountPage : null
    readonly property var folderAccount: JSON.parse(MailService.accountsJson).find(a => a.archivePicker) ?? null
    readonly property var labelAccount: JSON.parse(MailService.accountsJson).find(a => !a.archivePicker) ?? null
    readonly property bool ready: page !== null && page.visible && folderAccount !== null
        && page.account.id === folderAccount.id && page.archiveSelect.visible && page.archiveSelect.enabled

    StepDriver {
        id: driver
        windows: [main]
        timeout: 5000
        steps: [
            { what: "the inbox loads", until: () => test.shell !== null && main.visible && test.folderAccount !== null && test.labelAccount !== null,
              then: () => test.shell.openAccountSettings(test.folderAccount.id) },
            { what: "the folders load on the first open", until: () => test.ready,
              then: () => {
                  check(test.page.archiveFacts.folders.length > 0, "the account's folders are offered")
                  check(test.row("Server")?.description === "api.fastmail.com · JMAP", "the Server row names JMAP, got " + test.row("Server")?.description)
                  test.pages.openAccount(test.labelAccount.id)
              } },
            { what: "another account's page has no choice", until: () => test.page.account.id === test.labelAccount.id && !test.page.archiveSelect.visible,
              then: () => test.pages.openAccount(test.folderAccount.id) },
            { what: "the folders load again", until: () => test.ready,
              then: () => {} },
        ]
    }
}
