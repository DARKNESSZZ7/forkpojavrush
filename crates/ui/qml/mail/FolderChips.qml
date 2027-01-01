import QtQuick
import QtQuick.Layouts
import QtQuick.Templates as T
import Hyperbox.Ui

// The folders of the open thread on one line: a chip each, "+N" for the ones without room, and "+"
// to add one (board Folders, states chips*).
//     FolderChips {
//         room: 420                   // as many chips as fit in it, at least one
//         thread: 7                   // the folders of another thread come with no motion
//         folders: [{ id: 3, path: ["Clients", "Acme"], name: "Acme", role: "", removal: "offered" }]
//         canAdd: true
//         onRemove: folder => …
//         onAdd: …
//     }
// `removal`: "offered" | "last" (the server keeps the thread in it: `lastReason` says so) | "none".
// While the list of "+N" is open, the line keeps its chips.
Row {
    id: root

    property real room: 0
    property double thread: 0
    property var folders: []
    property bool canAdd: false
    property string lastReason

    signal remove(var folder)
    signal add()

    readonly property alias more: moreButton
    readonly property alias addButton: plus

    spacing: 6
    Accessible.role: Accessible.List
    Accessible.name: qsTr("Folders of this thread")

    // "+" and "+N" with the space before them.
    readonly property int buttonRoom: 40
    readonly property var widths: folders.map(f => widthOf(f, 260))
    readonly property int fitting: {
        let count = 0, used = 0
        const free = room - (canAdd ? spacing + plus.width : 0)
        while (count < widths.length
               && used + widths[count] + (count < widths.length - 1 ? buttonRoom : 0) <= free)
            used += widths[count++] + spacing
        return Math.max(1, count)
    }
    // A path that is cut takes less than the room it has.
    function widthOf(folder, most) {
        const button = folder.removal === "offered" ? 28 : 14
        return button + ruler.widthOf(folder.path, most - button)
    }
    // The chips on the line when the list of "+N" opened, -1 while it is closed.
    property int held: -1
    readonly property int count: Math.min(folders.length, held < 0 ? fitting : held)
    readonly property int hidden: folders.length - count
    // The widest a chip gets: less than its own width only when not even one has room.
    readonly property real chipRoom: count > 1 ? 260
        : Math.max(60, room - (canAdd ? spacing + plus.width : 0) - (hidden > 0 ? buttonRoom : 0))

    FolderPath { id: ruler; visible: false; style: Theme.text.caption; lastStyle: Theme.text.labelSm }

    // The chips of the line and the rows of the list, by the id of their folder. One that goes
    // stays until it has faded out, so the lists change by their differences.
    ListModel { id: line }
    ListModel { id: rest }
    property double shownThread: 0
    property real shownRoom: 0
    property bool moving: false
    onFoldersChanged: Qt.callLater(sync)
    onCountChanged: Qt.callLater(sync)
    // A new width moves the chips at once.
    onRoomChanged: moving = false
    onThreadChanged: {
        if (popover.item) popover.item.close()
        Qt.callLater(sync)
    }
    Component.onCompleted: sync()

    function sync() {
        const same = shownThread === thread
        moving = same && shownRoom === room && Theme.motionScale > 0
        const chips = folders.slice(0, count), rows = folders.slice(count)
        const next = change(line, chipsOf, chips, same && shownRoom === room)
        const nextRow = held < 0 ? null : change(rest, rowsOf, rows, true)
        shownThread = thread
        shownRoom = room
        if (held >= 0 && rows.length === 0) popover.item.close()
        else if (nextRow) nextRow.item.forceActiveFocus(nextRow.reason)
        if (next) next.item.forceActiveFocus(next.reason)
    }
    readonly property var chipsOf: index => chips.itemAt(index)
    readonly property var rowsOf: index => popover.item?.rows.itemAt(index) ?? null

    // Gives `model` the folders of `list`. Returns where the focus goes when it was on a chip that
    // went: { item, reason }.
    function change(model, itemOf, list, faded) {
        let focus = null
        const known = id => list.some(f => f.id === id)
        for (let i = model.count - 1; i >= 0; i--) {
            const row = model.get(i)
            if (row.leaving || known(row.folder)) continue
            const stop = itemOf(i)?.stop
            if (stop?.activeFocus) focus = { after: i, reason: stop.visualFocus ? Qt.TabFocusReason : Qt.MouseFocusReason }
            if (faded) model.setProperty(i, "leaving", true)
            else model.remove(i)
        }
        let at = 0
        for (const f of list) {
            while (at < model.count && model.get(at).leaving) at++
            if (at < model.count && model.get(at).folder === f.id) { at++; continue }
            for (let i = at; i < model.count; i++)
                if (!model.get(i).leaving && model.get(i).folder === f.id) { model.remove(i); break }
            model.insert(at++, { folder: f.id, leaving: false })
        }
        if (!focus) return null
        const stops = []
        for (let i = 0; i < model.count; i++)
            if (!model.get(i).leaving && itemOf(i)?.stop) stops.push({ i, item: itemOf(i).stop })
        const onLine = model === line
        const item = stops.find(s => s.i >= focus.after)?.item
            ?? (onLine && hidden > 0 ? moreButton : onLine && canAdd ? plus : stops[stops.length - 1]?.item)
        return item ? { item, reason: focus.reason } : null
    }
    function drop(model, index) { model.remove(index) }

    // A second click at the same place is for the folder that was there, not for the one that
    // moved under the pointer. Until the pointer moves, that one also shows no hover.
    property bool still: false
    property point clickedAt: Qt.point(-9, -9)
    property double clickedTime: 0
    function near(a, b) { return Math.hypot(a.x - b.x, a.y - b.y) < 4 }
    function clicked(folder, point) {
        if (point) {
            const twice = Date.now() - clickedTime < 500 && near(point, clickedAt)
            clickedTime = Date.now()
            clickedAt = point
            if (twice) return
            still = true
        }
        remove(folder)
    }
    component Watch: HoverHandler {
        onPointChanged: if (root.still && !root.near(point.scenePosition, root.clickedAt)) root.still = false
    }
    Watch {}

    // A button with a tooltip, made on its first use.
    component TipButton: T.Button {
        id: button
        property string tip: text
        property bool tipShown: true
        readonly property bool wanted: tipShown && tip !== "" && (hovered || visualFocus)
        padding: 0
        hoverEnabled: true
        Accessible.role: Accessible.Button
        Accessible.name: text
        onWantedChanged: if (wanted) tooltip.active = true
        Loader {
            id: tooltip
            active: false
            sourceComponent: Tooltip {
                parent: button
                delay: TooltipState.open > 0 ? 0 : Theme.timing.delayTooltip
                visible: button.wanted
                text: button.tip
                x: Math.round((button.width - width) / 2)
                y: button.height + Theme.space2
            }
        }
    }

    // The remove button of a folder.
    component RemoveButton: TipButton {
        id: x
        required property var folder
        property int box: 18
        property int glyph: 12
        property color ink: Theme.fgSubtle
        text: qsTr("Remove from %1").arg(folder?.path.join(" › ") ?? "")
        tip: qsTr("Remove from %1").arg(folder?.name ?? "")
        tipShown: !root.still
        hoverEnabled: !root.still
        implicitWidth: box
        implicitHeight: box
        // The last press of the pointer that no click has used.
        property var pressedAt: null
        PointHandler { onActiveChanged: if (active) x.pressedAt = point.scenePosition }
        onCanceled: pressedAt = null
        // A key that stays down removes one folder only.
        Keys.onPressed: event => event.accepted = event.isAutoRepeat
        onClicked: {
            const point = pressedAt
            pressedAt = null
            root.clicked(folder, point)
        }
        contentItem: Item {
            Icon {
                anchors.centerIn: parent
                name: "x"
                size: x.glyph
                color: x.hovered || x.down ? Theme.fg : x.ink
            }
        }
        background: Rectangle {
            radius: Theme.radiusSm
            color: x.hovered || x.down ? Theme.surfacePressed : "transparent"
            StateFade on color { instant: () => x.hovered || x.down }
        }
    }

    // What a chip and a row share: the folder, the place it had while it fades out, its end.
    component Entry: FocusScope {
        id: entry
        required property int index
        required property double folder
        required property bool leaving
        property ListModel model
        // Where the focus can stop, null for a folder with no button.
        property Item stop: null
        property var record: null
        readonly property var found: root.folders.find(f => f.id === folder) ?? null
        onFoundChanged: if (found) record = found
        Component.onCompleted: record = found
        // The chip got or lost its button under the focus.
        onStopChanged: if (activeFocus && !leaving) Qt.callLater(() => stop?.forceActiveFocus())
        enabled: !leaving
        OpacityAnimator on opacity {
            running: entry.leaving
            from: 1
            to: 0
            duration: Theme.fade(Theme.duration.exit)
            easing.type: Easing.BezierSpline
            easing.bezierCurve: Theme.easing.exit
            onFinished: root.drop(entry.model, entry.index)
        }
    }

    component ChipBody: T.Control {
        id: chip
        required property var folder
        readonly property bool offered: folder?.removal === "offered"
        readonly property bool last: folder?.removal === "last"
        readonly property Item stop: offered ? removeButton : last ? keeper : null
        implicitWidth: Math.ceil(implicitContentWidth) + leftPadding + rightPadding
        implicitHeight: 20
        leftPadding: 7
        rightPadding: offered ? 1 : 7
        hoverEnabled: true
        Accessible.role: Accessible.ListItem
        Accessible.name: folder?.path.join(" › ") ?? ""
        Accessible.ignored: last
        contentItem: RowLayout {
            spacing: 2
            FolderPath {
                id: path
                objectName: "chipPath"
                Layout.fillWidth: true
                Layout.minimumWidth: 0
                parts: chip.folder?.path ?? []
                style: Theme.text.caption
                lastStyle: Theme.text.labelSm
                color: Theme.fgMuted
            }
            RemoveButton {
                id: removeButton
                objectName: "removeFolder"
                visible: chip.offered
                folder: chip.folder
            }
        }
        background: Rectangle {
            radius: Theme.radiusSm
            color: Theme.surfaceSelected
            FocusRing {
                visible: chip.stop?.visualFocus ?? false
                radius: parent.radius
            }
        }
        readonly property string tip: last ? root.lastReason : path.cut ? path.text : ""
        readonly property bool tipWanted: tip !== "" && !root.still && !removeButton.hovered && (hovered || keeper.visualFocus)
        T.Control {
            id: keeper
            objectName: "lastFolder"
            anchors.fill: parent
            visible: chip.last
            focusPolicy: Qt.TabFocus
            Accessible.role: Accessible.ListItem
            Accessible.name: chip.Accessible.name
            Accessible.description: root.lastReason
        }
        Loader {
            active: chip.tipWanted
            sourceComponent: Tooltip {
                parent: chip
                visible: true
                text: chip.tip
            }
        }
    }

    Repeater {
        id: chips
        model: line
        delegate: Entry {
            id: place
            objectName: "folderChip"
            model: line
            stop: body.stop
            // With no width the row leaves it out, at the place that it had.
            readonly property real chipWidth: record ? root.widthOf(record, Math.min(root.chipRoom, 260)) : 0
            width: leaving ? 0 : chipWidth
            height: body.implicitHeight
            // Cut at the edge of the chip or button that comes to its place.
            Item {
                readonly property real edge: place.leaving ? root.edgeAfter(place) : place.chipWidth
                width: Math.max(0, Math.min(place.chipWidth, edge))
                height: parent.height
                clip: place.leaving
                ChipBody { id: body; width: place.chipWidth; folder: place.record }
            }
        }
    }
    function edgeAfter(place) {
        for (let i = place.index + 1; i < chips.count; i++) {
            const next = chips.itemAt(i)
            if (next && !next.leaving) return next.x - place.x
        }
        return moreButton.visible ? moreButton.x - place.x : plus.visible ? plus.x - place.x : place.chipWidth
    }

    component LineButton: TipButton {
        id: small
        property bool open: false
        property color ground: "transparent"
        property color ink: Theme.fgSubtle
        property color lit: Theme.surfaceHover
        implicitWidth: Math.max(20, implicitContentWidth + leftPadding + rightPadding)
        implicitHeight: 20
        background: Rectangle {
            radius: Theme.radiusSm
            color: small.down ? Theme.surfacePressed : small.hovered || small.open ? small.lit : small.ground
            StateFade on color { instant: () => small.hovered || small.down }
            FocusRing { visible: small.visualFocus; radius: parent.radius }
        }
        readonly property color foreground: hovered || down || open ? Theme.fg : ink
    }
    LineButton {
        id: moreButton
        objectName: "moreFolders"
        visible: root.hidden > 0
        open: root.held >= 0
        ground: Theme.surfaceSelected
        ink: Theme.fgMuted
        lit: Theme.surfacePressed
        leftPadding: 6
        rightPadding: 6
        text: root.hidden === 1 ? qsTr("1 more folder") : qsTr("%1 more folders").arg(root.hidden)
        tipShown: !open
        contentItem: Label {
            style: Theme.text.labelSm
            color: moreButton.foreground
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
            text: "+" + root.hidden
        }
        onClicked: root.showRest()
    }
    LineButton {
        id: plus
        objectName: "addFolder"
        visible: root.canAdd
        text: qsTr("Add to folder")
        contentItem: Item {
            Icon { anchors.centerIn: parent; name: "plus"; size: 14; color: plus.foreground }
        }
        onClicked: root.add()
    }

    function showRest() {
        if (held >= 0) return popover.item.close()
        held = count
        rest.clear()
        popover.active = true
        change(rest, rowsOf, folders.slice(held), false)
        popover.item.open()
    }
    Loader {
        id: popover
        active: false
        sourceComponent: Popover {
            id: list
            readonly property alias rows: rows
            anchor: moreButton
            gap: 6
            label: qsTr("Folders of this thread")
            cardWidth: 300
            bodyPadding: [0, 0, 0, 0]
            onAboutToHide: root.held = -1
            // The button is gone when the list got empty.
            onClosed: if (!moreButton.visible && root.canAdd) plus.forceActiveFocus(Qt.PopupFocusReason)
            ScrollPage {
                id: page
                Layout.fillWidth: true
                Layout.preferredHeight: Math.min(278, column.implicitHeight + 8)
                contentWidth: width
                contentHeight: column.implicitHeight + 8
                topMargin: 0
                clip: true
                function reveal(item) {
                    const y = item.mapToItem(contentItem, 0, 0).y
                    contentY = Math.max(0, Math.min(contentHeight - height, Math.max(y + item.height + 4 - height, Math.min(contentY, y - 4))))
                }
                Watch {}
                Column {
                    id: column
                    x: 4
                    y: 4
                    width: page.width - 8
                    move: root.moving ? glide : null
                    Repeater {
                        id: rows
                        model: rest
                        delegate: Entry {
                            id: row
                            objectName: "folderRow"
                            model: rest
                            stop: remover.visible ? remover : null
                            width: column.width
                            height: leaving ? 0 : 30
                            Rectangle {
                                width: parent.width
                                height: 30
                                radius: Theme.radiusMd
                                color: over.hovered && !root.still && !row.leaving ? Theme.surfaceHover : "transparent"
                                HoverHandler { id: over }
                                RowLayout {
                                    anchors.fill: parent
                                    anchors.leftMargin: 8
                                    anchors.rightMargin: 2
                                    spacing: 10
                                    Icon {
                                        name: ({ inbox: "inbox", archive: "archive" })[row.record?.role] ?? "folder"
                                        size: 15
                                        color: Theme.fgMuted
                                    }
                                    FolderPath {
                                        id: rowPath
                                        Layout.fillWidth: true
                                        Layout.minimumWidth: 0
                                        parts: row.record?.path ?? []
                                    }
                                    RemoveButton {
                                        id: remover
                                        objectName: "removeRow"
                                        visible: row.record?.removal === "offered"
                                        folder: row.record
                                        box: Theme.controlSm
                                        glyph: 14
                                        ink: Theme.fgMuted
                                        onActiveFocusChanged: if (activeFocus) page.reveal(row)
                                        FocusRing { visible: remover.visualFocus; radius: Theme.radiusSm }
                                    }
                                }
                                Loader {
                                    active: over.hovered && rowPath.cut && !remover.hovered && !root.still
                                    sourceComponent: Tooltip { parent: row; visible: true; text: rowPath.text }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Transition {
        id: glide
        XAnimator { duration: Theme.duration.base * Theme.motionScale; easing.type: Easing.BezierSpline; easing.bezierCurve: Theme.easing.standard }
        YAnimator { duration: Theme.duration.base * Theme.motionScale; easing.type: Easing.BezierSpline; easing.bezierCurve: Theme.easing.standard }
    }
    Transition {
        id: appear
        OpacityAnimator { from: 0; to: 1; duration: Theme.duration.base * Theme.motionScale; easing.type: Easing.BezierSpline; easing.bezierCurve: Theme.easing.enter }
    }
    move: moving ? glide : null
    add: moving ? appear : null
}
