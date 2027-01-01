pragma Singleton
import QtQml

// Finds folders by typed words: each word starts a word in a part of the path, in the order of the
// path ("acme 2026" finds "Clients › Acme › 2026"). Capitals and accents do not count.
QtObject {
    // Letters that lose no mark in NFD but match their plain spelling, as in MarkedLabel.
    readonly property var plain: ({ "ß": "ss", "æ": "ae", "œ": "oe", "þ": "th", "ø": "o", "ł": "l", "đ": "d", "ð": "d", "ı": "i" })

    // `text` as the find compares it: { flat, at, end }. `at` holds the place in `text` of each
    // character of `flat`; null: the same place.
    function fold(text) {
        if (/^[ -~]*$/.test(text)) return { flat: text.toLowerCase(), at: null, end: text.length }
        const at = []
        let flat = "", place = 0
        for (const c of text) {
            for (const mark of c.toLowerCase().normalize("NFD")) {
                const code = mark.charCodeAt(0)
                if (code >= 0x300 && code <= 0x36f) continue
                const same = plain[mark] ?? mark
                for (let i = 0; i < same.length; ++i) at.push(place)
                flat += same
            }
            place += c.length
        }
        return { flat, at, end: text.length }
    }

    // The typed words. A person can also type the path: "Clients/Acme".
    function words(query) {
        return query.split(/[\s\/>›]+/).map(word => fold(word).flat).filter(word => word !== "")
    }

    // Between two words of a name.
    function breaks(code) {
        return code <= 0x2f || code >= 0x3a && code <= 0x40 || code >= 0x5b && code <= 0x60 || code >= 0x7b && code <= 0xa1
            || code === 0xab || code === 0xb7 || code === 0xbb || code === 0xbf
            || code >= 0x2000 && code <= 0x206f || code >= 0x3000 && code <= 0x303f
    }
    // Chinese, Japanese and Korean have no space between words: each character starts one.
    function alone(code) {
        return code >= 0x1100 && code <= 0x11ff || code >= 0x3040 && code <= 0x30ff || code >= 0x3400 && code <= 0x9fff
    }
    function starts(part, i) {
        if (i === 0) return true
        if (part.at && part.at[i] === part.at[i - 1]) return false
        const code = part.flat.charCodeAt(i)
        return breaks(part.flat.charCodeAt(i - 1)) || breaks(code) || alone(code)
    }
    // The last place of `word` in `part` that ends at `limit` or before it, or -1.
    function lastStart(part, word, limit) {
        let i = limit - word.length
        while (i >= 0) {
            i = part.flat.lastIndexOf(word, i)
            if (i < 0 || starts(part, i)) return i
            --i
        }
        return -1
    }
    // From a place in `flat` to the place in the text where the character at it starts.
    function placeOf(part, i) { return part.at ? part.at[i] ?? part.end : i }
    // The place in the text after the character before `i`, with its accents.
    function endOf(part, i) {
        if (!part.at) return i
        while (i < part.at.length && part.at[i] === part.at[i - 1]) ++i
        return placeOf(part, i)
    }

    // The match of `words` in `parts` (a path, each part from fold()), or null. `marks` is for
    // FolderPath; `own`: the last word is in the folder's own name.
    function match(parts, words) {
        const marks = parts.map(() => [])
        let p = parts.length - 1
        let limit = parts[p].flat.length
        let own = false
        for (let w = words.length - 1; w >= 0; --w) {
            let i = lastStart(parts[p], words[w], limit)
            while (i < 0) {
                if (--p < 0) return null
                i = lastStart(parts[p], words[w], parts[p].flat.length)
            }
            if (w === words.length - 1) own = p === parts.length - 1
            marks[p].unshift([placeOf(parts[p], i), endOf(parts[p], i + words[w].length)])
            limit = i
        }
        return { marks, own }
    }

    // The folders that match, the best first: the exact name, then the matches of the own name,
    // then the folders in `recent` (ids), then the order of `folders` ([{ id, parts }], `parts`
    // from fold()). [{ folder, marks, exact }]
    function find(folders, query, recent) {
        const typed = words(query)
        const exact = fold(query.trim()).flat
        const found = []
        folders.forEach((folder, order) => {
            const hit = match(folder.parts, typed)
            if (!hit) return
            const same = folder.parts[folder.parts.length - 1].flat.trim() === exact
            const used = recent.indexOf(folder.id)
            found.push({ folder, marks: hit.marks, exact: same, order,
                         rank: same ? 0 : hit.own ? 1 : 2, used: used < 0 ? recent.length : used })
        })
        return found.sort((a, b) => a.rank - b.rank || a.used - b.used || a.order - b.order)
    }
}
