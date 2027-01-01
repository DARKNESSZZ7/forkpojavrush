import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import Hyperbox.Ui

// Ctrl K from anywhere: one box for actions, folders, people and threads, grouped in that order. The
// owner matches `query` and sets `groups`:
//     CommandPalette {
//         groups: [{ title: qsTr("Actions"), items: [{ label: qsTr("Archive thread"), icon: "archive", kbd: "E" }] },
//                  { title: qsTr("Folders"), items: [{ label: "Archive", hint: "Fastmail", account: 2 }] }]
//         onQueryChanged: …
//         onActivated: item => …
//     }
// An item is { label, hint, icon, account (tone 1 … 4), person, kbd, current, path, marks, off, side,
// tip }; a `current` item (the thread's folder in the Move picker) shows a check. It and an `off` one
// cannot be picked: `side` at its end and `tip`, its tooltip, say why. A folder has its `path` with
// the `marks` of FolderPath in place of the label. `unmarked`: its label shows no match. `keep`: the
// palette stays open when it is picked; while its work runs it is `busy`. A group without a title has no heading. Pickers
// built on it set `prefix` ("Move to") and `placeholder`. Up and Down move the active item at once,
// Enter picks it and closes, Esc closes and gives the focus back.
T.Popup {
    id: control

    property var groups: []
    property alias query: input.text
    property bool loading: false
    // A picker's label in the input row, instead of the search icon.
    property string prefix
    property string placeholder: qsTr("Type a command, folder, or person")
    // The accessible name when there is no prefix.
    property string title: qsTr("Command palette")
    // One line under the input: why Enter does nothing.
    property string note
    // The note says what is wrong with the typed text.
    property bool noteDanger: false
    // No item is active at first.
    property bool still: false
    // The work of a picked item runs: the items change around it, and it stays the active one.
    property bool held: false
    // Under "No matches".
    property string emptyText: qsTr("Try a sender, a folder name, or an action like “archive”.")
    // The index of the active item, counted over all groups.
    property int activeIndex: -1

    readonly property var items: groups.reduce((all, group) => all.concat(group.items), [])
    // The title over an item, by the index of the item.
    readonly property var headings: {
        const out = {}
        let first = 0
        for (const group of groups) {
            if (group.title && group.items.length > 0) out[first] = group.title
            first += group.items.length
        }
        return out
    }
    readonly property alias input: input

    property bool shortcutLink: false
    signal shortcutsRequested()
    signal activated(var item)

    // The first item that can be picked, from `from` in direction `step` (+1 or -1), wrapping.
    function enabledFrom(from, step) {
        for (let n = 0; n < items.length; n++) {
            const i = ((from + step * n) % items.length + items.length) % items.length
            if (!items[i].current && !items[i].off)
                return i
        }
        return -1
    }
    function move(step) {
        const from = activeIndex >= 0 ? activeIndex + step : step > 0 ? 0 : -1
        if (items.length > 0)
            activeIndex = enabledFrom(from, step)
    }
    function activate(index) {
        const item = items[index]
        if (!item || item.current || item.off || item.busy)
            return
        activated(item)
        if (!item.keep)
            close()
    }

    // The list's most height: 420 px, or 96 px above the window bottom in a low window. The input
    // row (48 px) and the footer (34 px) take the rest of the card.
    readonly property int listMax: Math.max(120, Math.min(420, (parent ? parent.height : 800) - 96 - 96 - 82))

    // All rows, also the ones that the list has not made yet.
    readonly property int rowsHeight: 34 * items.length + 12
        + Object.keys(headings).length * (Theme.text.labelSm.lineHeight + 14)

    // Keeps the active item in view, clear of the edge fades. The heading over it shows too.
    function reveal() {
        if (activeIndex < 0 || !list.interactive)
            return
        list.positionViewAtIndex(activeIndex, ListView.Contain)
        const row = list.itemAtIndex(activeIndex)
        if (!row)
            return
        const margin = 24
        const top = list.originY - list.topMargin
        const bottom = list.originY + list.contentHeight + list.bottomMargin - list.height
        if (row.y - margin < list.contentY)
            list.contentY = Math.max(top, row.y - margin)
        else if (row.y + row.height + margin > list.contentY + list.height)
            list.contentY = Math.min(bottom, row.y + row.height + margin - list.height)
    }
    // The PaletteItem for a flat index, if it exists: only the rows in view do.
    function itemAt(index) { return list.itemAtIndex(index)?.item ?? null }
    // After the list lays out new results, so the item's place is known.
    onActiveIndexChanged: Qt.callLater(reveal)

    // New results start on their first item that can be picked.
    function start() {
        activeIndex = still ? -1 : enabledFrom(0, 1)
        Qt.callLater(toTop)
    }
    function toTop() { list.contentY = list.originY - list.topMargin }
    onItemsChanged: if (!held) start()
    onStillChanged: if (!held) start()
    onHeldChanged: if (!held) start()
    Component.onCompleted: if (activeIndex < 0) start()

    // .hb-palette: 560 px wide, 16 px from each side of a narrow window; centered, 96 px from the top. A modal
    // places itself (docs/adr/0003).
    parent: T.Overlay.overlay
    x: Math.round(((parent ? parent.width : 0) - width) / 2)
    y: 96
    width: Math.min(560, parent ? parent.width - 32 : 560)
    implicitHeight: implicitContentHeight
    padding: 0
    modal: true
    focus: true
    T.Overlay.modal: Scrim {}

    contentItem: T.Control {
        id: card

        implicitHeight: Math.round(Math.max(implicitBackgroundHeight + topInset + bottomInset, implicitContentHeight + topPadding + bottomPadding))
        padding: 0
        transformOrigin: Item.Top
        Accessible.role: Accessible.Dialog
        Accessible.name: control.prefix !== "" ? control.prefix : control.title

        background: Surface {
            level: Theme.shadow.popover
            radius: Theme.radiusXl
            color: Theme.surfaceRaised
        }

        contentItem: ColumnLayout {
            spacing: 0

            // .hb-palette__input: 48 px with its bottom border, padding 0 14px, gap 10px.
            RowLayout {
                Layout.fillWidth: true
                Layout.preferredHeight: 47
                Layout.leftMargin: 14
                Layout.rightMargin: 14
                spacing: 10

                Icon {
                    visible: control.prefix === ""
                    name: "search"
                    size: 16
                    color: Theme.fgSubtle
                }
                // .hb-palette__prefix: padding 2px 8px, radius-sm.
                T.Control {
                    visible: control.prefix !== ""
                    // A prefix can hold a long name: the field keeps its room.
                    Layout.maximumWidth: Math.round(control.width / 2)
                    implicitWidth: Math.ceil(Math.max(implicitBackgroundWidth + leftInset + rightInset, implicitContentWidth + leftPadding + rightPadding))
                    implicitHeight: Math.round(Math.max(implicitBackgroundHeight + topInset + bottomInset, implicitContentHeight + topPadding + bottomPadding))
                    leftPadding: 8
                    rightPadding: 8
                    topPadding: 2
                    bottomPadding: 2
                    background: Rectangle {
                        radius: Theme.radiusSm
                        color: Theme.surfaceRaisedHover
                    }
                    contentItem: Label {
                        style: Theme.text.labelSm
                        color: Theme.fgMuted
                        elide: Text.ElideMiddle
                        text: control.prefix
                    }
                }
                T.TextField {
                    id: input
                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    // Browsers give an <input> 2 px side padding (see SearchField).
                    Layout.leftMargin: 2
                    Layout.rightMargin: 2
                    padding: 0
                    focus: true
                    verticalAlignment: TextInput.AlignVCenter
                    // .hb-palette__input input: 400 15px; there is no token for it.
                    font.family: Theme.fontSans
                    font.pixelSize: Theme.px(15)
                    font.weight: Font.Normal
                    color: Theme.fg
                    selectionColor: Theme.accentSoft
                    selectedTextColor: Theme.accentOnSoft
                    renderType: Text.NativeRendering
                    // A combobox whose list is the results; the focus stays here.
                    Accessible.role: Accessible.ComboBox
                    Accessible.name: control.prefix !== "" ? control.prefix : control.title
                    Accessible.description: control.items[control.activeIndex]?.path?.join(" › ") ?? control.items[control.activeIndex]?.label ?? ""

                    Keys.onUpPressed: control.move(-1)
                    Keys.onDownPressed: control.move(1)
                    // A key that stays down picks once.
                    Keys.onReturnPressed: event => { if (!event.isAutoRepeat) control.activate(control.activeIndex) }
                    Keys.onEnterPressed: event => { if (!event.isAutoRepeat) control.activate(control.activeIndex) }

                    // Templates draw no placeholder: this is it (see TextField).
                    Text {
                        visible: input.text === "" && !input.preeditText
                        anchors.fill: parent
                        verticalAlignment: Text.AlignVCenter
                        font: input.font
                        color: Theme.fgSubtle
                        elide: Text.ElideRight
                        textFormat: Text.PlainText
                        renderType: Text.NativeRendering
                        text: control.placeholder
                    }
                }
                IconButton {
                    size: "sm"
                    onCard: true
                    icon.name: "x"
                    text: qsTr("Close")
                    kbd: "Esc"
                    onClicked: control.close()
                }
            }
            Separator {}

            RowLayout {
                visible: control.note !== "" && !control.loading
                Layout.fillWidth: true
                Layout.topMargin: 10
                Layout.leftMargin: 18
                Layout.rightMargin: 18
                Layout.bottomMargin: 2
                spacing: 10
                Accessible.role: Accessible.StatusBar
                Accessible.name: control.note

                Icon {
                    Layout.alignment: Qt.AlignTop
                    Layout.topMargin: 1
                    name: control.noteDanger ? "alert" : "info"
                    size: 15
                    color: control.noteDanger ? Theme.danger : Theme.fgSubtle
                }
                Label {
                    objectName: "paletteNote"
                    Layout.fillWidth: true
                    style: Theme.text.row
                    color: control.noteDanger ? Theme.danger : Theme.fgMuted
                    wrapMode: Text.Wrap
                    text: control.note
                }
            }

            // .hb-palette__list: padding 6px. A group has its title over its first item. At most 420 px
            // (in a window under 720 px high, it stops 96 px above the bottom), then it scrolls; a
            // 24 px fade at an edge says that more is there. An account can have thousands of folders:
            // only the rows in view exist.
            ScrollList {
                id: list
                visible: !control.loading && control.items.length > 0
                Layout.fillWidth: true
                Layout.preferredHeight: Math.min(control.rowsHeight, control.listMax)
                topMargin: 6
                bottomMargin: 6
                interactive: control.rowsHeight > height
                clip: true
                // Rows exist only while the palette shows: a closed palette costs no objects at
                // start and no rebuild when its owner's groups change.
                model: control.visible ? control.items.length : 0
                Accessible.role: Accessible.List
                Accessible.name: control.title

                delegate: ColumnLayout {
                    id: row
                    required property int index
                    readonly property alias item: item
                    width: ListView.view?.width ?? 0
                    spacing: 0

                    // .hb-palette__group: padding 10px 12px 4px.
                    Label {
                        visible: text !== ""
                        Layout.fillWidth: true
                        Layout.leftMargin: 6
                        Layout.rightMargin: 6
                        topPadding: 10
                        leftPadding: 12
                        rightPadding: 12
                        bottomPadding: 4
                        style: Theme.text.labelSm
                        color: Theme.fgSubtle
                        elide: Text.ElideRight
                        text: control.headings[row.index] ?? ""
                        Accessible.role: Accessible.Heading
                    }
                    PaletteItem {
                        id: item
                        readonly property var modelData: control.items[row.index] ?? ({})
                        readonly property int flatIndex: row.index
                        Layout.fillWidth: true
                        Layout.leftMargin: 6
                        Layout.rightMargin: 6
                        text: modelData.label ?? ""
                        path: modelData.path ?? []
                        marks: modelData.marks ?? []
                        hint: modelData.hint ?? ""
                        side: modelData.side ?? ""
                        tip: modelData.tip ?? ""
                        iconName: modelData.icon ?? "command"
                        account: modelData.account ?? 0
                        person: modelData.person ?? false
                        kbd: modelData.kbd ?? ""
                        current: modelData.current ?? false
                        off: modelData.off ?? false
                        query: control.query
                        unmarked: modelData.unmarked ?? false
                        busy: modelData.busy ?? false
                        active: flatIndex === control.activeIndex
                        onClicked: control.activate(flatIndex)
                    }
                    // On the row: an item that is off gets no hover.
                    HoverHandler {
                        onHoveredChanged: if (hovered) tooltip.row = item
                            else if (tooltip.row === item) tooltip.row = null
                    }
                }

                // Edge fades: surface-raised over 24 px while more is that way. On the Flickable
                // itself, not its content, so they stay at the edges.
                Rectangle {
                    parent: list
                    visible: list.interactive && !list.atYBeginning
                    anchors { left: parent.left; right: parent.right; top: parent.top }
                    height: 24
                    z: 1
                    gradient: Gradient {
                        GradientStop { position: 0; color: Theme.surfaceRaised }
                        GradientStop { position: 1; color: Qt.alpha(Theme.surfaceRaised, 0) }
                    }
                }
                Rectangle {
                    parent: list
                    visible: list.interactive && !list.atYEnd
                    anchors { left: parent.left; right: parent.right; bottom: parent.bottom }
                    height: 24
                    z: 1
                    gradient: Gradient {
                        GradientStop { position: 0; color: Qt.alpha(Theme.surfaceRaised, 0) }
                        GradientStop { position: 1; color: Theme.surfaceRaised }
                    }
                }
                Tooltip {
                    id: tooltip
                    property PaletteItem row: null
                    objectName: "paletteTooltip"
                    parent: row ?? list
                    text: row ? row.tip || (row.cut ? row.path.join(" › ") : "") : ""
                    visible: text !== ""
                }
            }

            // Loading: .hb-palette's searching state, padding 14px 14px 16px, gap 12px.
            ColumnLayout {
                visible: control.loading
                Layout.fillWidth: true
                Layout.leftMargin: 14
                Layout.rightMargin: 14
                Layout.topMargin: 14
                Layout.bottomMargin: 16
                spacing: 12

                Row {
                    spacing: 8
                    Spinner {
                        anchors.verticalCenter: parent.verticalCenter
                        size: 12
                        decorative: true
                        color: Theme.fgSubtle
                    }
                    Label {
                        style: Theme.text.labelSm
                        color: Theme.fgSubtle
                        text: qsTr("Searching your mail…")
                    }
                }
                Skeleton {
                    Layout.fillWidth: true
                    lines: [72, 58, 66]
                    spacing: 14
                    color: Theme.surfaceRaisedSelected
                }
            }

            // No match: .hb-empty with padding 28px 24px, gap 8px.
            ColumnLayout {
                visible: !control.loading && control.items.length === 0
                Layout.fillWidth: true
                Layout.leftMargin: 24
                Layout.rightMargin: 24
                Layout.topMargin: 28
                Layout.bottomMargin: 28
                spacing: 8
                Accessible.role: Accessible.StatusBar
                Accessible.name: emptyTitle.text

                Label {
                    id: emptyTitle
                    Layout.fillWidth: true
                    style: Theme.text.heading
                    horizontalAlignment: Text.AlignHCenter
                    wrapMode: Text.Wrap
                    text: qsTr("No matches for “%1”").arg(control.query)
                }
                BalancedLabel {
                    Layout.alignment: Qt.AlignHCenter
                    maximumWidth: 280
                    style: Theme.text.row
                    color: Theme.fgMuted
                    text: control.emptyText
                }
            }

            Separator {}
            // .hb-palette__foot: 34 px with its top border, padding 0 14px. One line of caption
            // text with the key in it: the words are a space apart.
            Row {
                Layout.preferredHeight: 33
                Layout.leftMargin: 14
                spacing: footMetrics.advanceWidth(" ")
                Accessible.role: control.shortcutLink ? Accessible.Button : Accessible.StaticText
                Accessible.name: qsTr("Keyboard shortcuts")
                Accessible.onPressAction: if (control.shortcutLink) control.shortcutsRequested()
                TapHandler {
                    gesturePolicy: TapHandler.ReleaseWithinBounds
                    enabled: control.shortcutLink
                    onTapped: control.shortcutsRequested()
                }

                FontMetrics {
                    id: footMetrics
                    font.family: Theme.text.caption.font.family
                    font.pixelSize: Theme.text.caption.font.pixelSize
                }
                Label {
                    anchors.verticalCenter: parent.verticalCenter
                    style: Theme.text.caption
                    color: Theme.fgSubtle
                    text: qsTr("Press")
                }
                Kbd {
                    anchors.verticalCenter: parent.verticalCenter
                    keys: Keymap.hint("workspace.shortcuts")
                    keyColor: Theme.surfaceRaisedHover
                }
                Label {
                    anchors.verticalCenter: parent.verticalCenter
                    style: Theme.text.caption
                    color: Theme.fgSubtle
                    text: qsTr("for all shortcuts")
                }
            }
        }
    }

    enter: Transition { PopIn { target: card } }
    exit: Transition { PopOut { target: card } }
}
