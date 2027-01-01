import QtQuick
import QtCore
import Hyperbox
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The folders used last are kept in the settings file for each
// account, the last one first and each once; a removed account leaves nothing.
Item {
    id: test
    width: 100
    height: 100
    readonly property bool busy: driver.busy
    property QtObject after: null
    readonly property var two: [{ id: 1, address: "lina@example.com" }, { id: 2, address: "omar@example.com" }]

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    // The file has the folders some time after a change.
    function stored() {
        file.sync()
        return JSON.parse(file.value("folders", "{}"))
    }
    function same(got, expected, what) { check(JSON.stringify(got) === JSON.stringify(expected), what + ": " + JSON.stringify(got)) }

    Settings {
        id: file
        location: AppInfo.settingsFile
        category: "move"
    }
    RecentFolders { id: before; accounts: test.two }
    Component { id: started; RecentFolders {} }

    Component.onCompleted: {
        same(before.of(1), [], "nothing at first")
        for (const folder of [11, 12, 13, 12]) before.use(1, folder)
        before.use(2, 21)
        before.use(9, 91)
        same(before.of(1), [12, 13, 11], "the last one first, each once")
        same(before.of(2), [21], "each account has its own")
        same(before.of(9), [], "an account that is not there")
        for (let i = 100; i < 150; ++i) before.use(2, i)
        check(before.of(2).length === before.kept && before.of(2)[0] === 149, "a limited number")
    }

    StepDriver {
        id: driver
        timeout: 4000
        steps: [
            { what: "the file has the folders", until: () => Object.keys(test.stored()).length === 2, then: () => {
                // The next start: the accounts come later.
                test.after = started.createObject(test)
                same(after.of(1), [], "no accounts yet")
                after.accounts = []
                after.accounts = test.two
                same(after.of(1), [12, 13, 11], "the same after a restart")
                after.accounts = [{ id: 1, address: "sara@example.com" }, test.two[1]]
                same(after.of(1), [], "another person has the id of a removed account")
                after.accounts = [test.two[1]]
            } },
            { what: "a removed account leaves nothing in the file", until: () => Object.keys(test.stored()).length === 1, then: () => {
                for (const bad of ["", "{", "[]", "null", "7", "{\"x\":1}"]) {
                    file.setValue("folders", bad)
                    file.sync()
                    const other = started.createObject(test, { accounts: test.two })
                    same(other.of(1), [], "a file that was changed by hand: " + bad)
                    other.use(1, 5)
                    same(other.of(1), [5], "it works again after: " + bad)
                }
            } }
        ]
    }
}
