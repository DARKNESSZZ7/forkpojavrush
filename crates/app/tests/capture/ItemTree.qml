import QtQuick
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Which parts of the window hold its items: the item tree of Main at start, each part with the
// count of the items under it and whether it shows. A part that does not show still costs the
// memory of every item, binding and context in it. Prints one `tree:` line per part that holds at
// least `floor` items, indented by depth:
//     python3 tools/hb.py capture crates/app/tests/capture/ItemTree.qml out.png 1440 900 dark
Item {
    id: test
    readonly property bool busy: true
    readonly property int floor: 250
    readonly property int depth: 9
    Loader {
        id: mainLoader
        sourceComponent: Main { width: 1440; height: 900 }
    }
    readonly property var main: mainLoader.item
    function kind(item) {
        const text = item.toString()
        return (item.objectName ? item.objectName + " " : "") + text.replace(/_QMLTYPE_\d+/, "").replace(/_QML_\d+/, "").replace(/\(0x[0-9a-f]+.*$/, "")
    }
    // The items under `item`, itself too.
    function count(item) {
        let n = 1
        for (const child of item.children ?? []) n += count(child)
        return n
    }
    function walk(item, level, shows) {
        const n = count(item)
        if (n < floor || level > depth) return
        const visible = shows && item.visible
        console.log("tree: " + "  ".repeat(level) + n + " " + kind(item) + (visible ? "" : "  (hidden)"))
        for (const child of item.children ?? []) walk(child, level + 1, visible)
    }
    property real since: 0
    function settled(ms) {
        if (!since) since = Date.now()
        return Date.now() - since >= ms
    }
    StepDriver {
        windows: test.main ? [test.main] : []
        timeout: 15000
        steps: [
            { what: "the window is up", until: () => !!test.main && test.settled(3000), then: () => {
                test.walk(test.main.contentItem, 0, true)
                Qt.exit(0)
              } }
        ]
    }
}
