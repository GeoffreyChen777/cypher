// The detail a live plan's chip shows next to its label (`Tasks`, the tool
// catalogue's, protocol/vectors/tool-display-v1.json), read from
// protocol/vectors/todo-chip-v1.json (the app's copy is TodoChip+Data.swift;
// cypher-proto `todo_chip_text` reads the same file for the desktop).

import Foundation

enum TodoChip {
    private struct Form: Decodable {
        /// Counts that must equal the given number (`done`, `total`, `remaining`).
        let when: [String: Int]
        let text: String
    }

    private struct Table: Decodable {
        let forms: [Form]
    }

    private static let forms: [Form] =
        (try? JSONDecoder().decode(Table.self, from: Data(TodoChipData.json.utf8)).forms) ?? []

    /// The chip detail for a list with `done` of `total` items done: the
    /// table's first form whose `when` holds.
    static func text(done: Int, total: Int) -> String {
        let counts = ["done": done, "total": total, "remaining": total - done]
        guard let form = forms.first(where: { $0.when.allSatisfy { counts[$0.key] == $0.value } }) else {
            return ""
        }
        return counts.reduce(form.text) { text, count in
            text.replacingOccurrences(of: "{\(count.key)}", with: String(count.value))
        }
    }

    /// The chip detail for a doc `todo` call's `items` (each a map with a
    /// `done` flag).
    static func text(items: Any?) -> String {
        let list = items as? [AnyHashable] ?? []
        let done = list.filter { (($0 as? [String: AnyHashable])?["done"] as? Bool) == true }.count
        return text(done: done, total: list.count)
    }
}
