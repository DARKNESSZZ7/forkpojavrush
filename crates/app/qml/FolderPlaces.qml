import QtQuick
import Hyperbox.Ui

// "Move folder" (board Folders, states move-folder and move-folder-find): the new place of a folder,
// in its own account. The places are the ones at the time it opened.
CommandPalette {
    id: root

    required property FolderCreation creation

    // The folder's account and its row.
    property var entry: null
    property var row: null

    // `parent`: the id of the new folder around it, or -1 for the top level. `key` is its row's key.
    signal chosen(real parent, string key)

    function show(account, folder) {
        query = ""
        entry = account
        row = folder
        open()
        input.forceActiveFocus()
    }

    function keyOf(row) { return creation.sidebarState.rowKey(row) }
    readonly property string now: String(row?.parent ?? "")
    readonly property string topLabel: qsTr("Top level of %1").arg(entry?.name ?? "")
    // The keys of the places that have a folder with this name.
    readonly property var taken: new Set((row ? entry?.rows ?? [] : [])
        .filter(r => r.id !== row.id && !r.category && creation.same(r.label, row.label)).map(r => String(r.parent ?? "")))
    readonly property var places: {
        const moved = new Set(row ? [keyOf(row)] : [])
        const all = []
        for (const r of entry?.rows ?? []) {
            const key = keyOf(r)
            // The rows are in the order of the tree: a folder comes after the one around it.
            if (moved.has(key) || moved.has(String(r.parent ?? ""))) moved.add(key)
            else if (key === now || r.place >= 0 && !r.hidden && !taken.has(key))
                all.push({ id: r.id, key, row: r, parts: r.path.map(part => FolderFind.fold(part)) })
        }
        return all
    }
    readonly property var words: FolderFind.words(query)
    // Where one folder has all the others (`root`), that one is the top level.
    readonly property bool top: row !== null && (now === "" || entry.creates && (entry.root ?? null) === null && !taken.has(""))
        && (words.length === 0 || FolderFind.match([FolderFind.fold(topLabel)], words) !== null)
    function item(place, marks) {
        return { label: place.row.label, path: place.row.path, marks, icon: place.key === "inbox" ? "inbox" : "folder",
                 parent: place.row.place, key: place.key, current: place.key === now }
    }

    objectName: "folderPlaces"
    title: qsTr("Move folder")
    prefix: qsTr("Move %1 to").arg(row?.label ?? "")
    placeholder: qsTr("Folder name")
    emptyText: qsTr("Try the name of the folder or of its parent.")
    shortcutLink: true
    groups: [
        { title: "", items: top ? [{ label: topLabel, account: entry.tone, parent: -1, key: "", current: now === "" }] : [] },
        { title: entry?.name ?? "", items: words.length === 0 ? places.map(place => item(place, []))
            : FolderFind.find(places, query, []).map(hit => item(hit.folder, hit.marks)) }
    ].filter(group => group.items.length > 0)
    onActivated: item => chosen(item.parent, item.key)
}
