// Markdown in a page row (a memory file, a held write's preview, an answer
// between workspaces): coalesced, memoized blocks laid out at their natural
// height so the List scrolls them. Parses and coalesced chunks are cached by
// text (`MarkdownDocumentCache`), so store frames don't re-parse unchanged files.

import SwiftUI

struct MemoryMarkdown: View {
    let text: String
    /// Distinguishes highlight caches of different rows.
    var cacheKey = "memory-md"

    /// The transcript's unless the surface sets its own (`MarkdownTone`).
    @Environment(\.markdownTone) private var tone

    var body: some View {
        let chunks = MarkdownDocumentCache.chunks(text)
        VStack(alignment: .leading, spacing: tone.blockGap) {
            ForEach(Array(chunks.enumerated()), id: \.offset) { ix, chunk in
                MarkdownChunkView(chunk: chunk, cacheKey: "\(cacheKey)/\(ix)")
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Emits coalesced, bounded markdown chunks as individual `List` `Section` rows
/// for long memory documents (`MEMORY.md`, memory files), preserving the active
/// `MarkdownTone` while virtualizing offscreen chunks via `UICollectionView`.
struct MemoryMarkdownListRows: View {
    let text: String
    var cacheKey = "memory-md"
    var verticalPadding: CGFloat = 6

    @Environment(\.markdownTone) private var tone

    var body: some View {
        BotMarkdownListRows(
            text: text,
            cacheKey: cacheKey,
            verticalPadding: verticalPadding,
            blockGap: tone.blockGap)
    }
}
