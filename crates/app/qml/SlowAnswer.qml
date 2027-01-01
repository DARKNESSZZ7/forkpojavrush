import QtQuick

// The wait for a server's answer: a spinner shows after 400 ms, so a quick answer shows none, and
// after 3 s the person reads that the server is slow.
// An item: the collector of Qt 6.12 can drop the values of a live QtObject (QTBUG-152364).
Item {
    id: root

    visible: false

    property bool waiting: false
    readonly property bool spins: waiting && late
    readonly property bool slow: waiting && veryLate

    property bool late: false
    property bool veryLate: false
    onWaitingChanged: late = veryLate = false

    Timer { interval: 400; running: root.waiting; onTriggered: root.late = true }
    Timer { interval: 3000; running: root.waiting; onTriggered: root.veryLate = true }
}
