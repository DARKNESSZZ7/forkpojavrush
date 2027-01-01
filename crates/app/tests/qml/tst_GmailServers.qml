import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The Gmail page always uses Google's servers: an address on any
// domain, and an address that another page found other servers for. Its app password stays on the
// page: the server form and the next provider's page start with an empty password, and no calendar
// server is asked. The demo connects to no server, so the test sends the answers of the check.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property string address: "lina@example.com"
    readonly property string appPassword: "abcd efgh ijkl mnop"

    function check(ok, what) {
        if (!ok) console.error("FAIL: " + what)
    }
    function click(item) {
        check(item && item.visible && item.enabled, "clickable: " + (item ? item.text : "null"))
        if (item) events.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
    }
    function type(field, text) {
        field.input.forceActiveFocus()
        field.input.selectAll()
        for (const c of text) events.keyClickChar(c, Qt.NoModifier, -1)
    }
    function server(host, port) { return { host: host, port: port, security: "tls" } }
    // What a lookup of the domain can answer: its own servers, with JMAP.
    function otherFound() {
        return {
            address: test.address, duplicate: false, known: "", name: "example.com", source: "autoconfig", from: "autoconfig",
            verified: true, calendar: false, calendar_host: null, profile: "generic", fallback_user: "lina",
            help: { app_password: null, settings: null, plans: null }, jmap: "https://jmap.example.com/session",
            settings: { imap: server("imap.example.com", 993), smtp: server("smtp.example.com", 465), user: test.address, sent_copy: true }
        }
    }
    function checkGoogle(what) {
        const request = flow.checkRequest()
        check(request.google === true, what + ": the request is for Google")
        check(request.settings.imap.host === "imap.gmail.com" && request.settings.smtp.host === "smtp.gmail.com",
              what + ": Google's servers, got " + request.settings.imap.host + " and " + request.settings.smtp.host)
        check(!request.jmap && !request.fallback_user, what + ": no other server or login")
        check(request.address === test.address && request.settings.user === test.address, what + ": the typed address")
    }

    TestEvent { id: events }

    AddAccount {
        id: flow
        anchors.fill: parent
        firstRun: false
        openUrl: url => {}
    }

    StepDriver {
        id: driver
        timeout: 3000
        steps: [
            { what: "the chooser", until: () => flow.settled && flow.step === "welcome",
              then: () => click(flow.googleButton) },
            { what: "the Gmail page takes an address on any domain", until: () => flow.settled && flow.step === "gmailPassword",
              then: () => {
                  type(flow.addressField, test.address)
                  type(flow.passwordField, test.appPassword)
                  click(flow.primaryButton)
              } },
            { what: "it checks Google's servers", until: () => flow.busy === "imap",
              then: () => {
                  checkGoogle("a typed address")
                  AccountSetup.checked(JSON.stringify({ ok: false, side: "imap", kind: "not_found" }))
              } },
            { what: "the server form starts without the app password", until: () => flow.settled && flow.step === "manual",
              then: () => {
                  check(flow.password === "" && flow.passwordField.text === "", "an empty password in the form")
                  click(flow.backButton)
              } },
            { what: "Back: the Gmail page, with other servers found before", until: () => flow.settled && flow.step === "gmailPassword",
              then: () => {
                  type(flow.passwordField, test.appPassword)
                  flow.fill(test.otherFound())
                  click(flow.primaryButton)
              } },
            { what: "it still checks Google's servers", until: () => flow.busy === "imap",
              then: () => {
                  checkGoogle("other servers found before")
                  AccountSetup.checked(JSON.stringify({ ok: true, settings: flow.checkRequest().settings, can_move: true, has_archive: false }))
              } },
            { what: "the check passed", until: () => flow.settled && flow.step === "limits",
              then: () => {
                  const record = flow.saveRequest()
                  check(record.google === true && record.profile === "google" && record.jmap === null, "the save is for Google")
                  click(flow.primaryButton)
                  check(flow.busy === "saving", "the save is next, with no calendar check, got " + flow.busy)
              } },
            // The demo saves no account.
            { what: "the save ended", until: () => flow.settled && flow.busy === "" && flow.problemKind === "failed",
              then: () => click(flow.backButton) },
            { what: "the Gmail page again", until: () => flow.settled && flow.step === "gmailPassword",
              then: () => {
                  check(flow.password !== "", "it keeps the app password")
                  click(flow.backButton)
              } },
            { what: "Back: the page before starts without the app password", until: () => flow.settled && flow.step === "welcome",
              then: () => {
                  check(flow.password === "", "an empty password")
                  check(flow.found === null, "no servers of Google for the next provider")
              } }
        ]
    }
}
