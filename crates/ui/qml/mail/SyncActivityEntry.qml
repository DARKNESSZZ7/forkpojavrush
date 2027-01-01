import QtQuick
import QtQuick.Layouts
import Hyperbox.Ui

// One entry of the Sync activity popover: { name, tone, detail } for an account that syncs. A change of
// a whole folder also has `progress` (0 … 1, or -1), `paused`, its account's mark (`letter`, `iconPath`,
// `avatar`), and `leaving` when it is finished: it fades, then the ones below it close up.
Item {
    id: root

    property var entry: ({})
    readonly property bool leaving: entry.leaving ?? false
    property real room: 1

    implicitHeight: (content.implicitHeight + Theme.space2) * room
    clip: room < 1
    // The next entry takes this place when the finished one is gone.
    onLeavingChanged: {
        leave.stop()
        if (leaving && Theme.motionScale > 0) return leave.start()
        content.opacity = 1
        room = 1
    }
    SequentialAnimation {
        id: leave
        NumberAnimation { target: content; property: "opacity"; to: 0; duration: Theme.duration.exit }
        NumberAnimation {
            target: root; property: "room"; to: 0
            duration: Theme.duration.base
            easing.type: Easing.BezierSpline
            easing.bezierCurve: Theme.easing.standard
        }
    }

    ColumnLayout {
        id: content
        anchors { left: parent.left; right: parent.right; top: parent.top; topMargin: Theme.space2 }
        spacing: 4
        RowLayout {
            Layout.fillWidth: true
            spacing: 6
            AccountMark {
                Layout.alignment: Qt.AlignTop
                Layout.topMargin: glyph ? 3 : 5
                tone: root.entry.tone ?? 1
                glyph: root.entry.progress !== undefined
                letter: root.entry.letter ?? ""
                iconPath: root.entry.iconPath ?? ""
                avatar: root.entry.avatar ?? ""
                size: 12
                Accessible.ignored: true
            }
            ColumnLayout {
                Layout.fillWidth: true
                Layout.minimumWidth: 0
                spacing: 0
                Label {
                    Layout.fillWidth: true
                    style: Theme.text.row
                    text: root.entry.name ?? ""
                    elide: Text.ElideRight
                }
                Label {
                    Layout.fillWidth: true
                    style: Theme.text.caption
                    color: Theme.fgMuted
                    font.features: { "tnum": 1 }
                    text: root.entry.detail ?? ""
                    wrapMode: Text.Wrap
                }
            }
        }
        ProgressLine {
            visible: (root.entry.progress ?? -1) >= 0
            Layout.fillWidth: true
            Layout.leftMargin: 18
            value: Math.max(0, root.entry.progress ?? 0)
            color: Theme.lineStrong
            fillColor: root.entry.paused ? Theme.fgSubtle : Theme.accentSolid
        }
    }
}
