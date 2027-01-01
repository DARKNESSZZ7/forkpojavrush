import QtQuick
import Hyperbox.Ui

// The path of a folder on one line: quiet parents and the folder itself in the full text color.
// A path that is too wide loses its middle ("Clients › … › 2026"): the first and the last part
// stay, and a part with a mark goes last. When that is not enough, the first part ends in an
// ellipsis, then the last.
//     FolderPath { parts: ["Clients", "Acme", "2026"]; marks: [[], [], [[0, 4]]] }
// `marks`: for each part the [from, to] ranges to mark (mark.hb-mark: the highlight fill, radius
// 2 px, 1 px wider at each side, with the full text color). The names come from a server: they are
// never read as markup.
Item {
    id: root

    property var parts: []
    property var marks: []
    property QtObject style: Theme.text.control
    // The style of the folder itself, when it differs from its parents (a chip in the reader).
    property QtObject lastStyle: style
    property color color: Theme.fg
    property color quietColor: Theme.fgSubtle

    readonly property string text: parts.join(" › ")
    // The path does not show whole: a tooltip can say it.
    readonly property bool cut: implicitWidth - width >= 1

    // The room of the whole path, also while it is cut.
    implicitWidth: widthOf(parts)
    implicitHeight: Math.round(style?.lineHeight ?? 18)
    Accessible.role: Accessible.StaticText
    Accessible.name: text

    // One line each: a line break or a tab in a name takes the place of one space.
    readonly property var names: plain(parts)
    readonly property real gap: room("›") + 10
    function plain(path) { return path.map(name => String(name).replace(/\s/g, " ")) }
    function room(text, last = false) { return Math.ceil((last ? lastMetrics : metrics).advanceWidth(text)) }
    // The room that a path takes in these styles when it gets at most `most`: a line of paths asks
    // before it makes them.
    function widthOf(path, most = Infinity) { return taken(split(plain(path), [], most)) }
    function taken(pieces) { return pieces.reduce((sum, piece) => sum + piece.width, 0) + Math.max(0, pieces.length - 1) * gap }

    readonly property var pieces: split(names, marks, width)
    // What shows in `width`: [{ part (its index, -1 for the ellipsis), width, cut }].
    function split(names, marks, width) {
        const last = names.length - 1
        const widths = names.map((name, i) => room(name, i === last)), dots = room("…")
        const gone = new Set()
        const list = () => {
            const out = []
            for (let i = 0; i <= last; i++) {
                if (!gone.has(i)) out.push({ part: i, width: widths[i], cut: false })
                else if (out[out.length - 1].part >= 0) out.push({ part: -1, width: dots, cut: false })
            }
            return out
        }
        const over = out => taken(out) - width
        let shown = list()
        if (last < 0 || over(shown) < 1) return shown
        const middle = names.map((name, i) => i).slice(1, -1)
        const marked = i => (marks[i]?.length ?? 0) > 0
        for (const i of middle.filter(i => !marked(i)).concat(middle.filter(marked))) {
            gone.add(i)
            shown = list()
            if (over(shown) < 1) return shown
        }
        // Two letters of the first part stay readable.
        for (const [piece, least] of [[shown[0], last > 0 ? 2.5 * metrics.font.pixelSize : 0], [shown[shown.length - 1], 0]]) {
            const rest = over(shown)
            if (rest <= 0) break
            const cutTo = Math.max(Math.min(least, piece.width), piece.width - rest)
            piece.cut = cutTo < piece.width
            piece.width = cutTo
        }
        return shown
    }

    function slices(part, name) {
        const out = []
        let at = 0
        for (const [from, to] of marks[part] ?? []) {
            if (from > at) out.push({ from: at, to: from, marked: false })
            out.push({ from, to, marked: true })
            at = to
        }
        return at < name.length ? out.concat({ from: at, to: name.length, marked: false }) : out
    }

    component Metrics: FontMetrics {
        required property QtObject style
        font.family: style?.font.family ?? ""
        font.pixelSize: style?.font.pixelSize ?? 14
        font.weight: style?.font.weight ?? Font.Normal
        font.letterSpacing: style?.font.letterSpacing ?? 0
    }
    Metrics { id: metrics; style: root.style }
    Metrics { id: lastMetrics; style: root.lastStyle }

    Row {
        anchors.verticalCenter: parent.verticalCenter

        Repeater {
            // The count, so a letter typed in a picker keeps the items.
            model: root.pieces.length
            delegate: Row {
                id: piece
                required property int index
                readonly property var shown: root.pieces[index] ?? { part: -1, width: 0, cut: false }
                readonly property string name: shown.part < 0 ? "…" : root.names[shown.part] ?? ""
                readonly property bool own: shown.part === root.names.length - 1
                readonly property FontMetrics fonts: own ? lastMetrics : metrics

                Label {
                    visible: piece.index > 0
                    width: root.gap
                    horizontalAlignment: Text.AlignHCenter
                    style: root.style
                    color: root.quietColor
                    text: "›"
                }
                Item {
                    objectName: "folderPathPart"
                    width: piece.shown.width
                    height: root.implicitHeight
                    clip: piece.shown.cut

                    // A slice for each change of mark. Each has the whole name, cut to its letters:
                    // joined letters stay joined, and a mark has its own text color.
                    Repeater {
                        model: root.slices(piece.shown.part, piece.name)
                        delegate: Item {
                            id: slice
                            required property var modelData
                            readonly property real from: piece.fonts.advanceWidth(piece.name.slice(0, modelData.from))
                            readonly property real to: modelData.to < piece.name.length ? piece.fonts.advanceWidth(piece.name.slice(0, modelData.to)) : Math.max(from, label.width)
                            x: label.effectiveHorizontalAlignment === Text.AlignRight ? label.width - to : from
                            width: to - from
                            height: label.height

                            Rectangle {
                                objectName: "folderPathMark"
                                visible: slice.modelData.marked
                                anchors { fill: parent; leftMargin: -1; rightMargin: -1 }
                                radius: 2
                                color: Theme.highlight
                            }
                            Item {
                                anchors.fill: parent
                                clip: slice.width < label.width

                                Label {
                                    id: label
                                    x: -slice.x
                                    width: piece.shown.width
                                    style: piece.own ? root.lastStyle : root.style
                                    color: slice.modelData.marked || piece.own ? root.color : root.quietColor
                                    elide: piece.shown.cut ? Text.ElideRight : Text.ElideNone
                                    text: piece.name
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
