import Foundation

// agy round 5 item 3 (owner, 2026-12-12): a run that errored before its first
// turn began does not re-dispatch the steers it took in (runtimes.md §16.1);
// the host hands their text back on the chat's session notice (`draft`), and
// each client puts it into that chat's composer once, keyed by the notice's
// `at`. The twin of proto notice.rs `returned_steers_notice` / `restore_draft`;
// both run protocol/vectors/returned-steers-v1.json
// (crates/proto/tests/returned_steers_vectors.rs, ReturnedSteersTests).
enum ReturnedSteers {
    /// `returned_steers_notice`'s text and draft for `steers`; nil when no
    /// steer has text (no notice).
    static func notice(_ steers: [String]) -> (text: String, draft: String)? {
        let texts = steers.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
        guard !texts.isEmpty else { return nil }
        let text =
            texts.count == 1
            ? "Not sent: your message is back in the composer."
            : "Not sent: your \(texts.count) messages are back in the composer."
        return (text, texts.joined(separator: "\n\n"))
    }

    /// `restore_draft`: the draft into an empty composer; the composer
    /// unchanged when it already holds the draft; else what is there, a blank
    /// line, then the draft (nothing typed is replaced).
    static func restore(existing: String, draft: String) -> String {
        let draft = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        if draft.isEmpty || existing.contains(draft) { return existing }
        if existing.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return draft }
        return trimmedEnd(existing) + "\n\n" + draft
    }

    /// Rust's `trim_end`: trailing whitespace and newlines off.
    private static func trimmedEnd(_ text: String) -> String {
        var scalars = Substring(text)
        while let last = scalars.last, last.isWhitespace || last.isNewline { scalars = scalars.dropLast() }
        return String(scalars)
    }
}
