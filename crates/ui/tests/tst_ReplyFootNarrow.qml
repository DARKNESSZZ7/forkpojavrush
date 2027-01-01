import QtQuick
import QtTest
import Hyperbox.Ui
import "support"

// Run by crates/app/tests/qml.rs. Every button at the foot of a reply is in the reply, also in the
// narrowest pane: a window of 360 px with the app rail beside it. Send then has a row of its own at the
// right, under the others. With room for all of them there is one row, 48 px high. The width goes in one
// step, as a reply that opens, and in small steps, as a window that a person makes smaller.
Item {
    id: test
    readonly property bool busy: driver.busy
    width: 900
    height: 700

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    TestEvent { id: events }
    property int sends: 0

    InlineReply {
        id: reply
        width: 640
        senders: [{ name: "Sam", address: "sam@example.com" }]
        fromAddress: "sam@example.com"
        recipients: [{ name: "Lina Haddad", email: "lina@example.com", field: "to" }]
        canMore: true
        // A new reply. Its row has the largest minimum width: a status text can get shorter.
        status: ""
        onSendClicked: test.sends++
    }
    readonly property Item send: reply.sendButton.sendButton
    function buttonsOf(item) {
        return Array.from(item.children).filter(c => c.visible).reduce((all, c) => all.concat(c.clicked !== undefined ? [c] : buttonsOf(c)), [])
    }
    function placeOf(item) { return item.mapToItem(reply, 0, 0, item.width, item.height) }
    // All of them in the reply, and none over another one.
    function inReply() {
        const all = buttonsOf(reply.foot)
        check(all.length >= 7, "the buttons show: " + all.length)
        const places = all.map(placeOf)
        places.forEach((p, i) => {
            check(p.x >= 0 && p.right <= reply.width && p.bottom <= reply.height, `${all[i].text} is in the reply of ${reply.width}: ${p}`)
            places.slice(i + 1).forEach((q, j) => check(p.right <= q.x || q.right <= p.x || p.bottom <= q.y || q.bottom <= p.y, `${all[i].text} is not over ${all[i + 1 + j].text}: ${p} and ${q}`))
        })
    }
    property real oneRow: 0
    readonly property var narrower: Array.from({ length: 101 }, (_, i) => 436 - 2 * i)
    function slowly(widths) {
        return widths.map(w => ({
            what: "slowly to " + w, then: () => {
                inReply()
                reply.width = w
            }
        }))
    }

    StepDriver {
        id: driver
        steps: [
            { what: "a wide reply", then: () => {
                  inReply()
                  test.oneRow = reply.foot.height
              } },
            ...slowly(narrower),
            { what: "narrow in small steps", then: () => {
                  inReply()
                  check(reply.foot.height > test.oneRow, "Send has a row of its own: " + reply.foot.height)
                  events.mouseClick(send, send.width / 2, send.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
                  check(test.sends === 1, "a click sends: " + test.sends)
              } },
            ...slowly(narrower.slice().reverse()),
            { what: "wide again", then: () => {
                  inReply()
                  check(reply.foot.height === test.oneRow, "one row again: " + reply.foot.height + ", was " + test.oneRow)
                  reply.status = "Draft saved"
                  reply.width = 236
              } },
            { what: "narrow in one step", then: () => {
                  inReply()
                  check(reply.foot.height > test.oneRow, "Send has a row of its own after one step: " + reply.foot.height)
              } },
        ]
    }
}
