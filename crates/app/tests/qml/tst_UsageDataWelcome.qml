// env: HYPERBOX_DEMO_USAGE_NOTICE=1
import QtQuick
import QtTest
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs, as a build that sends. The first run's welcome page says that
// Hyperbox collects usage data (artboard Welcome, usage): the person who goes on was told, "See
// more" opens the dialog, its link opens the privacy page, and the box turns the data off.
Item {
    id: test
    readonly property bool busy: driver.busy
    property var opened: []

    function check(ok, what) {
        if (!ok) console.error("FAIL: " + what)
    }
    function find(item, pred) {
        if (pred(item)) return item
        for (const child of item.children) {
            const found = find(child, pred)
            if (found) return found
        }
        return null
    }
    function button(item, text) {
        return find(item, i => i.visible && i.text === text && i.clicked !== undefined)
    }
    function click(item, x, y) {
        check(item && item.visible && item.enabled, "clickable: " + item?.text)
        if (item) events.mouseClick(item, x ?? item.width / 2, y ?? item.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
    }
    function key(k) { events.keyClick(k, Qt.NoModifier, -1) }
    // The label turns the box, as the box does.
    function clickLabel(dialog) { click(find(dialog.contentItem, i => i.text === "Share usage data" && i.clicked === undefined)) }
    TestEvent { id: events }

    AddAccount {
        id: flow
        anchors.fill: parent
        firstRun: true
        openUrl: url => test.opened.push(String(url))
    }
    readonly property var dialog: flow.usageDialog

    StepDriver {
        id: driver
        timeout: 3000
        steps: [
            { what: "the welcome page shows the line", until: () => flow.settled && flow.step === "welcome" && flow.usageLine.visible,
              then: () => {
                  check(Analytics.sends && Analytics.enabled && !Analytics.told, "on, and not told yet")
                  const page = flow.scenePage
                  check(flow.usageLine.y + flow.usageLine.height + 20 === page.contentItem.height, "20 px above the page's bottom")
                  check(Math.abs(flow.usageLine.x + flow.usageLine.width / 2 - page.width / 2) <= 1, "centered")
                  click(flow.usageLink)
              } },
            { what: "See more opens the dialog", until: () => dialog.opened,
              then: () => {
                  check(dialog.share.checked, "the box is on")
                  check(!button(dialog.contentItem, "Cancel"), "one way out: no Cancel")
                  check(button(dialog.contentItem, "Done").activeFocus, "the focus starts on Done")
                  dialog.policy.forceActiveFocus()
                  key(Qt.Key_Return)
                  check(test.opened.length === 1 && test.opened[0] === "https://hyperbox.email/privacy", "Return opens the policy, got " + test.opened)
                  check(dialog.opened, "the dialog stays")
                  dialog.policy.linkActivated("")
                  check(test.opened.length === 2, "a click on the link opens it")
                  click(button(dialog.contentItem, "Done"))
              } },
            { what: "Done with the box on changes nothing", until: () => !dialog.visible,
              then: () => {
                  check(Analytics.enabled && !Analytics.told, "on, and still not told: the person has not gone on")
                  click(flow.otherButton)
              } },
            { what: "the next page has no line, and the person was told", until: () => flow.settled && flow.step === "address",
              then: () => {
                  check(Analytics.told && Analytics.enabled, "told")
                  check(!flow.usageLine.visible, "no line")
                  key(Qt.Key_Escape)
              } },
            { what: "back on the welcome page", until: () => flow.settled && flow.step === "welcome" && flow.usageLine.visible,
              then: () => click(flow.usageLink) },
            { what: "the dialog opens again", until: () => dialog.opened,
              then: () => {
                  click(dialog.share)
                  check(!dialog.share.checked, "a click turns the box off")
                  clickLabel(dialog)
                  check(dialog.share.checked, "the label turns it on")
                  clickLabel(dialog)
                  check(!dialog.share.checked && Analytics.enabled, "off, and nothing applies before the close")
                  key(Qt.Key_Escape)
              } },
            { what: "Esc applies it: the data is off and the line goes", until: () => !dialog.visible && !Analytics.enabled,
              then: () => check(!flow.usageLine.visible, "no line") },
            { what: "the page has the focus again", until: () => flow.googleButton.activeFocus }
        ]
    }
}
