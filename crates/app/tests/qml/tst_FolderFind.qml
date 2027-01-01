import QtQuick
import Hyperbox

// Run by crates/app/tests/qml.rs. What the move picker and the search suggestions find: each typed
// word starts a word in a part of the path, in the order of the path, and `marks` says where.
Item {
    id: test
    width: 100
    height: 100

    function check(ok, what) { if (!ok) console.error("FAIL: " + what) }
    // The paths ("A/B") in the order of the find.
    function found(paths, query, recent = []) {
        const folders = paths.map((path, id) => ({ id, path, parts: path.split("/").map(FolderFind.fold) }))
        return FolderFind.find(folders, query, recent).map(hit => hit.folder.path)
    }
    function finds(path, query, marks) {
        const names = Array.isArray(path) ? path : path.split("/")
        const hit = FolderFind.match(names.map(FolderFind.fold), FolderFind.words(query))
        const got = hit ? names.map((name, i) => hit.marks[i].map(m => name.slice(m[0], m[1]))) : null
        check(JSON.stringify(got) === JSON.stringify(marks), query + " in " + names.join(" / ") + ": " + JSON.stringify(got))
    }
    function order(paths, query, expected, recent = []) {
        const got = found(paths, query, recent)
        check(JSON.stringify(got) === JSON.stringify(expected), query + ": " + JSON.stringify(got))
    }

    Component.onCompleted: {
        finds("Clients/Acme/2026", "acme 2026", [[], ["Acme"], ["2026"]])
        finds("Clients/Acme/2026", "CL ac 20", [["Cl"], ["Ac"], ["20"]])
        finds("Clients/Acme/2026", "clients/acme", [["Clients"], ["Acme"], []])
        finds("Clients/Acme/2026", "2026 acme", null)
        finds("Clients/Acme/2026", "cme", null)
        finds("Clients/Acme/2026", "acme acme", null)
        finds("Work/Work", "work", [[], ["Work"]])
        finds("Q1 Q2 reports/x", "q1 rep", [["Q1", "rep"], []])
        finds("Tax-2026/x", "2026", [["2026"], []])
        // Accents and capitals do not count, and a mark has the whole letter.
        finds("Éclairs/x", "ecl", [["Écl"], []])
        finds("Éclairs/x", "e", [["É"], []])
        finds("Ecole", "É", [["E"]])
        finds("Straße", "strasse", [["Straße"]])
        finds("Straße", "stras", [["Straß"]])
        finds("Łódź", "lodz", [["Łódź"]])
        finds("مشاريع/٢٠٢٦", "مشا", [["مشا"], []])
        finds("会議資料", "資料", [["資料"]])
        finds("🎉 Party", "🎉", [["🎉"]])
        finds("🎉 Party", "par", [["Par"]])
        // The server gives the names: they are text, and a name can hold the signs of a path.
        finds(["R/D", "a > b"], "r/d", [["R", "D"], []])
        finds(["<b>Bold</b>"], "bold", [["Bold"]])
        finds(["A & B %1"], "& b %1", [["&", "B", "%1"]])
        finds(["   "], "a", null)
        check(FolderFind.words(" / › ").length === 0, "signs of a path alone are no words")

        // The exact name, then the own name, then the folders used last, then the order of the panel.
        order(["2026/Tax", "Old/2026 plans", "Home/2026", "Work/2026", "Folder 2", "Folder 10"], "2026",
              ["Home/2026", "Work/2026", "Old/2026 plans", "2026/Tax"])
        order(["Folder 2", "Folder 10", "Folder 1"], "folder 1", ["Folder 1", "Folder 10"])
        order(["Folder 2", "Folder 10"], "folder", ["Folder 2", "Folder 10"])
        order(["A/Notes a", "B/Notes b", "C/Notes c"], "notes", ["C/Notes c", "A/Notes a", "B/Notes b"], [2, 0])
        order(["Acme", "Acme/Bills", "Other"], "acme", ["Acme", "Acme/Bills"])
    }
}
