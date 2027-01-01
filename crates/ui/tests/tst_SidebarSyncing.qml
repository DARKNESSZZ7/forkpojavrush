import QtQuick
import Hyperbox.Ui
import "support"

// Under the name of an account, the sidebar says "Syncing…" in quiet words while its first sync goes
// on. Only a problem is red, such as a sign-in that expired.
Item {
    id: test
    readonly property bool busy: driver.busy
    width: 400
    height: 600
    property string health: ""
    property string healthText: ""

    Sidebar {
        id: panel
        height: 600
        accounts: [{ id: 1, name: "Work", tone: 2, address: "work@example.com", new: 0, unread: 0, rows: [], open: true,
                     health: test.health, healthText: test.healthText }]
        selectedAccount: 1
    }

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    function find(item, text) {
        if (!item.visible) return null
        if (item instanceof Label && item.text === text) return item
        for (const child of item.children) {
            const hit = find(child, text)
            if (hit) return hit
        }
        return null
    }
    function says(text, color) {
        const label = find(panel, text)
        check(label !== null && Qt.colorEqual(label.color, color), text + ": " + (label ? label.color + ", not " + color : "not there"))
    }

    StepDriver {
        id: driver
        steps: [
            { what: "no sync", until: () => find(panel, "work@example.com") !== null, then: () => {
                  says("work@example.com", Theme.fgSubtle)
                  health = "syncing"
                  healthText = "Syncing…"
                  says("Syncing…", Theme.fgSubtle)
                  health = "signIn"
                  healthText = "Sign-in expired"
                  says("Sign-in expired", Theme.danger)
              } },
        ]
    }
}
