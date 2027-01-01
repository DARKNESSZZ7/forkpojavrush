import QtQuick
import Hyperbox
import "../../../ui/tests/support"

// The bridge itself refuses a file that can run a program, for a caller that did not ask
// `runsCode` first. No file is at these paths, so a broken check cannot start one.
Item {
    id: test
    readonly property bool busy: driver.busy
    property var failures: []
    function check(ok, detail) { if (!ok) console.error("FAIL: " + detail) }
    AttachmentFiles {
        id: files
        onFailed: (message, part, reason, error) => test.failures = test.failures.concat([{ message, part, error }])
        onOpened: test.check(false, "a program was opened")
        onLaunchFailed: file => test.check(false, "a program went to the desktop: " + file)
    }
    StepDriver {
        id: driver
        steps: [
            { what: "the bridge is ready", until: () => true, then: () => {
                for (const name of ["invoice.pdf.lnk", "Invoice.HTA", "notes.command", "setup.exe"]) {
                    const url = files.localUrl("/hyperbox-no-such-folder/" + name)
                    test.check(files.launch(url, false) === false, "the default app is refused for " + name)
                    test.check(files.launch(url, true) === false, "the app chooser is refused for " + name)
                }
                files.open(7, "2", "invoice.pdf.lnk")
            } },
            { what: "open says why", until: () => test.failures.length > 0, then: () => {
                const f = test.failures[0]
                test.check(f.message === 7 && f.part === "2", "the failure names the file")
                test.check(f.error === "Hyperbox does not open files that can run programs.", "the reason: " + f.error)
            } }
        ]
    }
}
