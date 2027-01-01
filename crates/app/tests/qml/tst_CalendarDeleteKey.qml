import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The delete key of a Mac laptop sends Backspace, and that of a
// full keyboard sends Delete: each asks to delete the event with the focus, in the week, in the
// month and in the list of a full day. On an event that cannot be deleted neither does anything.
Item {
    id: test
    width: 1280
    height: 800
    readonly property bool busy: driver.busy
    TestEvent { id: input }
    CalendarWeekPage { id: page; anchors.fill: parent; weekModel: fake; demoMode: true }
    QtObject {
        id: fake
        property string initialDate: "2026-11-12"
        property string weekJson: "{}"
        property string error: ""
        property bool onlineMode: false
        property int writes: 0
        signal calendarStatus(string key, string state, string message)
        signal openConsent(string url)
        signal refreshFinished(string key, string start, string state, string message, real retryAfterSeconds)
        signal eventCreated(string requestId, string error, bool uncertain)
        signal writeConsentChanged(string requestId, bool waiting)
        function newEventId() { return "delete-key" }
        function actOnEvent(key, etag, verb, scope, id, seen) { ++writes }
        function loadMonth(start, scope, hidden) { loadWeek(start, scope, hidden) }
        function loadWeek(start, scope, hidden) {
            const first = new Date(start + "T12:00:00")
            const day = Math.round((new Date(2026, 10, 11, 12) - first) / 86400000)
            const events = Array.from({ length: 12 }, (_, i) => ({
                key: "e:" + i, accountId: 1, calendarKey: "c:1", account: "Work", calendar: "Team",
                title: i === 1 ? "Of someone else" : "Event " + i, column: 0, columns: 1, tone: 1, shade: 1,
                day, span: 1, startMinute: 480 + 60 * i, endMinute: 540 + 60 * i,
                startMs: new Date(2026, 10, 11, 8 + i).getTime(), endMs: new Date(2026, 10, 11, 9 + i).getTime(), allDay: false,
                startDate: "2026-11-11", endDate: "2026-11-11", etag: "rev", seen: "seen", guests: [], response: "yes",
                recurringInstance: false, pending: false, webUrl: "", joinUrl: "", meetingProvider: "",
                canRemove: false, canRespond: false, editable: i !== 1, cancelled: false
            }))
            weekJson = JSON.stringify({ startDate: start, accounts: [{ key: "a:1", name: "Work", tone: 1,
                calendars: [{ key: "c:1", name: "Team", shade: 1, writable: true, primary: true }] }], events })
        }
    }
    function find(item, match) {
        if (!item) return null
        if (match(item)) return item
        for (const child of item.children) {
            const hit = find(child, match)
            if (hit) return hit
        }
        return null
    }
    function month() { return find(page, i => i.followAcross !== undefined && i.anchor !== undefined) }
    // In the view that is on: a block of the week, or a line of the month.
    function event(key) {
        const inMonth = page.viewMode === "month"
        return find(inMonth ? month() : page, i => i.visible && i.activeFocusOnTab !== undefined && i.occurrence?.key === key && i.height > 0
            && (inMonth || i.timeLabel !== undefined))
    }
    function panel() { return find(page, i => i.item?.objectName === "calendarEventAction")?.item }
    function overflow() { return find(page, i => i.item?.objectName === "calendarMonthOverflow")?.item }
    function more() { return find(month(), i => i.visible && String(i.objectName).startsWith("monthMore_") && i.width > 0) }
    function check(ok, what) { if (!ok) throw new Error(what) }
    function press(key) { input.keyClick(key, Qt.NoModifier, -1) }
    // The steps of one key on the event `event:key` of the view that is open.
    function asks(name, key, code) {
        return [
            { what: name + ": the event is there", until: () => !panel()?.visible && !!event(key),
              then: () => { event(key).forceActiveFocus(Qt.TabFocusReason); press(code) } },
            { what: name + " asks to delete the event", until: () => panel()?.opened,
              then: () => {
                  check(panel().deleting && !fake.writes, name + ": it asks first")
                  press(Qt.Key_Escape)
              } }
        ]
    }
    function asksNothing(name, key, code) {
        return [
            { what: name + ": the event is there", until: () => !panel()?.visible && !!event(key),
              then: () => {
                  event(key).forceActiveFocus(Qt.TabFocusReason)
                  press(code)
                  check(!panel()?.visible, name + " does nothing")
              } }
        ]
    }
    StepDriver {
        id: driver
        interval: 50
        timeout: 5000
        steps: [
            ...test.asks("Delete in the week", "e:0", Qt.Key_Delete),
            ...test.asks("Backspace in the week", "e:0", Qt.Key_Backspace),
            ...test.asksNothing("Backspace on the event of someone else", "e:1", Qt.Key_Backspace),
            { what: "the week is done", until: () => !panel()?.visible, then: () => page.changeView("month", true) },
            { what: "the month shows", until: () => page.shownMode === "month" && !page.pending && month().visible && !month().moving, then: () => {} },
            ...test.asks("Delete in the month", "e:0", Qt.Key_Delete),
            ...test.asks("Backspace in the month", "e:0", Qt.Key_Backspace),
            ...test.asksNothing("Backspace in the month on the event of someone else", "e:1", Qt.Key_Backspace),
            { what: "the button of a full day", until: () => !!more(), then: () => input.mouseClick(more(), 8, 8, Qt.LeftButton, Qt.NoModifier, -1) },
            { what: "the list of a full day", until: () => overflow()?.opened,
              then: () => {
                  // The second row is the event of someone else.
                  press(Qt.Key_Down)
                  press(Qt.Key_Backspace)
                  check(overflow().opened && !panel()?.visible, "Backspace in the list on the event of someone else does nothing")
                  press(Qt.Key_Down)
                  press(Qt.Key_Backspace)
              } },
            { what: "Backspace in the list of a full day asks to delete the event", until: () => panel()?.opened,
              then: () => {
                  check(panel().deleting && !fake.writes, "the list asks first")
                  press(Qt.Key_Escape)
              } },
            { what: "the panel closes", until: () => !panel().visible, then: () => {} }
        ]
    }
}
