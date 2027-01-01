// env: HYPERBOX_LANG=es
import QtQuick

// Run by crates/app/tests/qml.rs. The pack that HYPERBOX_LANG names is there before the first QML:
// a text it translates shows in Spanish, a text it does not have stays English, and dates and
// numbers follow it.
Item {
    function same(shown, wanted) {
        if (shown !== wanted) console.error(`FAIL: "${shown}" is not "${wanted}"`)
    }

    Component.onCompleted: {
        same(qsTranslate("MailStatus", "Offline"), "Sin conexión")
        same(qsTranslate("MailStatus", "A text that no pack has"), "A text that no pack has")
        same(Qt.locale().name.split("_")[0], "es")
        Qt.quit()
    }
}
