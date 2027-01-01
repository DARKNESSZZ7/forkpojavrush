import QtQuick
import Hyperbox.Ui
import "support"

// Parts of the reader that hold names stay inside it in a narrow column: the thread header's
// folders without room go behind "+N", and a draft line's long recipient gives way, so its trash
// button stays in the line.
Item {
    id: test
    readonly property bool busy: driver.busy
    width: 600
    height: 400

    Column {
        width: 320
        spacing: 12
        ThreadHeader {
            id: header
            width: parent.width
            subject: "Quarterly planning"
            account: "Work"
            address: "someone.with.a.long.address@example.com"
            canAdd: true
            folders: ["Inbox", "Clients", "North region", "Invoices 2026"].map((name, i) => ({ id: i, path: [name], name, role: "", removal: "offered" }))
        }
        ReplyDraftLine {
            id: line
            width: parent.width
            to: ["Alexandria Konstantinopoulou-Whitfield", "Bartholomew Featherstonehaugh"]
            text: "Thanks, I will read it today."
        }
    }

    function check(ok, message) { if (!ok) console.error("FAIL: " + message) }
    function all(item, match, acc) {
        acc = acc || []
        if (match(item)) acc.push(item)
        for (const child of item.children) all(child, match, acc)
        return acc
    }

    StepDriver {
        id: driver
        steps: [
            { what: "laid out", then: () => {
                  const chips = test.all(header, i => i.objectName === "folderChip" && i.visible)
                  const more = test.all(header, i => i.objectName === "moreFolders")[0]
                  const add = test.all(header, i => i.objectName === "addFolder")[0]
                  test.check(chips.length >= 1 && chips.length < 4, "only the folders with room show, got " + chips.length)
                  test.check(more.visible && more.text.startsWith(String(4 - chips.length)), "the button counts the others: " + more.text)
                  for (const item of chips.concat(more, add)) {
                      const right = item.mapToItem(header, item.width, 0).x
                      test.check(item.width >= 20, `${item.objectName} is ${item.width} px wide`)
                      test.check(right <= header.width + 0.5, `${item.objectName} ends inside the header: ${right} > ${header.width}`)
                      test.check(item.mapToItem(header.chips, 0, 0).y < 1, `${item.objectName} is on the one line`)
                  }
                  const trash = test.all(line, i => i instanceof IconButton && i.visible)[0]
                  const end = trash.mapToItem(line, trash.width, 0).x
                  test.check(end <= line.width - line.rightPadding + 0.5, `the trash button stays in the line: ${end} > ${line.width}`)
              } },
        ]
    }
}
