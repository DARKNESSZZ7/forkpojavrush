import QtQuick
import Hyperbox

// The open thread after the person took it out of the folder on screen: its row leaves the list,
// and the reader keeps it until another row is current (board Folders, state remove-done).
QtObject {
    id: root

    required property var list
    required property ThreadListModel model
    property real thread: -1
    // Where its row was: the row after it has this place now.
    property int row: -1

    // Before the row leaves: the list gives its place to no other row.
    function keep(id) {
        const at = model.rowOf(id)
        if (at < 0) return
        row = at
        thread = id
        list.currentIndex = -1
    }
    function release() { thread = -1 }
    // The thread goes from the reader too: the next one opens, as after an archive.
    function leave() {
        if (thread < 0) return
        const next = Math.min(row, list.listView.count - 1)
        if (next >= 0) list.currentIndex = next
        release()
    }
    // Undo, or a server that refused: the row is in the list again.
    function returned() {
        const at = thread < 0 ? -1 : model.rowOf(thread)
        if (at < 0) return
        list.currentIndex = at
        list.listView.positionViewAtIndex(at, ListView.Contain)
    }

    property list<QtObject> parts: [
        // The row that is current now is the thread of the reader first, then this one goes: the
        // reader never has nothing in between.
        Connections {
            target: root.list
            function onCurrentIndexChanged() { if (root.list.currentIndex >= 0) root.release() }
        },
        Connections {
            target: root.model
            enabled: root.thread >= 0
            function onRowsInserted() { Qt.callLater(root.returned) }
        }
    ]
}
