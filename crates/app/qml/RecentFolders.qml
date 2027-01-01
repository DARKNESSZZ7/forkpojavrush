import QtQml
import QtCore
import Hyperbox

// The folders that the person moved mail to last, for the move picker: by folder id, for each
// account, on this computer.
QtObject {
    id: root

    // The accounts of the sidebar: { id, address }.
    property var accounts: []
    // More than the picker shows: it leaves out the folders that are gone.
    readonly property int kept: 20

    function key(account) { return JSON.stringify([account.id, account.address]) }
    // What the settings file holds, or nothing when it cannot be read.
    function read() {
        try {
            const all = JSON.parse(store.folders)
            return all && typeof all === "object" ? all : {}
        } catch (e) {
            return {}
        }
    }
    // Only the present accounts: a removed account leaves nothing.
    function write(all) {
        const present = {}
        for (const a of accounts)
            if (all[key(a)]) present[key(a)] = all[key(a)]
        const text = JSON.stringify(present)
        if (text !== store.folders) store.folders = text
    }

    // The ids of the folders of the account `id`, the last one first.
    function of(id) {
        const account = accounts.find(a => a.id === id)
        const ids = account ? read()[key(account)] : null
        return Array.isArray(ids) ? ids : []
    }
    function use(id, folder) {
        const account = accounts.find(a => a.id === id)
        if (!account) return
        const all = read()
        all[key(account)] = [folder].concat(of(id).filter(f => f !== folder)).slice(0, kept)
        write(all)
    }
    // Before the accounts load there are none, and that removes nothing.
    property bool loaded: false
    onAccountsChanged: {
        if (accounts.length > 0) loaded = true
        if (loaded) write(read())
    }

    property list<QtObject> parts: [
        Settings {
            id: store
            location: AppInfo.settingsFile
            category: "move"
            property string folders: "{}"
        }
    ]
}
