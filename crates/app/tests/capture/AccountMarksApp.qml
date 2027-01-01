import QtQuick
import QtQuick.Templates as T
import QtCore
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"
import "../../../ui/tests/support/reveal.js" as Scroll

// Captures of the account marks (artboard AccountMarks) on the real window (Main.qml) in the demo.
// The out file's name picks the view, the theme, the layout and the window size:
//   hyperbox-capture file://$PWD/crates/app/tests/capture/AccountMarksApp.qml <dir>/list+bar-dark-islands-1440x900.png 1440 900 dark
// Views: list+bar, list+dot, list+icon (the Unified Inbox in that style; "+comfortable" after the
// style for that density, list+icon+comfortable), list+letters (the Icon style with no icons
// chosen), appearance (Settings › Appearance at Account in the list), account (the first account's
// page), icons (its icon picker open). Every view but list+letters gives the demo accounts icons
// first (house, heart, briefcase).
Item {
    id: test
    readonly property bool busy: true
    readonly property var args: Qt.application.arguments.filter(a => !a.startsWith("-qmljsdebugger="))
    readonly property string out: args[2]
    readonly property var parts: String(out).split("/").pop().replace(/\.png$/, "").match(/^([\w+]+)-(dark|light)-(classic|islands|inverted)-(\d+)x(\d+)$/)
    readonly property var view: parts[1].split("+")
    readonly property string theme: parts[2]
    readonly property string layout: parts[3]
    readonly property int windowWidth: Number(parts[4])
    readonly property int windowHeight: Number(parts[5])
    readonly property bool icons: view[1] !== "letters"

    Settings { id: look; location: AppInfo.settingsFile; category: "appearance" }
    Component.onCompleted: {
        look.setValue("mode", test.theme)
        look.setValue("theme", "hyperbox")
        look.setValue("layout", test.layout)
        look.setValue("motion", "full")
        look.setValue("density", view.includes("comfortable") ? "comfortable" : "compact")
        look.setValue("accountStyle", view[0] === "list" ? (view[1] === "letters" ? "icon" : view[1]) : "bar")
        look.sync()
        mainLoader.active = true
    }
    Loader {
        id: mainLoader
        active: false
        sourceComponent: Main { width: test.windowWidth; height: test.windowHeight }
    }
    readonly property var main: mainLoader.item
    Item { id: probe; parent: test.main ? test.main.contentItem : null; readonly property var overlay: T.Overlay.overlay }
    LayoutAudit { id: audit }

    function find(item, test) {
        if (!item || !item.visible) return null
        if (test(item)) return item
        for (const child of item.children) {
            const found = find(child, test)
            if (found) return found
        }
        return null
    }
    function shell() { return find(main.contentItem, i => i.compose !== undefined && i.openGlobalMore !== undefined) }
    function pages() { return find(main.contentItem, i => i.sectionPages !== undefined && i.openAccount !== undefined) }
    function accounts() { return JSON.parse(MailService.accountsJson) }
    function giveIcons() {
        const names = ["house", "heart", "briefcase"]
        accounts().forEach((a, i) => MailService.setAccountIcon(a.id, names[i % names.length]))
    }
    function open() {
        if (view[0] === "appearance") {
            main.openSettingsSection(qsTr("Appearance"))
            Qt.callLater(() => Scroll.reveal(pages().accountStyleControl))
        } else if (view[0] === "account" || view[0] === "icons") {
            main.openSettingsSection(qsTr("Accounts"))
            Qt.callLater(() => pages().openAccount(accounts()[0].id))
        }
    }
    function picker() { return find(main.contentItem, i => i.objectName === "iconTrigger") }

    property bool shot: false
    function shoot() {
        if (shot) return
        shot = true
        audit.run(main, probe.overlay)
        main.contentItem.grabToImage(result => {
            if (!result.saveToFile(test.out)) console.error("cannot write " + test.out)
            Qt.quit()
        })
    }
    property double mark: 0
    function since(ms) { return Date.now() - mark > ms }
    StepDriver {
        windows: test.main ? [test.main] : []
        timeout: 20000
        steps: [
            { what: "the window is up", until: () => !!test.main && !!test.main.contentItem && !!test.shell(), then: () => { test.main.width = test.windowWidth; test.main.height = test.windowHeight } },
            { what: "the mail is there", until: () => !!test.shell().mailboxChosen, then: () => {
                if (test.icons) test.giveIcons()
            } },
            { what: "the icons are saved", until: () => !test.icons || test.accounts().every(a => a.icon !== ""), then: () => { test.open(); test.mark = Date.now() } },
            { what: "settled", until: () => test.since(1200), then: () => {
                if (test.view[0] !== "icons") return test.shoot()
                test.picker().clicked()
                test.mark = Date.now()
            } },
            { what: "the picker is open", until: () => test.since(600), then: () => test.shoot() }
        ]
    }
}
