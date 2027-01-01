// serial
import QtCore
import QtQuick
import QtTest
import QtQuick.Templates as T
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Runs the Updates UI journey on Main.qml with a fake Updates bridge:
// More › Update now opens Settings › General and downloads, switches persist and forward settings,
// checking disables both switches, Check for updates calls checkNow, Copy version shows Copied,
// the update channel persists and reaches the bridge, each step sends one desktop notification with its version,
// source/unsupported hides the update controls, and More › Restart to update sets restartVersion.
Item {
    id: test
    readonly property bool busy: driver.busy

    Settings { id: look; location: AppInfo.settingsFile; category: "appearance" }
    Settings { id: updatePrefs; location: AppInfo.settingsFile; category: "updates" }
    Component.onCompleted: {
        look.setValue("theme", "dark")
        look.setValue("layout", "islands")
        look.setValue("motion", "full")
        look.sync()
        updatePrefs.setValue("checkAutomatically", true)
        updatePrefs.setValue("installAutomatically", false)
        updatePrefs.setValue("channel", "")
        updatePrefs.setValue("lastChecked", Date.now() - 12 * 60000)
        updatePrefs.setValue("lastRunVersion", AppInfo.version)
        updatePrefs.setValue("restartVersion", "")
        updatePrefs.setValue("restartFrom", "")
        updatePrefs.setValue("failToastFor", "")
        updatePrefs.setValue("notesJson", "{}")
        updatePrefs.sync()
        mainLoader.active = true
    }

    Loader {
        id: mainLoader
        active: false
        sourceComponent: Main { width: 1280; height: 800; desktop: portal }
    }
    readonly property var main: mainLoader.item

    TestEvent { id: input }

    QtObject {
        id: portal
        property bool liveProfile: false
        property bool backgroundAllowed: true
        property bool backgroundReady: true
        property bool autostart: false
        property var updateNotices: []
        signal activated(string kind, real account, real target, string detail, string token)
        function setForeground(value) {}
        function setCalendarShown(value) {}
        function configure(all, json, twelveHour, codes, sounds) {}
        function stillRunning() {}
        function updateAvailable(title, body, button) { updateNotices = updateNotices.concat([[title, body, button].join("|")]) }
    }

    QtObject {
        id: fake
        property string kind: "selfUpdating"
        property string state: "available"
        property string newVersion: "9.9.9"
        property real newSize: 12373196
        property string released: "2026-11-28T10:00:00Z"
        property string newNotesJson: "[]"
        property real progress: 0.36
        readonly property real now: Format.now ?? Date.now()
        property real lastChecked: now - 12 * 60000
        property real nextCheck: new Date(2026, 10, 29, 18, 40).getTime()
        property bool lastCheckFailed: false
        property bool installsOnQuit: true
        property bool waitsForStable: false
        property string explanation: ""
        property string command: ""
        property string packageLabel: ""
        property string packageSource: ""

        property int checkNowCalls: 0
        property int downloadNowCalls: 0
        property int setSettingsCalls: 0
        property var lastSetSettings: null
        property int restoreLastCheckedCalls: 0
        property real lastRestoredLastChecked: -1
        property int prepareRestartCalls: 0
        property int refreshInstalledCalls: 0

        function checkNow() { checkNowCalls++ }
        function downloadNow() { downloadNowCalls++ }
        function setSettings(check, install) {
            setSettingsCalls++
            lastSetSettings = { check: check, install: install }
        }
        property var followed: []
        function followNightly(nightly) { followed = followed.concat(nightly) }
        function restoreLastChecked(ms) {
            restoreLastCheckedCalls++
            lastRestoredLastChecked = ms
        }
        function prepareRestart() { prepareRestartCalls++ }
        function refreshInstalled() { refreshInstalledCalls++ }
    }

    function check(ok, what) {
        if (!ok) throw Error(what)
    }
    function find(item, match) {
        if (!item || !item.visible) return null
        if (match(item)) return item
        for (const child of item.children ?? []) {
            const hit = find(child, match)
            if (hit) return hit
        }
        return null
    }
    Item { id: probe; parent: test.main ? test.main.contentItem : null; readonly property var overlay: T.Overlay.overlay }
    function overlay() { return { visible: true, children: [main.contentItem, probe.overlay].filter(i => !!i) } }
    function named(name) { return find(overlay(), i => i.objectName === name) }
    function shell() { return find(main.contentItem, i => i.compose !== undefined && i.openGlobalMore !== undefined) }
    function settings() { return find(main.contentItem, i => i.pages !== undefined && i.nav !== undefined && i.removeDialog !== undefined) }
    function moreButton() { return named("workspaceMore") }

    function menuReady(item) {
        if (!item || !item.visible) return false
        for (let p = item; p; p = p.parent)
            if (p.opacity < 1) return false
        return true
    }

    function reveal(item) {
        let p = item?.parent
        while (p) {
            if (p.contentY !== undefined && p.contentHeight !== undefined) {
                const pos = item.mapToItem(p.contentItem, 0, 0)
                if (pos.y + item.height > p.contentY + p.height)
                    p.contentY = Math.min(p.contentHeight - p.height, pos.y + item.height - p.height + 24)
                else if (pos.y < p.contentY)
                    p.contentY = Math.max(0, pos.y - 24)
                return
            }
            p = p.parent
        }
    }
    function click(item, label) {
        check(item !== null, "missing control: " + label)
        reveal(item)
        input.mouseClick(item, item.width / 2, item.height / 2, Qt.LeftButton, Qt.NoModifier, -1)
    }

    property var checkSwitchRef: null
    property var installSwitchRef: null
    property var checkButtonRef: null

    property bool quitAsked: false
    property bool menuOpenAtQuit: false
    StepDriver {
        id: driver
        windows: test.main ? [test.main] : []
        timeout: 8000
        steps: [
            { what: "the window and mailbox load",
              until: () => !!test.main && test.main.visible && !!test.main.contentItem && !!test.shell()?.mailboxChosen,
              then: () => {
                  main.updates.source = fake
                  check(main.updates.prefs.checkAutomatically === true, "checkAutomatically starts true")
                  check(main.updates.prefs.installAutomatically === false, "installAutomatically starts false")
                  check(moreButton().Accessible.name.includes("update available"),
                        "More Accessible.name expected 'update available', got: " + moreButton().Accessible.name)
                  click(moreButton(), "workspaceMore (available)")
              } },

            { what: "More menu shows Update now",
              until: () => menuReady(named("moreUpdateItem")) && shell().globalMenusOpen,
              then: () => {
                  const item = named("moreUpdateItem")
                  check(item.text === "Update now", "expected 'Update now', got: " + item.text)
                  click(item, "moreUpdateItem (Update now)")
              } },

            { what: "Update now opens Settings General and calls downloadNow once",
              until: () => {
                  const s = settings()
                  return !!s && s.visible && s.parent.opacity === 1 && !s.pages.stack.busy
                      && s.section === qsTr("General") && !!named("checkAutomaticallySwitch")
                      && fake.downloadNowCalls === 1
              },
              then: () => {
                  check(fake.downloadNowCalls === 1, "expected 1 downloadNow call, got " + fake.downloadNowCalls)
                  test.checkSwitchRef = named("checkAutomaticallySwitch")
                  test.installSwitchRef = named("installAutomaticallySwitch")
                  check(test.checkSwitchRef.checked === true, "checkAutomaticallySwitch should start checked")
                  check(test.installSwitchRef.checked === false, "installAutomaticallySwitch should start unchecked")

                  const beforeCheck = fake.setSettingsCalls
                  click(test.checkSwitchRef, "checkAutomaticallySwitch")
                  check(main.updates.prefs.checkAutomatically === false, "prefs.checkAutomatically should turn false")
                  check(fake.setSettingsCalls === beforeCheck + 1, "setSettings should be called on check toggle")
                  check(fake.lastSetSettings.check === false && fake.lastSetSettings.install === false,
                        "expected setSettings(false, false), got " + JSON.stringify(fake.lastSetSettings))

                  const beforeInstall = fake.setSettingsCalls
                  click(test.installSwitchRef, "installAutomaticallySwitch")
                  check(main.updates.prefs.installAutomatically === true, "prefs.installAutomatically should turn true")
                  check(fake.setSettingsCalls === beforeInstall + 1, "setSettings should be called on install toggle")
                  check(fake.lastSetSettings.check === false && fake.lastSetSettings.install === true,
                        "expected setSettings(false, true), got " + JSON.stringify(fake.lastSetSettings))

                  fake.state = "downloading"
              } },

            // Each progress report changes the amount in place: no fade, so the caption never blinks.
            { what: "a progress report changes the amount without a fade",
              until: () => {
                  const u = settings().pages.updateStatus
                  return u.shown.slot === "bar" && u.contentOpacity === 1
              },
              then: () => {
                  const u = settings().pages.updateStatus
                  fake.progress = 0.65
                  check(u.shown.caption.startsWith(u.megabytes(fake.newSize * 0.65) + " of "),
                        "the amount should change at once, got: " + u.shown.caption)
                  const caption = find(u.statusItem, i => i.text === u.shown.caption)
                  check(caption !== null, "the caption label shows the new amount")
                  for (let p = caption; p && p !== u; p = p.parent)
                      check(p.opacity === 1, "a progress report should not fade the caption")
                  fake.state = "checking"
              } },

            { what: "checking state disables both switches",
              until: () => main.updates.status === "checking",
              then: () => {
                  check(test.checkSwitchRef.enabled === false, "checkAutomaticallySwitch should be disabled while checking")
                  check(test.installSwitchRef.enabled === false, "installAutomaticallySwitch should be disabled while checking")

                  main.updates.prefs.checkAutomatically = true
                  fake.state = "idle"
              } },

            { what: "idle state shows Check for updates",
              until: () => {
                  const s = settings()
                  const btn = named("checkForUpdates")
                  return main.updates.status === "idle" && !!btn && btn.visible
                      && s.pages.updateStatus.contentOpacity === 1
              },
              then: () => {
                  test.checkButtonRef = named("checkForUpdates")
                  click(test.checkButtonRef, "checkForUpdates")
                  check(fake.checkNowCalls === 1, "expected 1 checkNow call, got " + fake.checkNowCalls)
                  const channel = named("updateChannel")
                  check(channel.value === "stable", "a stable build follows the stable releases, got " + channel.value)
                  check(fake.followed.length === 0, "nobody chose a channel yet")
                  reveal(channel)
                  channel.trigger.forceActiveFocus(Qt.TabFocusReason)
                  input.keyClick(Qt.Key_Space, Qt.NoModifier, -1)
              } },

            { what: "the channel list is open",
              until: () => named("updateChannel").open,
              then: () => {
                  input.keyClick(Qt.Key_Down, Qt.NoModifier, -1)
                  input.keyClick(Qt.Key_Return, Qt.NoModifier, -1)
              } },

            { what: "Nightly is saved and followed",
              until: () => main.updates.prefs.channel === "nightly",
              then: () => {
                  check(String(fake.followed) === "true", "expected followNightly(true), got: " + fake.followed)
                  check(named("updateChannel").value === "nightly", "the list shows Nightly")
                  main.updates.prefs.channel = "stable"
                  check(String(fake.followed) === "true,false", "expected followNightly(false), got: " + fake.followed)

                  // A nightly build with no choice follows the nightly builds, and it is older than
                  // the release that it leads to.
                  main.updates.version = "0.2.0-nightly.3"
                  check(!main.updates.nightly && main.updates.nightlyBuild, "Stable stays the choice in a nightly build")
                  main.updates.prefs.channel = ""
                  check(main.updates.nightly, "a nightly build follows the nightly builds")
                  check(main.updates.upToDateWith("0.2.0-nightly.3") && main.updates.upToDateWith("0.1.9"), "newer than older versions")
                  check(!main.updates.upToDateWith("0.2.0-nightly.4") && !main.updates.upToDateWith("0.2.0"), "older than newer versions")

                  // Back from a nightly build to an older stable release.
                  const prefs = main.updates.prefs
                  prefs.lastRunVersion = "0.2.0-nightly.3"
                  prefs.restartVersion = "0.1.9"
                  prefs.restartFrom = "0.2.0-nightly.3"
                  check(main.updates.installFailed, "the nightly build still runs: the install failed")
                  check(main.updates.startToast === "installFailed", "expected installFailed, got " + main.updates.startToast)
                  main.updates.version = "0.1.9"
                  check(!main.updates.installFailed && main.updates.startToast === "back", "expected back, got " + main.updates.startToast)
                  main.updates.startToastShown()
                  check(prefs.restartVersion === "" && prefs.restartFrom === "" && main.updates.startToast === "", "the toast shows once")
                  prefs.lastRunVersion = AppInfo.version
                  main.updates.version = Qt.binding(() => AppInfo.version)

                  fake.waitsForStable = true
                  const waiting = settings().pages.updateStatus.view
                  check(waiting.title === "Waiting for the next stable version" && waiting.slot === "check", "got: " + waiting.title)
                  fake.waitsForStable = false
                  // The version and its copy button are in Settings › About.
                  settings().pages.openSection(qsTr("About"))
              } },

            { what: "copyVersion is clickable and swaps to Copied",
              until: () => !!named("copyVersion") && named("copyVersion").visible && !settings().pages.stack.busy,
              then: () => {
                  const btn = named("copyVersion")
                  check(btn.text === "Copy version", "expected 'Copy version', got: " + btn.text)
                  click(btn, "copyVersion")
                  check(btn.text === "Copied", "expected 'Copied' after click, got: " + btn.text)

                  fake.kind = "source"
                  fake.state = "unsupported"
                  settings().pages.openSection(qsTr("General"))
              } },

            { what: "source/unsupported hides both switches and Check for updates",
              until: () => {
                  const s = settings()
                  return main.updates.status === "unsupported"
                      && s.pages.updateStatus.shown.slot === ""
                      && s.pages.updateStatus.contentOpacity === 1
              },
              then: () => {
                  check(!test.checkSwitchRef.visible && named("checkAutomaticallySwitch") === null,
                        "checkAutomaticallySwitch should not be visible for source build")
                  check(!test.installSwitchRef.visible && named("installAutomaticallySwitch") === null,
                        "installAutomaticallySwitch should not be visible for source build")
                  check(!test.checkButtonRef.visible && named("checkForUpdates") === null,
                        "checkForUpdates should not be visible for source build")
                  check(named("updateChannel") === null, "a source build has no version to choose")
                  fake.kind = "package"
                  check(named("updateChannel") === null, "a package install has no version to choose")

                  fake.kind = "selfUpdating"
                  fake.newVersion = "9.9.9"
                  fake.state = "ready"
                  main.closeSettings()
              } },

            { what: "ready state updates More Accessible.name and opens More menu",
              until: () => !main.settingsOpen && !!shell() && shell().visible
                  && moreButton().Accessible.name.includes("update ready") && portal.updateNotices.length > 1,
              then: () => {
                  check(portal.updateNotices.join(" ") === "Hyperbox 9.9.9 is available|Update now to download it.|Update now"
                        + " Hyperbox 9.9.9 is ready|Restart Hyperbox to use it.|Restart to update", "got: " + portal.updateNotices)
                  check(moreButton().Accessible.name.includes("update ready"),
                        "More Accessible.name expected 'update ready', got: " + moreButton().Accessible.name)
                  main.quitApp = () => { test.menuOpenAtQuit = !!test.shell()?.globalMenusOpen; test.quitAsked = true }
                  click(moreButton(), "workspaceMore (ready)")
              } },

            // Clicking "Restart to update" runs UpdateFlow.restart(); Main's quit path follows.
            { what: "More menu shows Restart to update and clicking it sets restartVersion",
              until: () => menuReady(named("moreUpdateItem")) && shell().globalMenusOpen,
              then: () => {
                  const item = named("moreUpdateItem")
                  check(item.text === "Restart to update", "expected 'Restart to update', got: " + item.text)
                  click(item, "moreUpdateItem (Restart to update)")
                  check(main.updates.prefs.restartVersion === "9.9.9",
                        "expected restartVersion '9.9.9', got: " + main.updates.prefs.restartVersion)
              } },
            // The quit waits for the menu's exit; then the update is prepared and the app
            // quits (an empty Outbox asks nothing). `quitApp` records the quit instead.
            { what: "after the menu closed, the update is prepared and the app quits",
              until: () => test.quitAsked,
              then: () => {
                  check(fake.prepareRestartCalls === 1, "expected 1 prepareRestart call, got " + fake.prepareRestartCalls)
                  check(!test.menuOpenAtQuit, "the More menu was still open at the quit")
              } },

        ]
    }
}
