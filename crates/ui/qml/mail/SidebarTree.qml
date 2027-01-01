import QtQuick
import QtQml.Models
import Hyperbox.Ui

// The mailboxes and the folders in the Sidebar's scroll: the lines of SidebarRows, with items for
// the lines on screen only, so 2,000 folders cost as much as 40.
//
// The one place in the panel that sets the place of its items itself (ADR 0003): a layout or a
// ListView places every row again on each frame of a branch that moves, and a ListView cannot cut
// the rows of a branch at its moving edge. Each line has a fixed height, so a place is a sum.
//
// Motion (the message stack's fold, SidebarGroup): one eased value, `p`, opens a branch over
// duration-slow and closes it over duration-base, both ease-standard. It drives the cut over the
// rows, the arrow, the lines below and the scroll. The rows of the branch fade as one block (in
// duration-base ease-enter, out duration-exit ease-exit). A second click turns every part from the
// value on the screen. Reduced motion: nothing moves, the fades run over duration-exit.
Item {
    id: tree

    required property var sidebar
    required property Flickable flickable
    // Stops the scroll's own motion before the tree scrolls.
    required property var scroller
    // The words for the open folder that did not load.
    property string problem
    // The panel goes away after a choice.
    property bool leaves: false
    // The pointer is in the panel, or one of its menus is open: the rows under it must not move.
    readonly property bool busy: pointer.hovered || menuOpen || fieldId !== ""
    property bool menuOpen: false

    // The lines, the place of each (from the top of the content), and where each id is.
    property var lines: []
    property var places: []
    property var order: new Map()
    property real full: 0
    readonly property int above: 4
    readonly property int below: 24

    height: full
    Accessible.role: Accessible.Tree

    // The branch at this line opens or closes; `keys` are the folders to change.
    signal branchToggled(real account, var keys, bool open)
    // A choice in the menu of a folder: its row, and the command of it. A null row: a new folder at
    // the top level of the account.
    signal folderCommand(real account, var row, var command)

    function at(id) { return order.has(id) ? lines[order.get(id)] : null }
    // A line that takes the focus.
    function stops(line) { return line?.kind === "row" || line?.kind === "group" }

    SidebarRows {
        id: rows
        sidebar: tree.sidebar
    }

    // ---- What makes the lines new.
    property bool stale: false
    function renew() {
        if (stale) return
        stale = true
        Qt.callLater(refresh)
    }
    Connections {
        target: tree.sidebar
        function onAccountsChanged() { tree.renew() }
        function onAccountChanged() { tree.renew() }
        function onOpenFoldersChanged() { tree.renew() }
        function onSelectedAccountChanged() { tree.renew() }
        function onSelectedKeyChanged() { tree.renew() }
        function onSelectedFolderChanged() { tree.renew() }
        function onCountUnreadChanged() { tree.renew() }
        function onUnifiedChanged() { tree.renew() }
        function onOutboxChanged() { tree.renew() }
        function onAskedChanged() {
            tree.asked = tree.sidebar.asked
            if (tree.asked?.made || tree.asked?.named || tree.asked?.moved) tree.renew()
        }
        function onRenamingChanged() { tree.openField() }
    }
    onBusyChanged: {
        // A pointer that leaves gives up the rows that stayed and the lines that waited.
        if (!busy) renew()
    }
    Component.onCompleted: {
        stale = true
        sized = flickable.height > 0
        refresh()
    }
    // The refresh that waits would run in a tree that is gone.
    Component.onDestruction: stale = false

    // The account whose rows show, -1 for all; undefined before the first lines.
    property var view
    property string selected
    // The person's own click or key makes this change: the panel does not scroll to the choice.
    property bool own: false
    // The line whose arrow moves by a key: the scroll goes with it.
    property string opener
    // The person hides, shows, creates, renames, moves or deletes a folder (`Sidebar.asked`), until the rows have it. `landed`
    // is the same one while the lines change for it, and `goal` the line that comes on screen then.
    property var asked: null
    property var landed: null
    property string goal

    function refresh() {
        if (!stale) return
        stale = false
        const calm = takeRows()
        // The rows can have a new folder before the answer to the person does.
        if ((asked?.made || (asked?.named || asked?.moved) && !menuOpen) && rows.node(rows.accounts.find(a => a.id === asked.account), asked.key)) {
            landed = asked
            asked = null
        }
        const now = rows.account?.id ?? -1
        const same = view === now
        rows.staying = busy && same ? lines.filter(line => line.kept) : []
        const next = rows.build()
        const nextOrder = new Map()
        next.forEach((line, i) => nextOrder.set(line.id, i))
        const choice = rows.choice()
        const chosen = choice !== selected && !own && (!landed || landed.leaves === true)
        goal = landed && !landed.hidden && !landed.deleted ? rows.node(rows.accounts.find(a => a.id === landed.account), landed.key)?.id ?? "" : ""
        selected = choice
        view = now

        if (moving && alike(next, lines)) {
            // The same lines with new words: the motion goes on.
            setLines(next, nextOrder)
            for (const cell of moving.cells) if (cell.run >= 0) cell.line = at(cell.id) ?? cell.line
            show(moving.cells)
            return
        }
        if (moving && alike(next, moving.before)) return turnBack(next, nextOrder)
        settle()
        const moved = !alike(next, lines)
        const holder = menu.lineId !== "" ? menu.lineId : inside ? focusId : ""
        const reason = slots.get(holder)?.face.focusReason
        const focused = holder !== "" && (!nextOrder.has(holder) || deletes(holder)) ? heir(holder, next, nextOrder) : ""
        const old = { lines, places, order }
        const from = flickable.contentY
        const first = same && from > 0 ? anchor() : null
        setLines(next, nextOrder)
        if (moved && same && calm && !chosen && flickable.visible && begin(old, from)) {
            // `p` takes it from here.
        } else {
            full = total()
            if (!same) scrollTo(startAt)
            else if (moved && first && nextOrder.has(first.id)) scrollTo(places[nextOrder.get(first.id)] - first.off)
            startAt = 0
            if (chosen) reach(selected)
            else if (goal !== "") reach(goal)
            place()
        }
        if (fieldId !== "" && !order.has(fieldId)) openField()
        if (landed) flash(landed.deleted ? trashOf(landed) : landed.hidden ? "h:" + landed.account : goal, landed.made)
        landed = null
        if (focused === "") return
        // An open menu looks after the focus when it closes.
        if (menu.lineId !== "") menu.lineId = focused
        else focusLine(focused, false, reason)
    }
    // Where the first lines start (the overlay's panel is new each time it opens).
    property real startAt: 0

    function alike(a, b) {
        if (a.length !== b.length) return false
        for (let i = 0; i < a.length; i++) if (a[i].id !== b[i].id) return false
        return true
    }
    function setLines(next, nextOrder) {
        const at = new Array(next.length)
        let y = above
        for (let i = 0; i < next.length; i++) {
            at[i] = y
            y += next[i].size
        }
        changing = true
        lines = next
        places = at
        order = nextOrder
        changing = false
    }
    // The lines and their places are not of the same list yet.
    property bool changing: false
    function total() {
        const last = lines.length - 1
        return last < 0 ? 0 : places[last] + lines[last].size + below
    }
    // The line of the folder that the person deletes, or of one inside it. An open Trash still has it.
    function deletes(id) {
        if (!landed?.deleted) return false
        for (let line = lines[order.get(id)]; line; line = lines[order.get(line.up)])
            if (line.account === landed.account && line.row?.folder && String(line.row.id) === landed.key) return true
        return false
    }
    function trashOf(asked) { return asked.trash ? rows.node(rows.accounts.find(a => a.id === asked.account), "trash")?.id ?? "" : "" }
    // The line that takes the focus of one that goes: the closest one around it. For a folder that
    // the person hides or deletes it is the next one, and for one that is back its own line. When the
    // open folder was deleted, it is the line of what opens then.
    function heir(id, next, nextOrder) {
        if (landed?.leaves) return nextOrder.has(rows.choice()) ? rows.choice() : ""
        if (landed && !landed.hidden && goal !== "") return goal
        if (landed) {
            const from = order.get(id), line = lines[from]
            const up = next[nextOrder.get(line?.up)]
            if (up?.kind === "row" && !up.branch) return up.id
            const stays = line => stops(line) && nextOrder.has(line.id) && !deletes(line.id)
            const close = line && (lines.slice(from + 1).find(stays) ?? lines.slice(0, from).reverse().find(stays))
            if (close) return close.id
        }
        for (let line = at(id); line && line.up; line = at(line.up)) if (nextOrder.has(line.up)) return line.up
        return nextOrder.has(rows.choice()) ? rows.choice() : ""
    }
    // The first line on screen, and how far its top is from the edge.
    function anchor() {
        const i = firstAt(flickable.contentY)
        return lines[i] ? { id: lines[i].id, off: places[i] - flickable.contentY } : null
    }
    // The first line that ends below `y`.
    function firstAt(y) {
        let low = 0, high = lines.length
        while (low < high) {
            const mid = (low + high) >> 1
            if (places[mid] + lines[mid].size <= y) low = mid + 1
            else high = mid
        }
        return low
    }

    // ---- The folder list of the server. A change of it waits while the pointer is in the panel or
    // a menu is open, so no row goes away under it; its numbers do not wait. It waits 10 seconds at
    // most: a pointer can rest there for hours.
    property var held: ({})
    readonly property bool holding: Object.keys(held).length > 0
    property int longestWait: 10000
    Timer {
        interval: tree.longestWait
        // A folder that is gone keeps its row while its name is open: the field says it.
        running: tree.holding && tree.fieldId === ""
        onTriggered: {
            tree.held = {}
            tree.release = true
            tree.renew()
        }
    }
    property bool release: false

    // Takes the accounts' rows. True when no folder list changed.
    function takeRows() {
        const old = new Map(rows.accounts.map(a => [a.id, a]))
        const waiting = {}
        let calm = sidebar.accounts.length === old.size
        const next = sidebar.accounts.map(account => {
            const before = old.get(account.id)
            const fresh = account.rows ?? []
            // The last rows of the server that this panel saw, and the rows that show for them.
            const seen = held[account.id]?.fresh ?? before?.rows
            if (!before) calm = false
            if (!before || seen === fresh && !held[account.id]) return account
            if (sameFolders(before.rows ?? [], fresh)) return account
            const own = asked?.account === account.id && !((asked.named || asked.moved) && menuOpen)
            if (own) {
                landed = asked
                asked = null
            }
            const mayWait = busy && !release && !own && (before.rows ?? []).some(row => row.folder !== "")
                && !(account.id === sidebar.selectedAccount && sidebar.selectedFolder >= 0
                    && !rows.node(before, sidebar.selectedFolder))
            if (!mayWait) {
                calm = calm && own
                return account
            }
            const shown = held[account.id]?.fresh === fresh ? before.rows : withNumbers(before.rows, fresh)
            waiting[account.id] = { fresh }
            return Object.assign({}, account, { rows: shown })
        })
        if (Object.keys(waiting).length || holding) held = waiting
        release = false
        rows.accounts = next
        return calm
    }
    function sameFolders(a, b) {
        if (a === b) return true
        return a.length === b.length && a.every((row, i) => row.id === b[i].id && row.key === b[i].key
            && row.making === b[i].making && row.naming === b[i].naming && row.label === b[i].label && row.parent === b[i].parent && row.holdsMail === b[i].holdsMail
            && (row.hidden === true) === (b[i].hidden === true))
    }
    function withNumbers(shown, fresh) {
        const now = new Map(fresh.map(row => [row.key + row.id, row]))
        return shown.map(row => {
            const { count, problem, naming, label, path } = now.get(row.key + row.id) ?? row
            // The name that the person just gave does not wait.
            return Object.assign({}, row, { count, problem }, naming || row.naming ? { naming, label, path } : {})
        })
    }

    // ---- The items. One for each line on screen, used again for other lines as the panel scrolls.
    // `slots` by line id; `spare`: the ones without a line, by kind.
    property var slots: new Map()
    property var spare: ({ row: [], group: [], label: [], wait: [] })
    readonly property var kinds: ({ row: rowSlot, group: groupSlot, label: labelSlot, wait: waitSlot })

    // Shows these cells and hides the others. A cell: { id, line, was, run, y, height, shift }.
    function show(cells) {
        const now = new Map()
        for (const cell of cells) {
            const slot = slots.get(cell.id)
            if (!slot) continue
            slots.delete(cell.id)
            now.set(cell.id, slot)
        }
        for (const slot of slots.values()) {
            slot.visible = false
            spare[slot.kind].push(slot)
        }
        slots = now
        for (const cell of cells) {
            let slot = now.get(cell.id)
            const again = !slot
            if (again) {
                slot = spare[cell.line.kind].pop() ?? kinds[cell.line.kind].createObject(tree)
                now.set(cell.id, slot)
                slot.still = true
            }
            if (!same(slot.was, cell.was)) slot.was = cell.was
            if (!same(slot.line, cell.line)) slot.line = cell.line
            slot.run = cell.run
            slot.over = cell.over === true
            put(slot, cell)
            if (again) slot.still = false
        }
        fieldSlot = now.get(fieldId) ?? null
    }
    function put(slot, cell) {
        slot.y = cell.y
        slot.height = Math.max(0, cell.height)
        slot.shift = cell.shift
        slot.clip = cell.run !== 0 && cell.height < cell.line.size
        slot.visible = cell.height > 0
    }
    function same(a, b) {
        if (a === b) return true
        if (!a || !b) return false
        for (const key in b) {
            if (key === "node" || key === "row" || a[key] === b[key]) continue
            if (!Array.isArray(a[key]) || String(a[key]) !== String(b[key])) return false
        }
        return true
    }

    // The lines on screen, two more at each end, and the ones the keys start from.
    function place() {
        if (moving) return
        const top = flickable.contentY - 2 * rows.rowSize, bottom = flickable.contentY + flickable.height + 2 * rows.rowSize
        const cells = [], pins = new Set([focusId, tabStop, fieldId])
        const add = i => {
            const line = lines[i]
            if (line.kind !== "gap") cells.push({ id: line.id, line, was: null, run: 0, y: places[i], height: line.size, shift: 0 })
        }
        for (let i = firstAt(top); i < lines.length && places[i] < bottom; i++) {
            add(i)
            pins.delete(lines[i].id)
        }
        for (const id of pins) if (order.has(id)) add(order.get(id))
        show(cells)
    }
    Connections {
        target: tree.flickable
        function onContentYChanged() {
            if (tree.scrolling) return
            // The wheel during a motion: the rows go to their end, and the wheel has the scroll.
            if (tree.moving) tree.settle(true)
            else tree.place()
        }
        function onHeightChanged() {
            if (tree.moving) tree.settle()
            // The panel has its size for the first time.
            if (!tree.sized && tree.flickable.height > 0) {
                tree.sized = true
                tree.reach(tree.selected)
            }
            tree.place()
        }
    }
    // Makes items for two screens ahead, a few at a time, so no branch has to make them as it opens.
    Timer {
        running: tree.flickable.visible && tree.flickable.height > 0
        interval: 30
        repeat: true
        onTriggered: {
            const need = Math.min(rows.nodeCount(), 2 * Math.ceil(tree.flickable.height / rows.rowSize))
            for (let i = 0; i < 3; i++) {
                if (tree.children.length >= need) return stop()
                const slot = rowSlot.createObject(tree)
                slot.visible = false
                tree.spare.row.push(slot)
            }
        }
    }

    // ---- The scroll.
    property bool scrolling: false
    property bool sized: false
    function scrollTo(y) {
        scrolling = true
        scroller.stop()
        flickable.contentY = Math.max(0, Math.min(y, full - flickable.height))
        scrolling = false
    }
    // Scrolls until this line shows, clear of the fade at the bottom.
    function reach(id) {
        const i = order.get(id)
        if (i === undefined || flickable.height <= 0) return
        const y = places[i], first = lines.findIndex(stops) === i
        scrollTo(Math.max(y + lines[i].size + below - flickable.height, Math.min(flickable.contentY, first ? 0 : y - above)))
    }

    // ---- The motion of a branch.
    // { cells, before, from, need, start, end, moved }: the cells on the way, the lines before it,
    // the scroll and the height of the content at both ends.
    property var moving: null
    property real p: 1
    property real seen: 1
    // Reduced motion shows the end at once; only the opacity goes.
    readonly property bool reduced: Theme.motionScale === 0
    readonly property real mix: reduced ? 1 : p
    // The rows moved under a still pointer: only the clicked one keeps its hover fill.
    property bool hushed: false
    property string clicked

    NumberAnimation {
        id: glide
        target: tree; property: "p"; to: 1
        easing.type: Easing.BezierSpline
        easing.bezierCurve: Theme.easing.standard
        onFinished: tree.settle()
    }
    NumberAnimation {
        id: fade
        target: tree; property: "seen"; to: 1
        easing.type: Easing.BezierSpline
        onFinished: if (tree.reduced) tree.settle()
    }
    onPChanged: if (moving) step()

    // Both ends of the way of each line that can come on screen. The lines that go and the lines
    // that come are blocks, cut at their moving edge. A block ends at the edge of the screen: the
    // rest of it would make the rows below it too fast. False when the lines changed their order.
    function begin(old, from) {
        const height = flickable.height, end = total()
        let need = 0
        if (opener !== "" && order.has(opener)) {
            // As much of the branch as fits under its head.
            const i = order.get(opener)
            let last = i
            while (lines[last + 1] && !old.order.has(lines[last + 1].id)) last++
            if (last > i) need = Math.max(0, Math.min(places[last] + lines[last].size + 8 - from - height, places[i] - above - from))
        } else if (order.has(goal)) {
            const i = order.get(goal)
            need = Math.max(places[i] + lines[i].size + below - height, Math.min(from, places[i] - above)) - from
        }
        const to = Math.min(from + need, Math.max(0, end - height))
        const top = Math.min(from, to), edge = Math.max(from, to) + height
        const cells = []
        // Comes on screen on its way from `a` to `b`, or the keys start from it.
        const near = (line, a, b) => Math.min(a, b) < edge && Math.max(a, b) + line.size > top || [focusId, tabStop, fieldId].includes(line.id)
        let y0 = above, y1 = above, gone = 0, come = 0
        const block = (list, run) => {
            const size = list.reduce((sum, line) => sum + line.size, 0)
            const start = run < 0 ? y0 : y1
            const shown = Math.min(size, Math.max(0, edge - start))
            const part = { y0, y1, h0: run < 0 ? shown : 0, h1: run < 0 ? 0 : shown, size, low: false, whole: shown === size }
            let off = 0
            for (const line of list) {
                if (off < shown && line.kind !== "gap") cells.push({ id: line.id, line, was: null, run, part, off, y: 0, height: 0, shift: 0 })
                off += line.size
            }
            if (run < 0) { y0 += shown; gone += shown } else { y1 += shown; come += shown }
            return part
        }
        let a = 0, b = 0
        if (landed?.named && old.lines.length === lines.length && lines.every(line => old.order.has(line.id))) {
            // The same lines in a new order: each one goes to its new place.
            lines.forEach((line, i) => {
                const was = old.lines[old.order.get(line.id)], y0 = old.places[old.order.get(line.id)], y1 = places[i]
                if (line.kind !== "gap" && near(line, y0, y1)) cells.push({ id: line.id, line, was: same(was, line) ? null : was, run: 0, y0, y1, y: 0, height: line.size, shift: 0 })
            })
            a = b = lines.length
            y0 = y1 = end - below
        }
        // A folder that the person moved goes over the others to its new place, with what is inside it.
        const carried = new Map()
        if (landed?.moved && old.order.has(goal)) {
            const first = order.get(goal)
            for (let i = first; i === first || lines[i]?.level > lines[first].level; i++)
                if (old.order.has(lines[i].id)) carried.set(lines[i].id, {})
        }
        while (a < old.lines.length || b < lines.length) {
            if (carried.has(old.lines[a]?.id)) {
                const was = old.lines[a++]
                Object.assign(carried.get(was.id), { was, y0 })
                y0 += was.size
                continue
            }
            if (carried.has(lines[b]?.id)) {
                const line = lines[b++]
                Object.assign(carried.get(line.id), { line, y1 })
                y1 += line.size
                continue
            }
            let parts = []
            // Most lines have the same line in the other list: no search for them.
            if (old.lines[a]?.id !== lines[b]?.id) {
                const out = [], into = []
                while (a < old.lines.length && !order.has(old.lines[a].id)) out.push(old.lines[a++])
                while (b < lines.length && !old.order.has(lines[b].id)) into.push(lines[b++])
                parts = (out.length ? [block(out, -1)] : []).concat(into.length ? [block(into, 1)] : [])
                if (a >= old.lines.length && b >= lines.length) break
                if (carried.has(old.lines[a]?.id) || carried.has(lines[b]?.id)) continue
                if (old.lines[a]?.id !== lines[b]?.id) return false
            }
            const was = old.lines[a++], line = lines[b++]
            // The open folder stays as its branch closes: the rows over it go up with it.
            if (was.kept || line.kept) for (const part of parts) part.low = part.whole
            if (line.kind !== "gap" && near(line, y0, y1)) cells.push({ id: line.id, line, was: same(was, line) ? null : was, run: 0, y0, y1, y: 0, height: line.size, shift: 0 })
            y0 += was.size
            y1 += line.size
        }
        for (const [id, { line, was, y0, y1 }] of carried)
            if (near(line, y0, y1)) cells.push({ id, line, was: same(was, line) ? null : was, run: 0, y0, y1, y: 0, height: line.size, shift: 0, over: true })
        moving = {
            carries: carried.size > 0, before: old.lines, from, need, start: y0 + below, end: y1 + below, opens: come >= gone, gone,
            cells: cells.filter(({ line, run, part, off }) => !part || near(line,
                part.y0 + (part.low && run > 0 ? off - part.size : off), part.y1 + (part.low && run < 0 ? off - part.size : off)))
        }
        hushed = pointer.hovered
        run(0, 0)
        return true
    }
    function run(at, shown) {
        const opens = moving.opens
        p = at
        seen = shown
        step()
        show(moving.cells)
        // Without motion the rows that go fade first, in their old places.
        glide.duration = (moving.carries ? Theme.duration.settle : opens ? Theme.duration.slow : Theme.duration.base) * Theme.motionScale * (1 - at)
        fade.duration = Theme.fade(opens ? Theme.duration.base : Theme.duration.exit) * (1 - shown)
        fade.easing.bezierCurve = opens ? Theme.easing.enter : Theme.easing.exit
        if (reduced && moving.gone === 0) p = 1
        if (!reduced) glide.restart()
        fade.restart()
    }
    function step() {
        const m = moving
        full = m.start + (m.end - m.start) * p
        for (const cell of m.cells) {
            const part = cell.part
            if (!part) {
                cell.y = cell.y0 + (cell.y1 - cell.y0) * p
            } else {
                const top = part.y0 + (part.y1 - part.y0) * p, shown = part.h0 + (part.h1 - part.h0) * p
                const y = top + cell.off - (part.low ? part.size - shown : 0)
                cell.y = Math.max(y, top)
                cell.shift = y - cell.y
                cell.height = Math.min(y + cell.line.size, top + shown) - cell.y
            }
            const slot = slots.get(cell.id)
            if (slot) put(slot, cell)
        }
        scrollTo(m.from + m.need * p)
    }
    // The other way, from the value on the screen.
    function turnBack(next, nextOrder) {
        const m = moving, at = 1 - p, shown = 1 - seen, before = lines
        glide.stop()
        fade.stop()
        setLines(next, nextOrder)
        for (const cell of m.cells) {
            if (cell.run) {
                cell.run = -cell.run
                if (cell.run > 0) cell.line = tree.at(cell.id)
            } else {
                const now = tree.at(cell.id), was = cell.line
                cell.line = now
                cell.was = same(was, now) ? null : was
                const y = cell.y0
                cell.y0 = cell.y1
                cell.y1 = y
            }
        }
        for (const part of new Set(m.cells.map(cell => cell.part).filter(part => part))) {
            const y = part.y0, h = part.h0
            part.y0 = part.y1
            part.y1 = y
            part.h0 = part.h1
            part.h1 = h
        }
        const start = m.start
        Object.assign(m, { before, from: m.from + m.need, need: -m.need, start: m.end, end: start, opens: !m.opens, gone: m.opens ? 1 : 0 })
        run(at, shown)
    }
    // The end of a motion: every line in its place. `keep`: the scroll is somebody else's now.
    function settle(keep = false) {
        if (!moving) return
        const to = keep ? flickable.contentY : Math.max(0, moving.from + moving.need)
        moving = null
        glide.stop()
        fade.stop()
        p = 1
        seen = 1
        full = total()
        scrollTo(to)
        place()
    }

    // ---- The pointer.
    HoverHandler {
        id: pointer
        parent: tree.sidebar
        property point last
        onPointChanged: {
            const now = point.scenePosition
            if (now.x === last.x && now.y === last.y) return
            last = Qt.point(now.x, now.y)
            tree.hushed = false
        }
    }
    // A press ends a search for a folder.
    PointHandler {
        parent: tree.sidebar
        onActiveChanged: if (active) tree.endFind()
    }

    // A click on a line, or Enter: a folder shows its mail and opens its branch, which a second
    // click leaves open. In a panel that goes away the branch stays as it is. A line without mail
    // of its own opens and closes. With `all`, a click only opens and closes, with everything inside.
    function activate(id, all) {
        const line = at(id)
        if (!line || line.making || id === fieldId) return
        clicked = id
        if (line.key === "new") {
            if (!createOff(line.account)) folderCommand(line.account, null, { id: "create" })
            return
        }
        if (line.kind === "group" || line.bare || all && line.branch) return toggle(id, all)
        if (holding && line.row && !sidebar.accounts.some(a => a.id === line.account
                && (a.rows ?? []).some(row => row.id === line.row.id && row.key === line.row.key))) {
            // The folder is gone on the server: the lines that waited show now.
            release = true
            return renew()
        }
        // This choice can take the panel away, and the tree with it.
        if (leaves) return sidebar.mailboxActivated(line.account, line.mailbox, line.folder >= 0 ? line.row : null)
        own = true
        if (line.branch && !line.open) branchToggled(line.account, [line.key], true)
        sidebar.mailboxActivated(line.account, line.mailbox, line.folder >= 0 ? line.row : null)
        refresh()
        own = false
    }
    // Opens or closes a branch or a group; with `all`, everything inside it too. Alt on a group is
    // every group.
    function toggle(id, all = false) { toggleTo(id, !at(id)?.open, all) }
    function toggleTo(id, open, all) {
        const line = at(id)
        if (!line?.branch) return
        own = true
        clicked = id
        if (line.kind === "group") {
            if (all) for (let i = 0; i < sidebar.accounts.length; i++) sidebar.accountToggled(i, open)
            else sidebar.accountToggled(line.index, open)
        } else {
            branchToggled(line.account, all && line.node ? rows.branchesOf(line.node) : [line.key], open)
        }
        refresh()
        own = false
    }
    // Shift with Right or Left: a branch or a group, with everything inside it.
    function openInside(id, open) {
        const line = at(id)
        if (line.kind === "row") return toggleTo(id, open, true)
        own = true
        const keys = []
        for (const node of rows.groupTop(rows.accounts[line.index])) rows.branchesOf(node, keys)
        branchToggled(line.account, keys, open)
        sidebar.accountToggled(line.index, open)
        refresh()
        own = false
    }

    // The hidden folders of a group show or go: the group opens with them.
    function toggleHidden(id, open) {
        const line = at(id)
        own = true
        branchToggled(line.account, ["hidden"], open)
        if (open) sidebar.accountToggled(line.index, true)
        refresh()
        own = false
    }

    // ---- The menu of a folder, of the line of the hidden ones and of the account (on the label
    // "Folders"). Nothing opens on a line without a command.
    Loader {
        id: menu
        // The line that the menu is about, "" without one.
        property string lineId
        property bool byKey: false
        // The line gets the focus when the menu closes. When the mouse opened it while the focus was
        // outside the tree, Qt gives the focus back: a click in the panel does not take it from the list.
        property bool focuses: false
        active: false
        sourceComponent: Menu {
            id: card
            property var items: []
            widest: 320
            // A choice that opens a dialog waits until the focus is back in the tree: the dialog
            // gives the focus back to where it was.
            property var next: null
            onClosed: {
                const id = menu.lineId, run = next
                next = null
                menu.lineId = ""
                tree.menuOpen = false
                if (menu.focuses) tree.focusLine(id, false, menu.byKey ? Qt.TabFocusReason : Qt.PopupFocusReason)
                if (run) run()
            }
            Instantiator {
                model: card.items
                delegate: DelegateChooser {
                    role: "kind"
                    DelegateChoice { roleValue: "line"; delegate: MenuSeparator {} }
                    DelegateChoice {
                        delegate: MenuItem {
                            required property var modelData
                            text: modelData.label
                            icon.name: modelData.icon
                            kbd: modelData.kbd ?? ""
                            reason: modelData.reason ?? ""
                            danger: modelData.danger ?? false
                            enabled: reason === ""
                            checkable: modelData.checked !== undefined
                            checked: modelData.checked ?? false
                            onTriggered: modelData.later ? card.next = modelData.run : modelData.run()
                        }
                    }
                }
                onObjectAdded: (index, item) => card.insertItem(index, item)
                onObjectRemoved: (index, item) => card.removeItem(item)
            }
        }
    }
    // Why the account cannot create a folder now, "" when it can.
    function createOff(account) { return sidebar.accounts.find(a => a.id === account)?.createOff ?? "" }
    function createItem(account, label, run) {
        return { kind: "item", label, icon: "folder-plus", kbd: Keymap.hint("folders.create"), reason: createOff(account), later: true, run }
    }
    function workOf(line) { return line?.row ? sidebar.folderWork[line.account + ":" + (line.row.folder ? line.row.id : line.row.key)] ?? null : null }
    // Why the account cannot rename a folder now, "" when it can.
    function renameOff(account) { return sidebar.accounts.find(a => a.id === account)?.renameOff ?? "" }
    // Why the account cannot delete a folder in Trash for good now, "" when it can.
    function removeOff(account) { return sidebar.accounts.find(a => a.id === account)?.removeOff ?? "" }
    // The items for a line, with { kind: "line" } between two groups of them.
    function itemsOf(id) {
        const line = at(id)
        const hidden = (open, run) => ({ kind: "item", label: qsTr("Show hidden folders"), icon: "eye", checked: open, run })
        if (line?.key === "hidden") return [hidden(line.open, () => toggle(id))]
        if (line?.kind === "label" || line?.key === "new") {
            const entry = rows.account
            if (!entry) return []
            return grouped([
                entry.creates ? [createItem(entry.id, qsTr("New folder…"), () => folderCommand(entry.id, null, { id: "create" }))] : [],
                rows.hiddenOf(entry).length ? [hidden(rows.isOpen(entry.id, "hidden"), () => toggle("h:" + entry.id))] : []
            ])
        }
        if (line?.kind !== "row") return []
        const unified = line.account < 0 && line.mailbox === "inbox"
        const commands = (unified ? FolderCommands.ofUnified : FolderCommands.of(line.row)).map(({ label, icon, command }) => {
            const run = () => folderCommand(line.account, line.row, command)
            if (command.id === "read") return { kind: "item", label, icon, marks: true, reason: sidebar.readOff(line.account, line.row), run }
            if (command.id === "create") return createItem(line.account, label, run)
            if (command.id === "move") return { kind: "item", label, icon, later: true, run }
            if (command.id === "delete")
                return { kind: "item", label, icon, danger: true, kbd: Keymap.hint("folders.delete"), reason: command.folders.length ? "" : FolderCommands.readOnlyText, later: true, run }
            if (command.id === "deleteForever")
                return { kind: "item", label, icon, danger: true, kbd: Keymap.hint("folders.delete"), reason: removeOff(line.account), later: true, run }
            if (command.id === "empty") return { kind: "item", label, icon, danger: true, reason: workOf(line)?.off ?? "", later: true, run }
            return command.id === "rename"
                ? { kind: "item", label, icon, kbd: Keymap.hint("folders.rename"), reason: renameOff(line.account), later: true, run }
                : { kind: "item", label, icon, run }
        })
        const makes = item => item.icon === "folder-plus"
        const rest = commands.filter(item => !item.marks)
        return grouped([commands.filter(item => item.marks), rest.filter(makes), rest.filter(item => !makes(item) && !item.danger), rest.filter(item => item.danger)])
    }
    function grouped(groups) {
        return groups.filter(group => group.length).reduce((all, group) => all.length ? all.concat({ kind: "line" }, group) : group, [])
    }
    // `point`: where the pointer is in the row, null for a key.
    function openMenu(id, point) {
        // A name on its way to the server has no command until the answer.
        const items = id === fieldId || at(id)?.naming ? [] : itemsOf(id)
        if (!items.length) return
        menu.active = true
        menu.item.items = items
        menu.lineId = id
        menu.byKey = !point
        menu.focuses = (menu.byKey || inside) && stops(at(id))
        menuOpen = true
        const row = slots.get(id).face
        if (point) menu.item.popup(row, point.x, point.y)
        else menu.item.popupFromKeyboard(row)
    }

    // ---- The line that a command changed answers once: its hover fill, or the accent for a new
    // folder, which goes again.
    property string flashed
    property bool flashedNew: false
    property real glow: 0
    SequentialAnimation {
        id: answer
        PropertyAction { target: tree; property: "glow"; value: 1 }
        PauseAnimation { duration: Theme.duration.settle * 0.7 }
        NumberAnimation {
            target: tree; property: "glow"; to: 0
            duration: Theme.duration.settle * 1.3
            easing.type: Easing.BezierSpline
            easing.bezierCurve: Theme.easing.standard
        }
    }
    function flash(id, made = false) {
        if (reduced || !order.has(id)) return
        flashed = id
        flashedNew = made
        answer.restart()
    }

    // ---- The name that is open for a change: a field over the row of the folder, and its note.
    property string fieldId
    readonly property bool typing: field.item?.activeFocus ?? false
    property Item fieldSlot: null
    // A press outside ends it now.
    property bool pressed: false
    // The line of a folder: a hidden one has it among the hidden ones.
    function lineOf(account, folder) {
        const place = account + ":" + folder
        return order.has("x:" + place) ? "x:" + place : "f:" + place
    }
    function openField() {
        const open = sidebar.renaming, old = fieldId
        if (open) refresh()
        const id = open ? lineOf(open.account, open.folder) : ""
        if (open && !order.has(id)) {
            // The panel has no row for it any more.
            Qt.callLater(() => { if (tree.sidebar.renaming === open) tree.sidebar.nameSaved(true) })
            return
        }
        if (id === old) return
        // The focus goes to the row only when the field still has it.
        if (old !== "" && field.item?.activeFocus) focusLine(order.has(old) ? old : tabStop, false, pressed ? Qt.MouseFocusReason : Qt.TabFocusReason)
        field.active = false
        fieldId = id
        fieldSlot = null
        if (id !== "") {
            settle()
            reach(id)
        }
        if (!moving) place()
        else fieldSlot = slots.get(id) ?? null
        field.active = id !== ""
    }
    Loader {
        id: field
        active: false
        z: 3
        anchors { left: parent.left; right: parent.right }
        y: (tree.fieldSlot?.y ?? 0) + (tree.fieldSlot?.shift ?? 0)
        sourceComponent: SidebarNameField {
            naming: tree.sidebar.renaming ?? shown
            // The last state stays while the field goes.
            property var shown: null
            onNamingChanged: shown = naming
            inset: tree.fieldSlot?.line?.pad ?? 10
            strong: tree.fieldSlot?.line?.strong ?? false
            noteAbove: field.y + 33 + noteHeight > tree.flickable.contentY + tree.flickable.height - tree.below && field.y - noteHeight > tree.flickable.contentY
            onEdited: text => tree.sidebar.nameEdited(text)
            onSaved: left => tree.sidebar.nameSaved(left)
            onDropped: tree.sidebar.nameDropped()
        }
    }
    // A press outside the field saves the name, also one that takes no focus. Over the whole window: what
    // is under it takes the press, and no one below hears of it then.
    Item {
        parent: tree.Window.window?.contentItem ?? tree
        anchors.fill: parent
        z: 1e9
        visible: tree.fieldId !== ""
        PointHandler {
            acceptedButtons: Qt.AllButtons
            onActiveChanged: {
                if (!active || !field.item || field.item.holds(point.scenePosition)) return
                tree.pressed = true
                tree.sidebar.nameSaved(true)
                tree.pressed = false
            }
        }
    }

    // ---- The keys. The tree is one Tab stop: the line with the focus, else the open mailbox.
    property string focusId
    property bool inside: false
    // The focus comes back to the choice, not to the line that had it before.
    readonly property string tabStop: inside && order.has(focusId) ? focusId : order.has(selected) ? selected : lines.find(stops)?.id ?? ""
    onTabStopChanged: if (!changing) place()

    function focusLine(id, scroll = true, reason = Qt.TabFocusReason) {
        if (!order.has(id)) return false
        if (scroll || !slots.has(id)) settle()
        if (scroll) reach(id)
        focusId = id
        if (!moving) place()
        const face = slots.get(id).face
        // Qt keeps the old reason of a row that has the focus already.
        if (face.activeFocus) face.focusReason = reason
        else face.forceActiveFocus(reason)
        return true
    }
    function focusCurrent(reason) { return focusLine(tabStop, true, reason) }
    function moveFocus(id, step) {
        const last = lines.length - 1
        let i = step === -Infinity ? 0 : step === Infinity ? last : order.get(id) + step
        const way = step === Infinity ? -1 : step === -Infinity ? 1 : step
        while (i >= 0 && i <= last && !stops(lines[i])) i += way
        if (i >= 0 && i <= last) focusLine(lines[i].id)
    }
    // The keys of the tree go before the shortcuts of the mail page.
    function wants(event) {
        if (undoes(event)) return event.isAutoRepeat || undoLetter !== "" || finds(letterOf(event))
        return Keymap.matches("folders.delete", event) ? true : event.modifiers & (Qt.ControlModifier | Qt.MetaModifier) ? false
            : keyNames.has(event.key) || asksMenu(event) || letters !== "" && (event.key === Qt.Key_Escape || event.key === Qt.Key_Backspace) || letterOf(event) !== ""
    }
    readonly property var keyNames: new Set([Qt.Key_Up, Qt.Key_Down, Qt.Key_Home, Qt.Key_End, Qt.Key_Left, Qt.Key_Right,
        Qt.Key_Return, Qt.Key_Enter, Qt.Key_Space])
    function asksMenu(event) {
        return event.key === Qt.Key_Menu || event.key === Qt.Key_F10 && (event.modifiers & Qt.ShiftModifier) !== 0
    }
    // A letter of a folder's name; "/" and "?" stay the page's own, a space needs a letter before it.
    function letterOf(event) {
        const text = event.text
        if (text.length !== 1 || text < " " || text === "\x7f" || "/?".includes(text) || text === " " && letters === "") return ""
        return event.modifiers & (Qt.ControlModifier | Qt.AltModifier | Qt.MetaModifier) ? "" : text
    }
    // ---- The Undo key is a letter too. While a toast offers Undo it undoes at once, as on the rest
    // of the page. Only when a folder starts with this letter it waits for a second one.
    property string undoLetter
    Timer {
        id: undoWait
        interval: 300
        onTriggered: tree.undoNow()
    }
    function undoes(event) { return letters === "" && (sidebar.undoOffered || undoLetter !== "") && letterOf(event) !== "" && Keymap.matches("app.undo", event) }
    function undoNow() {
        undoWait.stop()
        undoLetter = ""
        sidebar.undoAsked()
    }
    function key(event, id) {
        // A key that is held down undoes once.
        if (letters === "" && event.isAutoRepeat && letterOf(event) !== "" && Keymap.matches("app.undo", event)) {
            event.accepted = true
            return
        }
        if (undoLetter !== "") {
            const typed = undoLetter + letterOf(event)
            if (typed !== undoLetter && finds(typed)) {
                undoWait.stop()
                undoLetter = ""
                event.accepted = true
                return find(typed)
            }
            undoNow()
        }
        if (undoes(event)) {
            event.accepted = true
            undoLetter = letterOf(event)
            return undoWait.restart()
        }
        if (Keymap.matches("folders.delete", event)) {
            event.accepted = true
            // A key that is held down deletes one folder.
            if (!event.isAutoRepeat) deleteFolder(id)
            return
        }
        if (event.modifiers & (Qt.ControlModifier | Qt.MetaModifier)) return
        const line = at(id), shift = (event.modifiers & Qt.ShiftModifier) !== 0, alt = (event.modifiers & Qt.AltModifier) !== 0
        const letter = letterOf(event)
        if (!line) return
        if (letter !== "") {
            event.accepted = true
            return find(letters + letter)
        }
        if (letters !== "" && event.key === Qt.Key_Backspace) {
            event.accepted = true
            return letters.length > 1 ? find(letters.slice(0, -1)) : endFind()
        }
        if (letters !== "" && event.key === Qt.Key_Escape) {
            event.accepted = true
            return endFind()
        }
        if (asksMenu(event)) {
            event.accepted = true
            endFind()
            return openMenu(id, null)
        }
        if (!keyNames.has(event.key)) return
        event.accepted = true
        endFind()
        opener = id
        if (event.key === Qt.Key_Down) moveFocus(id, 1)
        else if (event.key === Qt.Key_Up) moveFocus(id, -1)
        else if (event.key === Qt.Key_Home) moveFocus(id, -Infinity)
        else if (event.key === Qt.Key_End) moveFocus(id, Infinity)
        else if (event.key === Qt.Key_Right) {
            if (line.branch && shift) openInside(id, true)
            else if (line.branch && !line.open) toggle(id)
            else if (line.branch) moveFocus(id, 1)
        } else if (event.key === Qt.Key_Left) {
            if (line.branch && line.open) shift ? openInside(id, false) : toggle(id)
            else if (line.up !== "") focusLine(line.up)
        // A key that is held down acts once.
        } else if (!event.isAutoRepeat) activate(id, alt)
        opener = ""
    }

    function deleteFolder(id) {
        const line = at(id), command = line?.kind === "row" && id !== fieldId && !line.naming ? line.row.menu?.find(c => c.id === "delete" || c.id === "deleteForever") : null
        endFind()
        if (command) folderCommand(line.account, line.row, command)
    }

    // ---- Letters find a folder: first among the lines, from the focused one on and round, then in
    // the closed branches, which then open. A second goes by without a letter: the next one starts
    // a new search.
    property string letters
    property string found
    property var mark: []
    Timer {
        id: pause
        interval: 1000
        onTriggered: tree.endFind()
    }
    function endFind() {
        pause.stop()
        letters = ""
        found = ""
        mark = []
    }
    // One letter in the place of each, so a place in the folded name is a place in the name.
    function fold(text) {
        return text.replace(/[^\x00-\x7f]/g, letter => letter.normalize("NFD")[0]).toLowerCase()
    }
    function nameOf(line) { return line.name ?? line.row.label }
    // Where `want` is in the name: at its start, or at the start of a word (`inner`).
    function hit(name, want, inner) {
        const text = fold(name)
        if (!inner) return text.startsWith(want) ? 0 : -1
        for (let i = text.indexOf(want, 1); i > 0; i = text.indexOf(want, i + 1)) if (/[\s\-_.(&]/.test(text[i - 1])) return i
        return -1
    }
    function search(list, want) {
        for (const inner of [false, true]) {
            for (const line of list) {
                const start = hit(nameOf(line), want, inner)
                if (start >= 0) return { id: line.id, node: line.node ? null : line, start }
            }
        }
        return null
    }
    // From this line on and round, then in the closed branches.
    function look(want, from) {
        return search(lines.slice(from).concat(lines.slice(0, from)).filter(stops), fold(want))
            ?? search(rows.nodes().filter(node => !order.has(node.id)), fold(want))
    }
    function finds(typed) { return look(typed, 0) !== null }
    function find(typed) {
        pause.restart()
        const here = Math.max(0, order.get(focusId) ?? 0)
        // The first letter goes on from the next line, a longer word can stay on this one.
        const from = typed.length === 1 && letters === "" ? here + 1 : here
        let want = typed
        let next = look(want, from)
        // The same letter again and again: the next name with that letter.
        if (!next && typed.length > 1 && [...fold(typed)].every(letter => letter === fold(typed)[0])) {
            want = typed[0]
            next = look(want, here + 1)
        }
        if (!next) return
        letters = want
        if (!order.has(next.id)) reveal(next.node)
        found = next.id
        mark = [next.start, next.start + want.length]
        focusLine(next.id)
    }
    function reveal(node) {
        own = true
        const keys = []
        if (node.hidden) keys.push("hidden")
        else for (let up = node.parent; up; up = up.parent) keys.push(up.key)
        if (keys.length) branchToggled(node.account, keys, true)
        const group = at("g:" + node.account)
        if (group && !group.open) sidebar.accountToggled(group.index, true)
        refresh()
        own = false
    }

    // ---- What a line looks like.
    // The lines that show where the folders inside a folder start, while the panel is in use.
    property real guides: busy || inside ? 1 : 0
    Behavior on guides { NumberAnimation { duration: Theme.fade(Theme.duration.fast) } }

    component Slot: Item {
        id: slot
        property string kind
        // The line, and while a branch moves the line it was (null when nothing of it changes).
        property var line: null
        property var was: null
        // 1: a line that comes, -1: one that goes, 0: one that stays.
        property int run: 0
        // The part of the line above its cut edge, as a place less than 0.
        property real shift: 0
        // It goes over the other lines, on the ground of the panel.
        property bool over: false
        z: over ? 1 : 0
        // The slot is on its way to another line: nothing fades.
        property bool still: false
        property Item face: null
        readonly property string lineId: line?.id ?? ""
        readonly property bool hushed: tree.hushed && lineId !== tree.clicked
        readonly property bool stop: lineId !== "" && lineId === tree.tabStop
        anchors { left: parent?.left; right: parent?.right }
        opacity: run === 0 ? 1 : run > 0 ? tree.seen : 1 - tree.seen
        function mixed(from, to) { return was ? from + (to - from) * tree.mix : to }
        function focusMoved() {
            if (face.focus) tree.focusId = lineId
            else if (tree.focusId === lineId) tree.focusId = ""
        }
    }

    Component {
        id: rowSlot
        Slot {
            id: slot
            kind: "row"
            face: row
            Rectangle {
                visible: slot.over
                anchors.fill: parent
                color: tree.sidebar.island ? Theme.island : Theme.navGround
            }
            Rectangle {
                visible: tree.glow > 0 && slot.lineId === tree.flashed
                anchors.fill: row
                radius: Theme.radiusMd
                color: tree.flashedNew ? Theme.accentSoft : tree.sidebar.island ? Theme.surfaceHover : Theme.navHover
                opacity: tree.glow
            }
            SidebarItem {
                id: row
                // The row in `Mailboxes.json`, for tests.
                readonly property var modelData: slot.line?.row ?? null
                readonly property var line: slot.line
                anchors { left: parent.left; right: parent.right }
                y: slot.shift
                onIsland: tree.sidebar.island
                still: slot.still
                hushed: slot.hushed
                editing: slot === tree.fieldSlot
                isMenuOpen: slot.lineId !== "" && slot.lineId === menu.lineId
                focusPolicy: slot.stop || activeFocus ? Qt.TabFocus : Qt.NoFocus
                icon.name: line?.icon ?? ""
                text: line?.name ?? ""
                leftPadding: slot.mixed(slot.was?.pad ?? 0, line?.pad ?? 10)
                current: line !== null && tree.sidebar.isSelected(line.account, line.mailbox, line.folder)
                quiet: line !== null && (line.bare || line.quiet)
                health: line?.making || line?.naming || tree.workOf(line)?.turns ? "syncing" : ""
                healthText: line?.naming ? qsTr("Renaming") : line?.making ? qsTr("Creating the folder…") : qsTr("Hyperbox is changing this folder…")
                offReason: line?.key === "new" ? tree.createOff(line.account) : ""
                unread: line?.strong ?? false
                count: line?.count ?? 0
                countUnread: line?.unread ?? false
                countDanger: line?.danger ?? false
                countWords: line?.words ?? ""
                sum: line?.sum ?? false
                branch: line !== null && (line.branch || (slot.was?.branch ?? false))
                open: line?.open ?? false
                turn: slot.mixed(slot.was?.open ? 1 : 0, open ? 1 : 0)
                arrowOpacity: slot.mixed(slot.was?.branch ? 1 : 0, line?.branch ? 1 : 0)
                wideArrow: tree.leaves
                lead: slot.was ? slot.was.lead : line?.lead ?? []
                leadTo: line?.lead ?? []
                leadMix: slot.was ? tree.mix : 1
                // The row's own words, also when another row is open.
                problem: line?.problem || (current ? tree.problem : "")
                mark: slot.lineId === tree.found && tree.found !== "" ? tree.mark : []
                spoken: line ? line.path.join(", ") : ""
                tip: line && line.path.length > 1 ? line.path.join(" › ") : nameCut || line?.key === "new" ? text : ""
                tipKbd: line?.key === "new" ? Keymap.hint("folders.create") : ""
                tipBelow: tree.sidebar.fill
                Accessible.role: Accessible.TreeItem
                Accessible.expandable: branch
                Accessible.expanded: open
                Accessible.selected: current
                onFocusChanged: slot.focusMoved()
                onActiveFocusChanged: tree.inside = activeFocus
                onClicked: tree.activate(slot.lineId, altPressed)
                // The second click of a double click does nothing.
                onDoubleClicked: {}
                onArrowClicked: all => tree.toggle(slot.lineId, all)
                TapHandler {
                    acceptedButtons: Qt.RightButton
                    onTapped: eventPoint => tree.openMenu(slot.lineId, eventPoint.position)
                }
                Keys.onShortcutOverride: event => { event.accepted = tree.wants(event) }
                Keys.onPressed: event => tree.key(event, slot.lineId)
            }
            Repeater {
                model: 3
                Rectangle {
                    required property int index
                    readonly property int level: slot.line?.level ?? 0
                    visible: index < Math.min(level, rows.deepest) && tree.guides > 0
                    // Under the middle of the icon of the folder around this row.
                    x: (slot.line?.base ?? 0) + rows.step * index + 7
                    width: 1
                    y: slot.shift
                    height: (slot.line?.size ?? 0) - ((slot.line?.cut ?? 0) <= index ? 5 : 0)
                    color: Theme.line
                    opacity: tree.guides * slot.mixed(slot.was?.kept ? 0 : 1, slot.line?.kept ? 0 : 1)
                }
            }
        }
    }
    Component {
        id: groupSlot
        Slot {
            id: slot
            kind: "group"
            face: head
            readonly property var account: tree.sidebar.accounts[line?.index ?? -1] ?? null
            SidebarGroupHead {
                id: head
                readonly property var line: slot.line
                anchors { left: parent.left; right: parent.right }
                y: slot.shift
                onIsland: tree.sidebar.island
                hushed: slot.hushed
                inTree: true
                focusPolicy: slot.stop || activeFocus ? Qt.TabFocus : Qt.NoFocus
                text: line?.name ?? ""
                tone: slot.account?.tone ?? 1
                iconPath: slot.account?.iconPath ?? ""
                letter: slot.account?.letter ?? ""
                avatar: slot.account?.avatar ?? ""
                open: line?.open ?? false
                turn: slot.mixed(slot.was?.open ? 1 : 0, open ? 1 : 0)
                strong: line?.strong ?? false
                count: line?.count ?? 0
                mark: slot.lineId === tree.found && tree.found !== "" ? tree.mark : []
                Accessible.role: Accessible.TreeItem
                Accessible.expandable: true
                Accessible.expanded: open
                onMenuOpenChanged: tree.menuOpen = menuOpen
                onFocusChanged: slot.focusMoved()
                onActiveFocusChanged: tree.inside = activeFocus
                creates: slot.account?.creates ?? false
                createOff: slot.account?.createOff ?? ""
                onCreateRequested: tree.folderCommand(line.account, null, { id: "create" })
                hiddenFolders: line?.hidden ?? 0
                hiddenOpen: line?.hiddenOpen ?? false
                onSwitched: (open, all) => tree.toggleTo(slot.lineId, open, all)
                onHiddenSwitched: open => tree.toggleHidden(slot.lineId, open)
                Keys.onShortcutOverride: event => { event.accepted = tree.wants(event) }
                Keys.onPressed: event => tree.key(event, slot.lineId)
            }
        }
    }
    Component {
        id: labelSlot
        // .hb-sidebar__label: padding 14px 10px 4px, 500 12px/16px, fg-subtle.
        Slot {
            id: slot
            kind: "label"
            face: label
            readonly property bool commands: tree.sidebar.account?.creates ?? false
            HoverHandler { id: over }
            TapHandler {
                acceptedButtons: Qt.RightButton
                onTapped: eventPoint => tree.openMenu(slot.lineId, slot.mapToItem(label, eventPoint.position))
            }
            Label {
                id: label
                anchors { left: parent.left; leftMargin: 10; top: parent.top; topMargin: 14 }
                style: Theme.text.labelSm
                color: Theme.fgSubtle
                text: qsTr("Folders")
            }
            IconButton {
                objectName: "folderActions"
                visible: slot.commands
                anchors { right: parent.right; rightMargin: 4; verticalCenter: label.verticalCenter }
                size: "sm"
                onNav: !tree.sidebar.island
                // The tree is one Tab stop: the keys have the shortcut and the command palette.
                focusPolicy: Qt.NoFocus
                active: slot.lineId !== "" && slot.lineId === menu.lineId
                opacity: over.hovered || active ? 1 : 0
                icon.name: "more"
                text: qsTr("Folder actions")
                onClicked: tree.openMenu(slot.lineId, mapToItem(label, 0, height + Theme.space1))
            }
        }
    }
    Component {
        id: waitSlot
        // The first look at the folders: the places of five rows, after delay-spinner.
        Slot {
            id: slot
            kind: "wait"
            Accessible.role: Accessible.StaticText
            Accessible.name: qsTr("Checking the folder list")
            Skeleton {
                anchors { left: parent.left; leftMargin: 10; top: parent.top; topMargin: 7 }
                width: 15
                Accessible.ignored: true
                lines: [100, 100, 100, 100, 100]
                barHeight: 15
                spacing: 16
            }
            Skeleton {
                anchors { left: parent.left; leftMargin: 35; top: parent.top; topMargin: 10 }
                width: 118
                Accessible.ignored: true
                lines: [81, 61, 100, 71, 54]
                barHeight: 10
                spacing: 21
            }
        }
    }
}
