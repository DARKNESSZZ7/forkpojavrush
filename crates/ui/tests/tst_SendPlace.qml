import QtQuick
import QtTest
import Hyperbox.Ui
import "support"

// Run by crates/app/tests/qml.rs. Send and its arrow end at the right padding of the row they are
// in: 10 px from the edge of a reply and 12 px from the edge of a new message. The menu and the pickers take
// no place beside them: not before their first use, not while they are open, and not after.
Item {
    id: test
    width: 900
    height: 900
    readonly property bool busy: driver.busy
    readonly property var forms: [[reply, 10], [form, 12]]

    function check(ok, what) { if (!ok) driver.fail(what) }
    function checkPlaces(when) {
        for (const [box, padding] of forms) {
            const last = box.sendButton.menuButton
            const gap = box.width - last.mapToItem(box, last.width, 0).x
            check(Math.abs(gap - padding) < 0.5, when + ": Send later is " + padding + " px from the edge of " + (box === reply ? "the reply" : "the message") + ", got " + gap)
        }
    }

    InlineReply {
        id: reply
        x: 20
        y: 560
        width: 700
        recipients: [{ name: "Lina Haddad", email: "lina@example.com", field: "to" }]
    }
    ComposeForm {
        id: form
        x: 20
        width: 700
        height: 520
        recipients: [{ name: "Lina Haddad", email: "lina@example.com", field: "to" }]
    }

    // What opens from the row: [the function that opens it, the part].
    readonly property var parts: [["openMenu", "menu"], ["openPicker", "picker"], ["openRemindPicker", "remindPicker"]]
    StepDriver {
        id: driver
        timeout: 5000
        steps: [{ what: "both composers", until: () => reply.sendButton.sendButton.width > 0 && form.sendButton.sendButton.width > 0,
                  then: () => test.checkPlaces("at first") }]
            .concat(...test.forms.map(([box]) => box.sendButton).map(row => [].concat(...test.parts.map(([open, part]) => [
                { what: open, until: () => row.sendButton.width > 0, then: () => row[open]() },
                { what: part + " is open", until: () => row[part].visible, then: () => {
                      test.checkPlaces("with " + part + " open")
                      row[part].close()
                  } },
                { what: part + " is closed", until: () => !row[part].visible, then: () => test.checkPlaces("after " + part) }
            ]))))
    }
}
