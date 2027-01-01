import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. A Fastmail address (artboard SetupFastmail) on the real
// AccountSetup and MailService in the demo service: no browser, no keyring, no network. Real
// clicks on "Continue with Fastmail", "Add account", "Use another account" and "Use an app
// password" reach the Rust service, which answers that the demo cannot add accounts. The steps
// it would report after the browser (waiting, checking, signedIn, done and the errors) are sent
// as MailService's signals, never `browser`, so no browser opens. The account page of a Fastmail
// account shows its Sign-in row.
// The sign-in, the checks and the save against fake servers are the Rust tests in
// crates/app/src/service/fastmail/tests.rs.
Item {
    id: test
    readonly property bool busy: driver.busy
    property string addedName: ""
    property int signInAgainClicks: 0
    readonly property string address: "lina@fastmail.com"

    function check(ok, what) {
        if (!ok) console.error("FAIL: " + what)
    }
    function click(item) {
        check(item && item.visible && item.enabled, "clickable: " + (item ? item.text || item.label : "null"))
        if (item) events.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
    }
    function type(text) {
        for (const c of text) events.keyClickChar(c, Qt.NoModifier, -1)
    }
    function signal(state, answer) {
        MailService.fastmailSignIn(-1, state, JSON.stringify(Object.assign({ text: "", url: "", details: "" }, answer)))
    }
    function signedIn(calendars) {
        signal("signedIn", { address: test.address, mail: "api.fastmail.com", sending: "api.fastmail.com", calendars: calendars })
    }
    readonly property var stepNames: flow.signedInSteps.steps.map(s => s.state + " " + s.label + (s.meta ? " " + s.meta : ""))
    function atService() {
        return flow.settled && flow.step === "fastmail" && flow.googleError !== null
    }

    TestEvent { id: events }

    AddAccount {
        id: flow
        anchors.fill: parent
        googleSignIn: true
        onAdded: name => test.addedName = name
    }

    Rectangle {
        id: settings
        anchors.fill: parent
        visible: false
        color: Theme.canvas
        AccountPage {
            id: accountPage
            anchors.fill: parent
            account: ({ id: 7, tone: 3, name: "Fastmail", address: test.address, provider: "fastmail",
                        providerName: "Fastmail", signIn: "fastmail", server: "", calendar: true })
            accounts: [account]
            onSignInAgain: test.signInAgainClicks += 1
        }
    }

    StepDriver {
        id: driver
        timeout: 3000
        steps: [
            { what: "the chooser shows", until: () => flow.settled && flow.step === "welcome",
              then: () => {
                  Theme.motionScale = 0
                  click(flow.otherButton)
              } },
            { what: "the address", until: () => flow.settled && flow.step === "address" && flow.addressField.input.activeFocus,
              then: () => {
                  type(test.address)
                  click(flow.primaryButton)
              } },
            { what: "Fastmail found: its sign-in in the browser comes first", until: () => flow.settled && flow.view === "found",
              then: () => {
                  check(flow.result === "fastmail", "the Fastmail sign-in, got " + flow.result)
                  check(!flow.passwordField.visible, "no password field")
                  check(flow.primaryButton.text === "Continue with Fastmail", "Continue with Fastmail, got " + flow.primaryButton.text)
                  check(flow.fastmailPasswordButton.text === "Use an app password instead", "the second path")
                  click(flow.primaryButton)
              } },
            { what: "Continue with Fastmail reaches the service, which refuses in the demo", until: test.atService,
              then: () => {
                  check(flow.googleError.state === "failed", "failed, got " + flow.googleError.state)
                  check(flow.googleError.details.includes("demo cannot add accounts"), "the service's answer, got " + flow.googleError.details)
                  check(flow.primaryButton.text === "Try again" && flow.fastmailPasswordButton !== null, "Try again, and the app password")
                  flow.googleError = null
                  signal("waiting", { text: "Waiting for Fastmail…" })
              } },
            { what: "waiting for Fastmail", until: () => flow.settled && flow.view === "waiting" && flow.cancelButton.visible,
              then: () => {
                  check(flow.sceneBody.text === "Sign in to Fastmail, then come back.", "the body, got " + flow.sceneBody.text)
                  signal("checking", { address: test.address })
              } },
            { what: "Fastmail signed in: the checks", until: () => flow.settled && flow.view === "browserCheck" && flow.signedInSteps.visible,
              then: () => {
                  check(flow.sceneTitle.text === "Checking your account", "the title, got " + flow.sceneTitle.text)
                  check(test.stepNames.join() === "done Signed in as " + test.address + ",run Mail,wait Sending,wait Calendar", "the steps, got " + test.stepNames)
                  check(flow.primaryButton.text === "Add account" && !flow.primaryButton.enabled, "Add account waits")
                  check(flow.backButton.visible && flow.backButton.text === "Cancel", "Cancel, got " + flow.backButton.text)
                  test.signedIn(2)
              } },
            { what: "Add this account?", until: () => flow.settled && flow.step === "fastmailConfirm" && flow.primaryButton.activeFocus,
              then: () => {
                  check(flow.sceneTitle.text === "Add this account?" && flow.sceneBody.text === "Fastmail signed you in as " + test.address + ".",
                        "the address, got " + flow.sceneBody.text)
                  check(test.stepNames.join() === "done Mail api.fastmail.com,done Sending api.fastmail.com,done Calendar 2 calendars", "the parts, got " + test.stepNames)
                  click(flow.primaryButton)
              } },
            { what: "Add account reaches the service, which cannot save in the demo", until: test.atService,
              then: () => {
                  check(flow.googleError.details.includes("demo cannot add accounts"), "the service's answer, got " + flow.googleError.details)
                  test.signedIn(null)
              } },
            { what: "an account with no calendar says so", until: () => flow.settled && flow.step === "fastmailConfirm",
              then: () => {
                  const calendar = flow.signedInSteps.steps[2]
                  check(calendar.state === "warn" && calendar.detail !== "", "the calendar warns, got " + JSON.stringify(calendar))
                  click(flow.anotherAccountButton)
              } },
            { what: "Use another account starts a new sign-in at the service", until: test.atService,
              then: () => {
                  check(flow.browserIssuer === "fastmail" && flow.browserSignedIn === null, "a new Fastmail sign-in")
                  test.signedIn(1)
              } },
            { what: "one calendar", until: () => flow.settled && flow.step === "fastmailConfirm",
              then: () => {
                  check(flow.signedInSteps.steps[2].meta === "1 calendar", "1 calendar, got " + flow.signedInSteps.steps[2].meta)
                  events.keyClick(Qt.Key_Escape, Qt.NoModifier, -1)
              } },
            { what: "Escape goes back to what was found", until: () => flow.settled && flow.view === "found",
              then: () => {
                  check(flow.browserSignedIn === null && flow.busy === "", "the sign-in is dropped")
                  click(flow.primaryButton)
              } },
            { what: "a sign-in that did not end", until: test.atService,
              then: () => signal("denied", { text: "Fastmail did not give Hyperbox access." }) },
            { what: "Sign-in stopped", until: () => flow.settled && flow.fastmailEnd === "stopped" && flow.sceneTitle.text === "Sign-in stopped",
              then: () => {
                  check(flow.primaryButton.text === "Sign in again" && flow.fastmailPasswordButton !== null, "Sign in again, and the app password")
                  signal("offline", { text: "Hyperbox is offline." })
              } },
            { what: "offline", until: () => flow.settled && flow.sceneTitle.text === "You are offline",
              then: () => {
                  check(flow.primaryButton.text === "Try again", "Try again, got " + flow.primaryButton.text)
                  signal("badClient", { text: "Fastmail did not accept Hyperbox." })
              } },
            { what: "Fastmail refused this device", until: () => flow.settled && flow.sceneTitle.text === "Fastmail did not accept Hyperbox",
              then: () => {
                  check(flow.primaryButton.visible && flow.primaryButton.text === "Use an app password", "the app password is the way on, got " + flow.primaryButton.text)
                  check(flow.fastmailPasswordButton === null, "no second link to it")
                  click(flow.primaryButton)
              } },
            { what: "the app password for the same address", until: () => flow.settled && flow.view === "password" && flow.passwordField.input.activeFocus,
              then: () => {
                  check(flow.address === test.address && flow.sceneTitle.text === "Sign in to Fastmail", "the address stays, got " + flow.sceneTitle.text)
                  check(flow.settings().imap.host === "imap.fastmail.com", "over IMAP")
                  click(flow.backButton)
              } },
            { what: "Back: the address, looked up again", until: () => flow.settled && flow.view === "address",
              then: () => click(flow.primaryButton) },
            { what: "the browser sign-in is offered again", until: () => flow.settled && flow.result === "fastmail" && flow.view === "found",
              then: () => click(flow.primaryButton) },
            { what: "the service answers once more", until: test.atService,
              then: () => signal("done", { text: "Fastmail added" }) },
            { what: "done holds for the first sync", until: () => flow.settled && flow.view === "syncing",
              then: () => flow.syncWaitMax = 0 },
            { what: "done adds the account", until: () => flow.settled && test.addedName === "Fastmail",
              then: () => {
                  flow.visible = false
                  settings.visible = true
              } },
            { what: "the account page has a Fastmail Sign-in row", until: () => flow.settled && accountPage.signInButton.visible,
              then: () => {
                  check(accountPage.browserSignInRow.title === "Fastmail account" && accountPage.browserSignInRow.description === "Signed in with Fastmail.",
                        "the row, got " + accountPage.browserSignInRow.description)
                  click(accountPage.signInButton)
              } },
            { what: "Sign in again asks to sign in again", until: () => test.signInAgainClicks === 1,
              then: () => accountPage.signInExpired = true },
            { what: "an ended sign-in is the main action", until: () => flow.settled && accountPage.signInButton.variant === "primary",
              then: () => check(accountPage.browserSignInRow.description === "Fastmail ended the sign-in. Mail, sending and calendar are paused until you sign in again.",
                                "what pauses, got " + accountPage.browserSignInRow.description) }
        ]
    }
}
