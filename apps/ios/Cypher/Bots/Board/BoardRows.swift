// The rows the board's overview and its list pages share, so an item reads
// the same wherever it is listed (items.rs, needs.rs `need_row`, work.rs
// `running_row` / `settled_row`): its state as a small mark in a leading
// gutter, the title, one muted line and a quiet trailing note; agent-written text as
// markdown; and the one way a page runs an action and says why it failed.

import SwiftUI

/// A list row's leading gutter: the mark's width and the gap after it.
enum BoardRowMetrics {
    static let mark: CGFloat = 18
    static let markGap: CGFloat = 10
    /// Where a row's text starts.
    static let textInset = mark + markGap
}

/// A list row: a mark in the leading gutter, the title, a muted sub-line,
/// and a trailing note. `extra` sits under the sub-line.
struct BoardRow<Mark: View, Extra: View>: View {
    @Environment(\.dynamicTypeSize) private var typeSize
    @ScaledMetric(relativeTo: .body) private var markLift: CGFloat = 5.5
    let title: String
    var sub: String?
    var subColor: Color = Theme.textMuted
    var trailing: String?
    var trailingColor: Color = Theme.textFaint
    var titleLines = 1
    @ViewBuilder var mark: Mark
    @ViewBuilder var extra: Extra

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: BoardRowMetrics.markGap) {
            mark
                .frame(width: BoardRowMetrics.mark)
                .alignmentGuide(.firstTextBaseline) { [markLift] in $0[VerticalAlignment.center] + markLift }
            VStack(alignment: .leading, spacing: 3) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(title)
                        .font(Theme.sans(16, weight: .medium, relativeTo: .body))
                        .foregroundStyle(Theme.text)
                        .lineLimit(typeSize.isAccessibilitySize ? titleLines + 1 : titleLines)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if let trailing {
                        Text(trailing)
                            .font(Theme.sans(13, relativeTo: .subheadline))
                            .foregroundStyle(trailingColor)
                            .monospacedDigit()
                            .fixedSize()
                    }
                }
                if let sub, !sub.isEmpty {
                    Text(sub)
                        .font(Theme.sans(13, relativeTo: .subheadline))
                        .foregroundStyle(subColor)
                        .lineLimit(typeSize.isAccessibilitySize ? 3 : 1)
                }
                extra
            }
        }
        .padding(.vertical, 2)
    }
}

extension BoardRow where Extra == EmptyView {
    init(
        title: String, sub: String? = nil, subColor: Color = Theme.textMuted, trailing: String? = nil,
        trailingColor: Color = Theme.textFaint, titleLines: Int = 1, @ViewBuilder mark: () -> Mark
    ) {
        self.init(
            title: title, sub: sub, subColor: subColor, trailing: trailing, trailingColor: trailingColor,
            titleLines: titleLines, mark: mark, extra: { EmptyView() })
    }
}

/// A Needs you item's glyph: a permission request's card header icon in
/// neutral ink (by the shared tone rule, needs.rs `NeedItem::ink`), every
/// other item's symbol in the board's amber.
struct NeedGlyph: View {
    let row: BoardNeedRow

    var body: some View {
        if let tone = row.tone {
            LineIconView(tone.icon, size: 15, color: Theme.textMuted)
                .accessibilityHidden(true)
                .accessibilityIdentifier("need-glyph-\(tone.rawValue)")
        } else {
            BoardGlyph(symbol: row.symbol, color: Theme.warning)
        }
    }
}

/// A row's glyph mark.
struct BoardGlyph: View {
    let symbol: String
    var color: Color = Theme.textMuted

    var body: some View {
        Image(systemName: symbol)
            .font(.system(size: 14, weight: .medium))
            .foregroundStyle(color)
            .accessibilityHidden(true)
    }
}

/// A work item's mark: its progress ring while it is under way (the steps
/// done, the comet going round; amber and still when a step waits on the
/// owner, empty while an approved plan waits to start), then how it ended
/// (items.rs `work_mark`).
struct WorkMark: View {
    let work: BotWork

    var body: some View {
        if let ring = work.ring {
            let (done, total) = work.isDelegate ? (0, 0) : work.progress
            ProgressRing(state: ring, done: done, total: total)
        } else {
            BoardGlyph(symbol: work.phaseSymbol, color: work.phase.tone.color)
        }
    }
}

/// A step's state mark (items.rs `step_mark`).
struct StepMark: View {
    let state: StepState

    var body: some View {
        Group {
            switch state {
            case .pending:
                Circle().strokeBorder(Theme.textFaint.opacity(0.8), lineWidth: 1).frame(width: 10, height: 10)
            case .running:
                MiniSpinner(cellSize: 2.0).foregroundStyle(Theme.statusWorking)
            case .asking:
                BoardGlyph(symbol: "questionmark.circle", color: Theme.warning)
            case .done:
                BoardGlyph(symbol: "checkmark", color: Theme.success)
            case .failed:
                BoardGlyph(symbol: "xmark.circle", color: Theme.danger)
            case .skipped:
                Capsule().fill(Theme.textFaint).frame(width: 9, height: 1.5)
            }
        }
        .frame(width: 18, height: 18)
        .accessibilityElement()
        .accessibilityLabel(state.status.text)
    }
}

// MARK: - Item rows

/// A Needs you row: semantic glyph, what it is, what it needs, quiet source-
/// topic title (when topic-scoped), and when.
struct NeedRowView: View {
    let row: BoardNeedRow
    /// Two where the row's decisions take the end of its line.
    var titleLines = 1
    /// The time at the sub-line's start rather than after the title: where
    /// the decisions stand beside the row and the title needs the room.
    var timeInSub = false

