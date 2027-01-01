import QtQuick
import Hyperbox.Ui
import Hyperbox

// The move picker (board Folders, states move* and add*): the folders of one account with their
// paths. The ones used last are on top until the person types. A name that no folder has gets a row
// that creates the folder (states move-create*).
CommandPalette {
    id: picker

    // The threads, and what is true of all of them: `folders` ({ id, path, role, hidden,
    // off, label }, in the order of the panel) and `accountName`.
    property var rows: []
    property var facts: null
    // The rows are the selection's.
    property bool bulk: false
    // The threads stay in their folders and get one more.
    property bool adding: false
    // The ids of the folders where the choice changes nothing.
    property var present: []
    // The ids of the folders used last, the last one first.
    property var recent: []

    // The window's FolderCreation; null where no folder can be created.
    property var creation: null
    // The request for the new folder, and why the server refused it, until the text changes.
    property int ask: -1
    property string refusal
    property bool tried: false

    // The choice, with its name for the toast.
    signal chosen(real folder, string name)

    onActivated: item => item.creates ? create(item) : chosen(item.folderId, nameOf(item))
    onQueryChanged: {
        refusal = ""
        tried = false
    }
    // The picker closed before the answer: no thread moves.
    onAboutToHide: {
        if (ask >= 0) creation.leave(ask)
        ask = -1
    }
    function create(item) {
        if (ask >= 0) return
        refusal = ""
        tried = true
        ask = creation.create(facts.accountId, item.creates.parent, item.creates.name, (folder, reason) => {
            ask = -1
            if (folder < 0) {
                refusal = reason
                return
            }
            creation.newest = folder
            close()
            chosen(folder, item.creates.name)
        }, false)
    }
    SlowAnswer { id: answer; waiting: picker.ask >= 0 }
    Binding { target: picker.input; property: "readOnly"; value: picker.ask >= 0 }

    function show(threads, about, checked, places, used, more = false) {
        query = ""
        facts = null
        rows = threads
        bulk = checked
        adding = more
        present = places
        recent = used
        facts = about
        open()
        input.forceActiveFocus()
    }

    // The name of the folder of `item`, for the toast of the move: the whole path when another
    // folder of the account has the same name.
    function nameOf(item) {
        const name = FolderFind.fold(item.label).flat
        const same = folders.filter(f => f.parts[f.parts.length - 1].flat === name)
        return same.length > 1 ? item.path.join(" › ") : item.label
    }

    readonly property var icons: ({ inbox: "inbox", archive: "archive", sent: "send", drafts: "file", spam: "spam", trash: "trash" })
    // In an account with labels, mail is in one folder and can get any label. In the others, Trash,
    // Spam and Archive take a thread out of its other folders.
    readonly property bool labels: (facts?.folders ?? []).some(f => f.label)
    readonly property var offered: (facts?.folders ?? []).filter(f => labels ? f.label === adding
        : !adding || !["spam", "trash", "archive"].includes(f.role))
    // The folders as FolderFind reads them.
    readonly property var folders: offered.map(f => Object.assign({ parts: f.path.map(part => FolderFind.fold(part)) }, f))
    function isBin(folder) { return folder.role === "spam" || folder.role === "trash" }
    function entry(folder, marks) {
        const off = folder.off
        return {
            label: folder.path[folder.path.length - 1], path: folder.path, marks,
            icon: icons[folder.role] ?? "folder", folderId: folder.id,
            current: present.includes(folder.id), off: off !== "",
            side: off === "readOnly" ? qsTr("Read only") : off === "unopened" ? qsTr("Does not open") : folder.hidden ? qsTr("Hidden") : "",
            tip: off === "readOnly" ? qsTr("You can only read this folder.")
                : off === "unopened" ? qsTr("Hyperbox cannot open this folder.") : ""
        }
    }
    // Sent and Drafts take no mail: they show only when the person types their name, to say so.
    function idle() {
        const places = folders.filter(f => f.off !== "never" && !f.hidden)
        const used = recent.map(id => places.find(f => f.id === id))
            .filter(f => f && !isBin(f) && f.off === "" && !present.includes(f.id)).slice(0, 5)
        const rest = places.filter(f => !isBin(f) && !used.includes(f))
        return { note: "", still: false, danger: false, groups: grouped(used, rest, places.filter(isBin), f => entry(f, [])) }
    }
    function typed(text) {
        const found = FolderFind.find(folders, text, recent).filter(hit => hit.exact || hit.folder.off !== "never")
        const exact = found.filter(hit => hit.exact)
        const only = exact.length === 1 ? exact[0].folder : null
        const name = only ? only.path[only.path.length - 1] : ""
        const note = !only ? ""
            : only.off === "never" ? qsTr("Mail cannot move to %1.").arg(name)
            : present.includes(only.id) ? qsTr("This mail is already in %1.").arg(name) : ""
        const made = exact.length === 0 ? newFolder(text, found.length > 0) : null
        return { note: made?.note ?? note, still: note !== "", danger: made?.danger ?? false,
                 groups: grouped([], found.filter(hit => !isBin(hit.folder)), found.filter(hit => isBin(hit.folder)),
                                 hit => entry(hit.folder, hit.marks)).concat(made ? [{ title: "", items: [made.item] }] : []) }
    }
    // The row that creates the typed folder, after the folders that match (`others`), and the note about
    // it. Null when the text is no name for a new one, and where mail can only get labels: in a new
    // folder it would leave its own.
    function newFolder(text, others) {
        if (adding && labels) return null
        const owner = creation?.accountOf(facts.accountId)
        if (!owner) return null
        const { parent, name, bad } = creation.check(owner.id, null, text)
        if (name === "" || !parent && !owner.creates || bad !== "" && others && !tried) return null
        const offText = creation.sidebarState.offline(owner.id) ? creation.sidebarState.offlineText : ""
        const wrong = refusal !== "" ? refusal : ask >= 0 ? "" : bad
        const named = answer.spins ? qsTr("Creating “%1”…").arg(name)
            : parent && parent.id !== owner.root ? creation.both(qsTr("Create “%1” in %2"), name, parent.path.join(" › ")) : qsTr("Create “%1”").arg(name)
        return {
            note: wrong !== "" ? wrong : answer.slow ? creation.slowText(owner.id) : others ? "" : offText,
            danger: wrong !== "",
            item: { label: named, icon: "folder-plus", hint: answer.spins ? "" : owner.name, unmarked: true, keep: true, busy: answer.spins,
                    off: ask < 0 && (offText !== "" || bad !== ""), tip: offText, creates: { parent, name } }
        }
    }
    function grouped(used, rest, bins, made) {
        return [{ title: qsTr("Recent"), items: used.map(made) },
                { title: facts.accountName, items: rest.map(made) },
                { title: qsTr("Spam and Trash"), items: bins.map(made) }].filter(g => g.items.length > 0)
    }
    readonly property var view: !facts ? { note: "", still: false, danger: false, groups: [] }
        : FolderFind.words(query).length === 0 ? idle() : typed(query)

    title: adding ? qsTr("Add to folder…") : qsTr("Move to folder…")
    prefix: adding ? qsTr("Add to") : qsTr("Move to")
    placeholder: qsTr("Folder name")
    emptyText: qsTr("Try the name of the folder or of its parent.")
    groups: view.groups
    note: view.note
    noteDanger: view.danger
    still: view.still
    held: tried
    shortcutLink: true
}
