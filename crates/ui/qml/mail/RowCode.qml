import QtQuick
import QtQuick.Templates as T
import Hyperbox.Ui

// The verification code of a new mail, in its list row (ThreadRow `code`): a pill at the start of
// the subject. A click copies the code (`clicked`) and does not reach the row, so the mail stays
// closed. The tooltip names the action, then says "Copied".
// Never dimmed and never cut: the subject after it gives way.
T.AbstractButton {
    id: root

    property string code
    property QtObject style: Theme.text.row
    property bool comfortable: false
    // The row is the open thread or is checked: its fill is stronger, so the hover step is smaller.
    property bool onSelected: false

    // The click area is the row's height, not the pill's. The line gives neither any room (ThreadRow).
    readonly property int reachAbove: comfortable ? 2 : 7
    readonly property int reachBelow: comfortable ? 8 : 7
    readonly property bool hasLetters: /[^0-9\s-]/.test(code)
    readonly property bool lit: enabled && (hovered && !down || copied)

    // "Copied" shows for durationCopied; the tooltip then stays closed until the pointer comes again.
    property bool copied: false
    property bool used: false
    function forget() {
        reset.stop()
        copied = false
        used = false
    }
    onCodeChanged: forget()
    onHoveredChanged: if (hovered && !copied) used = false
    onClicked: {
        used = true
        copied = true
        reset.restart()
        // A tooltip that still waits for its delay keeps the old one: open it now.
        tip.item?.open()
    }

    implicitWidth: Math.ceil(implicitContentWidth) + leftPadding + rightPadding
    implicitHeight: style.lineHeight + 2 + topInset + bottomInset
    topInset: reachAbove
    bottomInset: reachBelow
    leftPadding: 6
    rightPadding: 6
    topPadding: topInset + 1
    bottomPadding: bottomInset + 1

    hoverEnabled: true
    focusPolicy: Qt.NoFocus // as the row: the list holds focus, and the thread menu has the action
    Accessible.role: Accessible.Button
    Accessible.name: qsTr("Copy code %1").arg(code)
    Accessible.description: copied ? qsTr("Copied") : ""

    contentItem: Label {
        style: root.style
        font.weight: 600
        // Digits of one width; in a code with letters, the shapes that tell 0 from O and 1 from l.
        font.features: root.hasLetters ? { "ss09": 1, "ss05": 1 } : { "tnum": 1 }
        font.letterSpacing: root.hasLetters ? 0.02 * root.style.font.pixelSize : 0
        text: root.code
    }
    background: Rectangle {
        radius: Theme.radiusSm
        color: !root.lit ? Theme.codeFill : root.onSelected ? Theme.codeFillOpenHover : Theme.codeFillHover
        StateFade on color { instant: () => root.lit || root.down }
    }

    Timer {
        id: reset
        interval: Theme.timing.durationCopied
        onTriggered: root.copied = false
    }

    // Made on the first hover or click and then kept, so it can fade out (as MailTimestamp).
    readonly property bool tooltipWanted: copied || (hovered && !used)
    property bool tooltipMade: false
    onTooltipWantedChanged: if (tooltipWanted) tooltipMade = true
    Loader {
        id: tip
        active: root.tooltipMade || root.tooltipWanted
        sourceComponent: Tooltip {
            parent: root
            y: root.height - root.bottomInset + Theme.space2
            delay: root.copied || TooltipState.open > 0 ? 0 : Theme.timing.delayTooltip
            text: root.used ? qsTr("Copied") : qsTr("Copy code")
            visible: root.tooltipWanted
        }
    }
}
