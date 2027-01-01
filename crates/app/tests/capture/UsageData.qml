import QtQuick
import Hyperbox
import Hyperbox.Ui

// Captures of what the welcome page says about usage data (artboard Welcome, usage), as a build
// that sends. The out file's name picks the state: the line; with "-dialog" the dialog, with
// "-off" its box off.
//   HYPERBOX_DEMO_USAGE_NOTICE=1 hyperbox-capture file://$PWD/crates/app/tests/capture/UsageData.qml /tmp/welcome-dialog-off.png 1280 800 dark
Item {
    id: test
    property bool busy: true
    readonly property string name: Qt.application.arguments.filter(a => !a.startsWith("-qmljsdebugger="))[2].replace(/^.*\//, "")

    AddAccount {
        id: flow
        anchors.fill: parent
        firstRun: true
    }
    readonly property bool shown: flow.settled && flow.usageLine.visible
    onShownChanged: if (shown) wait.start()
    Timer {
        id: wait
        interval: 400
        onTriggered: {
            if (!test.name.includes("-dialog")) { test.busy = false; return }
            flow.usageDialog.open()
            if (test.name.includes("-off")) flow.usageDialog.share.checked = false
            settle.start()
        }
    }
    Timer { id: settle; interval: 600; onTriggered: test.busy = false }
}