    var body: some View {
        let ago = row.at.map { BotTime.ago($0) }
        let sub = timeInSub ? [ago ?? "", row.sub].filter { !$0.isEmpty }.joined(separator: " · ") : row.sub
        BoardRow(title: row.title, sub: sub, trailing: timeInSub ? nil : ago, titleLines: titleLines) {
            NeedGlyph(row: row)
        } extra: {
            if row.topicContext.topicTitle?.isEmpty == false {
                TopicSourceTag(context: row.topicContext, fontSize: 12)
                    .padding(.top, 1)
            }
        }
    }
}

/// A running item: its progress ring, its title, the step it is on, and
/// the time it has run.
struct WorkRunningRow: View {
    let work: BotWork
    var now: Int64 = nowMs()

    var body: some View {
        BoardRow(
            title: singleLine(work.title),
            sub: work.phase == .stopping ? "Stopping…" : work.currentStepLine,
            trailing: BotTime.span(now - (work.startedAt ?? work.createdAt))
        ) {
            WorkMark(work: work)
        }
    }
}

/// A waiting or ended item: its mark, title, one line, and when.
struct WorkSettledRow: View {
    let work: BotWork
    var now: Int64 = nowMs()

    var body: some View {
        BoardRow(
            title: singleLine(work.title),
            sub: work.state == .proposed ? work.phaseLine(now: now) : work.resultLine(now: now),
            subColor: work.phase == .awaiting ? Theme.warning : Theme.textMuted,
            trailing: BotTime.ago(work.endedAt ?? work.createdAt, now: now)
        ) {
            WorkMark(work: work)
        }
    }
}

/// A work item's row, running or not.
struct WorkRow: View {
    let work: BotWork

    var body: some View {
        if work.state == .running {
            WorkRunningRow(work: work)
        } else {
            WorkSettledRow(work: work)
        }
    }
}

// MARK: - Markdown

/// Agent-written markdown (a request, a summary, a step note, a result) in
/// the transcript's blocks, at a page's reading size. Coalesces consecutive
/// prose blocks into one memoized `SelectableTranscriptText` per contiguous run.
struct BotMarkdown: View {
    let text: String
    var cacheKey = "bot-md"

    var body: some View {
        let chunks = MarkdownDocumentCache.chunks(text)
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(chunks.enumerated()), id: \.offset) { ix, chunk in
                MarkdownChunkView(chunk: chunk, cacheKey: "\(cacheKey)/\(ix)", blockGap: 8)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Emits coalesced, bounded markdown chunks as individual rows inside a SwiftUI
/// `List` `Section` so long documents (`WorkItemPage` results/briefs,
/// `BotPostPage`, `RoutinePage` summaries) virtualize via `UICollectionView`
/// instead of constructing dozens of eager offscreen `UITextView`s on frame 0.
struct BotMarkdownListRows: View {
    let text: String
    var cacheKey = "bot-md"
    var verticalPadding: CGFloat = 4
    var blockGap: CGFloat = 8
    var maxProseBlocks = 6
    var maxProseCharacters = 1_400

    var body: some View {
        let chunks = MarkdownDocumentCache.chunks(
            text,
            maxProseBlocks: maxProseBlocks,
            maxProseCharacters: maxProseCharacters)
        if chunks.count <= 1, let only = chunks.first {
            MarkdownChunkView(chunk: only, cacheKey: "\(cacheKey)/0", blockGap: blockGap)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.vertical, verticalPadding)
        } else {
            ForEach(Array(chunks.enumerated()), id: \.offset) { ix, chunk in
                let isFirst = ix == 0
                let isLast = ix == chunks.count - 1
                MarkdownChunkView(chunk: chunk, cacheKey: "\(cacheKey)/\(ix)", blockGap: blockGap)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.top, isFirst ? verticalPadding : 0)
                    .padding(.bottom, isLast ? verticalPadding : 0)
                    .listRowInsets(.top, isFirst ? nil : blockGap / 2)
                    .listRowInsets(.bottom, isLast ? nil : blockGap / 2)
                    .listRowSeparator(.hidden)
            }
        }
    }
}

// MARK: - Actions

/// Runs a page's actions one at a time and keeps why the last one failed.
@MainActor
@Observable
final class BotActionRunner {
    /// An action is on its way.
    var busy = false
    var error: String?

    func run(_ action: @escaping @MainActor () async throws -> Void) {
        guard !busy else { return }
        busy = true
        Task {
            defer { busy = false }
            do {
                try await action()
            } catch {
                self.error = (error as? BotActionError)?.message ?? error.localizedDescription
            }
        }
    }

    /// Run an optimistic action concurrently without blocking on `busy` so rapid
    /// sequential actions (e.g. archiving multiple topics) are never dropped,
    /// while still surfacing errors through the standard alert.
    func runConcurrent(_ action: @escaping @MainActor () async throws -> Void) {
        Task {
            do {
                try await action()
            } catch {
                self.error = (error as? BotActionError)?.message ?? error.localizedDescription
            }
        }
    }
}

extension View {
    /// The runner's failure as an alert.
    func botActionAlert(_ runner: BotActionRunner) -> some View {
        alert(
            "Couldn't do that",
            isPresented: Binding(get: { runner.error != nil }, set: { if !$0 { runner.error = nil } })
        ) {
            Button("OK", role: .cancel) {}
        } message: {
            Text(runner.error ?? "")
        }
    }
}
