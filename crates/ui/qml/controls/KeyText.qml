import QtQuick
import Hyperbox.Ui

// A sentence with keys in it, each key drawn as caps (Settings › Keyboard: hint lines, notes,
// toasts, tooltips, problem lines). A key is written in the text as ⟦press‖press⟧ with the
// keymap's hints of its presses, and ⟦!…⟧ for a refused key (danger caps):
//     KeyText { text: qsTr("%1 keeps %2.").arg("⟦Enter⟧").arg("⟦G‖U⟧") }
// A key and the punctuation right after it never part; nor do "or" and the key after it. The
// words wrap; the width is the one-line width, up to what the parent gives.
Item {
    id: root

    property string text
    property QtObject style: Theme.text.row
    property real lineHeight: Theme.px(20)
    property color color: Theme.fgSubtle
    // 18: a key in a sentence; 20: the keys of a row (a note under a row title).
    property int keySize: 18
    property color keyColor: Theme.surface
    property color keyTextColor: Theme.fgMuted
    property int horizontalAlignment: Text.AlignLeft

    // The words and keys: [{ word, presses, refused, after }], `after` the punctuation that
    // follows a key, `word` a word (with "or" before a key it goes with that key).
    readonly property var parts: {
        const parts = []
        const pattern = /⟦(!?)([^⟧]*)⟧([.,:;!?)]*)|([^\s⟦]+)/g
        let match
        while ((match = pattern.exec(text)) !== null) {
            if (match[4] !== undefined) {
                parts.push({ word: match[4], presses: [], refused: false, after: "" })
                continue
            }
            const key = { word: "", presses: match[2].split("‖"), refused: match[1] === "!", after: match[3] }
            const last = parts[parts.length - 1]
            if (last && last.presses.length === 0 && last.word === qsTr("or")) {
                last.presses = key.presses
                last.refused = key.refused
                last.after = key.after
            } else {
                parts.push(key)
            }
        }
        return parts
    }
    // What a screen reader hears: the keys in the platform's words.
    readonly property string plainText: parts.map(p => [p.word].concat(p.presses.length
        ? [p.presses.map(k => KeyLabel.text(k)).join(" " + qsTr("then") + " ") + p.after] : []).filter(s => s !== "").join(" ")).join(" ")

    readonly property real naturalWidth: {
        let width = 0
        for (const item of flow.children) width += item.implicitWidth ?? 0
        return Math.ceil(width - space.advanceWidth)
    }
    // As a wrapping Text: its widest line (LayoutAudit reads text this way).
    readonly property int wrapMode: Text.WordWrap
    readonly property int elide: Text.ElideNone
    readonly property real contentWidth: Math.max(0, flow.implicitWidth - space.advanceWidth)
    implicitWidth: naturalWidth
    implicitHeight: flow.implicitHeight
    Accessible.role: Accessible.StaticText
    Accessible.name: plainText

    TextMetrics {
        id: space
        font: words.font
        text: " "
    }
    // The type the words take, for the space between them.
    Label {
        id: words
        visible: false
        style: root.style
    }

    Flow {
        id: flow
        // Each part ends in a space; the last one on a line may run past the edge.
        width: Math.min(root.width, root.naturalWidth + 1) + Math.ceil(space.advanceWidth)
        x: root.horizontalAlignment === Text.AlignHCenter ? Math.round((root.width - width + Math.ceil(space.advanceWidth)) / 2)
            : root.horizontalAlignment === Text.AlignRight ? root.width - width + Math.ceil(space.advanceWidth) : 0
        spacing: 0

        Repeater {
            model: root.parts
            delegate: Row {
                id: part
                required property var modelData
                readonly property bool hasKey: modelData.presses.length > 0
                spacing: 0
                height: root.lineHeight

                Label {
                    visible: part.modelData.word !== ""
                    anchors.verticalCenter: parent.verticalCenter
                    style: root.style
                    lineHeight: root.lineHeight
                    color: root.color
                    rightPadding: part.hasKey ? space.advanceWidth : 0
                    text: part.modelData.word
                }
                KeyCaps {
                    visible: part.hasKey
                    anchors.verticalCenter: parent.verticalCenter
                    presses: part.modelData.presses
                    size: root.keySize
                    keyColor: root.keyColor
                    textColor: part.modelData.refused ? Theme.danger : root.keyTextColor
                    edgeColor: part.modelData.refused ? Theme.danger : Theme.lineStrong
                }
                // Punctuation right after a key: 2 px from it.
                Label {
                    visible: part.modelData.after !== ""
                    anchors.verticalCenter: parent.verticalCenter
                    leftPadding: 2
                    style: root.style
                    lineHeight: root.lineHeight
                    color: root.color
                    text: part.modelData.after
                }
                Item {
                    width: space.advanceWidth
                    height: 1
                }
            }
        }
    }
}
