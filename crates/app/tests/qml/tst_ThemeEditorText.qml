import QtQuick
import Hyperbox
import Hyperbox.Ui
import "../../../ui/tests/support"

// Run by crates/app/tests/qml.rs. The theme editor at the text sizes Default and Larger, and with a
// theme that has a long name: every text and control stays inside the editor, so the values at the right
// of the sliders can be read.
Item {
    id: test
    readonly property bool busy: driver.busy
    readonly property int timeout: 30000
    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    Main { id: main; width: 1280; height: 760 }

    readonly property var stage: main.contentItem.children[0]
    readonly property var shell: stage.children.find(c => c.item && c.item.compose)?.item ?? null
    readonly property var editor: stage.children.find(c => c.dockWidth !== undefined)?.item ?? null

    function isText(item) { return item.text !== undefined && item.contentWidth !== undefined }
    // The texts and controls of the editor that show.
    function parts(item = editor, out = []) {
        if (!item.visible) return out
        if (isText(item) && item.text !== "" || item.clicked !== undefined || item.valueText !== undefined) out.push(item)
        for (const child of item.children) parts(child, out)
        return out
    }
    function inside(what) {
        const all = parts()
        check(all.length > 15, `the editor shows its parts ${what}: ${all.length}`)
        for (const item of all) {
            const right = item.mapToItem(editor, 0, 0).x + (isText(item) ? Math.min(item.width, item.contentWidth) : item.width)
            // A row can fill the editor; a text keeps some room at its right.
            check(right <= editor.width - (isText(item) ? 9 : 0), `“${item.label || item.text || item.Accessible.name}” ends inside the editor ${what}: ${Math.round(right)} of ${editor.width}`)
            if (isText(item) && item.wrapMode !== undefined)
                check(item.elide !== Text.ElideNone || item.contentWidth <= item.width + 1, `“${item.text}” has the room it needs ${what}`)
        }
    }
    readonly property var themes: stage.children.find(c => c.preview !== undefined).themes
    function start(name) { main.editTheme(Object.assign({}, themes.entry("hyperbox"), { name }), true) }

    StepDriver {
        id: driver
        windows: [main]
        timeout: 8000
        steps: [
            { what: "the inbox loads", until: () => test.shell !== null && main.visible, then: () => {
                Theme.motionScale = 0
                test.start("Hyperbox")
            } },
            { what: "the editor shows", until: () => !!editor?.madeVersion && editor.width > 0, then: () => {
                // Tint hue shows too.
                editor.edit(s => { s.sameHue = false })
            } },
            { what: "the text has the default size", until: () => Theme.textScale === 1 && driver.waited > 100, then: () => {
                inside("at the default size")
                Theme.textScale = 1.125
            } },
            { what: "the text is larger", until: () => driver.waited > 500, then: () => {
                inside("at the size Larger")
                // A color below AAA: the footer has more to say.
                editor.edit((s, d) => { d.dark.tokens["fg-subtle"] = d.light.tokens["fg-subtle"] = "oklch(0.6 0.02 150)" })
            } },
            { what: "a color is below AAA", until: () => editor.failVersions.length > 0 && driver.waited > 100, then: () => {
                inside("with a color below AAA")
                editor.singleColors = true
            } },
            { what: "the single colors", until: () => editor.singleColors && driver.waited > 100, then: () => {
                inside("in Single colors")
                editor.singleColors = false
                test.start("A theme with a name that is longer than the panel is wide, so")
            } },
            { what: "a theme with a long name", until: () => !editor.dirty && editor.entry.name.startsWith("A theme") && driver.waited > 100, then: () => {
                inside("with a long name")
            } },
        ]
    }
}
