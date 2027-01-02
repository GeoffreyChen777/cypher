// Transcript row model — a port of crates/ui/src/transcript/rows.rs
// rows_for_entry. One row = one markdown top-level block / tool group / chip,
// never one message: streamed tokens re-render one row, and SwiftUI's lazy
// stack only re-measures what changed.
//
// Stable ids: markdown rows are "{entryId}#{partId}.{blockIx}", tool groups
// "{entryId}#g{groupIx}", chips "{entryId}#{partId}". Live and completed parts
// split identically, so the live→complete handoff never changes row identity.

import Foundation

/// One question and the user's answer to it, shown on a resolved `.inputChip`.
struct InputAnswerPair: Hashable {
    var question: String
    var answer: String
}

enum RowKind {
    /// `recovery`: sent again by the host after a failed turn, with
    /// supplementary context: captioned above the bubble. `comments`: the
    /// comments the prompt carried, drawn over the bubble (rows.rs
    /// `RowKind::User`); a comments-only prompt has no bubble text.
    case user(
        text: String, isSteer: Bool = false, recovery: ContextRecovery? = nil,
        comments: [MessageComment] = [])
    /// Consecutive prose blocks of one part (paragraphs, headings, plain
    /// lists) as one selectable text, so a selection can cross them.
    case prose(blocks: [MDBlock], streaming: Bool)
    /// A block with a view of its own: a code block, table, quote or rule.
    case markdown(block: MDBlock, streaming: Bool)
    case toolGroup(tools: [ToolItem], autoOpen: Bool)
    /// The toggle over a run of work that mixed tool calls with thinking —
    /// one row instead of alternating "Thought" and "Ran N commands" rows
    /// (transcript.rs `Activity`). The `rows` that follow are the run in
    /// order (its tool groups, its thoughts and their blocks, all `nested`);
    /// they are dropped while it is closed. Open by default only while the
    /// run is the streaming tail, like a tool group.
    case activity(rows: Int, summary: String, items: [ToolSummaryItem], autoOpen: Bool)
    /// Stands in for the start of an open work run that the tool call cap
    /// folds away ("Show 6 earlier tool calls and 3 thoughts"), or, once the
    /// reader revealed it (`tools == 0`), folds it back. `run` is the id of
    /// the run's `activity` row (transcript.rs `RunOverflow`; see
    /// `capWorkRuns`).
    case runOverflow(run: String, tools: Int, thoughts: Int)
    /// `permission`: a permission prompt with no call to file it under (one
    /// from an older Runtime): a Permission row, not a Question.
    case inputChip(
        header: String, resolved: Bool, permission: Bool = false, answers: [InputAnswerPair] = [])
    case errorChip(message: String)
    /// The toggle over an append-mode translation's original answer. The
    /// `rows` that follow it — the original's blocks and the separator rule —
    /// are dropped while it is closed, the default (transcript.rs
    /// `TranslationOriginal`; see `foldClosedToggles`).
    case translationOriginal(rows: Int)
    /// The toggle over a reasoning part: "Thinking…" while it streams,
    /// "Thought" once settled. The `rows` that follow — the thought's blocks,
    /// `muted` — are dropped while it is closed, the default (transcript.rs
    /// `Thought`). In a work run it is a chip labelled with `preview`, the
    /// thought's first line.
    case thought(rows: Int, live: Bool, preview: String)
    /// The files a settled round changed, closing the round's last answer:
    /// a card listing them, each opening the round's diff at that file
    /// (transcript.rs `TurnChanges`).
    case turnChanges(TurnChanges)
    /// The quiet rule that closes a turn the owner stopped ("Stopped",
    /// round 6 N5; `TurnEndMark`, rows.rs's `#stopped` work rule).
    case endMark(label: String)
    /// A workspace's `propose_plan` call: the plan card, drawn from the
    /// plan's record (transcript/bot_plan.rs). `resolved`: the call ended,
    /// so a missing record is gone rather than still being written.
    case botPlan(callId: String, resolved: Bool)
    /// A workspace's `delegate_work` call: the single-session delegated work
    /// card, drawn from its `BotWork` record (transcript/bot_plan.rs).
    case botDelegate(callId: String, title: String, project: String, resolved: Bool)
    /// A workspace's `save_routine` call that went through: a compact card
    /// naming the routine, which opens it on the board (transcript.rs
    /// `BotRoutine`), by the name and id its answer gives.
    case botRoutine(name: String, routineId: String)
    /// A `memory` call whose write was held for the owner: Save / Don't
    /// save, then the decision (transcript/memory_card.rs).
    case memoryWrite(callId: String)
    /// A result notice in a workspace chat (transcript.rs `BotPost`): a
    /// routine's run or a plan that ended, as one compact card naming it
    /// and how it went. Its text is not drawn here: the card opens it on
    /// the board. `entryId` is the post's entry, which its details open by.
    case botPost(entryId: String, from: BotPost)
}

/// What an append-mode translation puts between the agent's answer and its
/// translation (quote_origin.rs `APPEND_SEPARATOR`).
let translationAppendSeparator = "\n\n---\n\n"

struct ToolItem: Hashable {
    /// The tool part's id — Pi's call id, which carries the nesting.
    var id: String
    var call: RenderToolCall
    var isError: Bool
    var resolved: Bool
    /// Nesting under the call that made this one: 0 for a call the model
    /// made, 1 for a call a Pi codemode script made from inside its run
    /// (deeper if that call made calls of its own). See `nestToolCalls`.
    var depth = 0
    /// How permission control treated the call: the badge on its row. From
    /// the extension's record, or for a call it keeps none of (an MCP tool)
    /// from the answered prompt that gated it (rows.rs `tool_item`).
    var permission: ToolPermission?
    /// The same command ran in the sandbox first and was blocked; that
    /// attempt is folded into this row.
    var blockedFirst = false

    /// Permission control held the call back (the sandbox blocked it, or it
    /// was refused): it did not fail on its own (render.rs `held`).
    var held: Bool {
        ToolSummary.row(permission?.outcome)?.held ?? false
    }

    /// Compact live progress text shown on the right of a collapsed in-flight
    /// `wait` chip (cleared once the tool resolves).
    var liveProgress: String? {
        resolved ? nil : call.waitLiveProgress
    }

    var status: ToolStatus {
        if held { return .held }
        if isError { return .failed }
        if !resolved { return .running }
        return call.launchedInBackground ? .started : .completed
    }
}

/// The tool call cap (chips.rs `hidden_tool_count`, chat_style.rs
/// `DEFAULT_TOOL_CALL_LIMIT`): an open tool group shows its LAST `limit`
/// calls, the ones the agent just ran, with the earlier ones behind one "Show
/// N earlier tool calls" row. A long run then takes a bounded slice of the
/// transcript instead of pushing the answer off the screen. A work run caps
/// its calls as a whole (`TranscriptRowBuilder.capWorkRuns`).
enum ToolCallCap {
    /// The desktop's default; there it is a setting, here it is fixed.
    static let limit = 5

    /// How many leading calls fold away. The cap is strict (one call over it
    /// folds too), `limit == 0` keeps every call, and a group the reader
    /// revealed hides nothing.
    static func hidden(total: Int, limit: Int = limit, revealed: Bool) -> Int {
        revealed || limit <= 0 ? 0 : max(0, total - limit)
    }

    /// Whether a group of `total` calls is over the cap. It then draws the
    /// row that folds calls away, and keeps it once revealed (as "Show
    /// fewer"), so the same place puts them back.
    static func overflows(total: Int, limit: Int = limit) -> Bool {
        hidden(total: total, limit: limit, revealed: false) > 0
    }

    /// What a tool group's row draws of its `total` calls: the leading
    /// chips it leaves out, and whether it draws the row that shows them or
    /// folds them back. A group caps itself (`revealed`: the reader unfolded
    /// it); in a work run the run's cap decides (`row.skip`) and the run
    /// draws the row.
    static func fold(of row: TranscriptRow, total: Int, revealed: Bool) -> (hidden: Int, overflows: Bool) {
        if row.nested { return (min(row.skip, total), false) }
        return (hidden(total: total, revealed: revealed), overflows(total: total))
    }

    /// The row's label: what it folds away, or for a revealed group or run
    /// (`tools == 0`) that it folds it back (fold.rs `run_overflow_label`).
    static func label(tools: Int, thoughts: Int = 0) -> String {
        let plural = { (n: Int) in n == 1 ? "" : "s" }
        if tools == 0 { return "Show fewer tool calls" }
        let calls = "Show \(tools) earlier tool call\(plural(tools))"
        return thoughts == 0 ? calls : "\(calls) and \(thoughts) thought\(plural(thoughts))"
    }
}

/// transcript.rs `ToolStatus`: where a tool call is in its lifecycle, shown
/// as the chip's status icon. A failed call reads as failed even if it never
/// resolved. `held`: permission control held it back — a muted cross.
enum ToolStatus: Equatable {
    /// `started`: returned after launching work that runs on (a
    /// background subagent; render.rs `ToolStatus::Started`).
    case running, completed, failed, held, started
}

/// rows.rs `PermissionFold`: how an entry's permission prompts and sandbox
/// retries fold into its tool rows. An answered prompt files under the call
/// it gated instead of a row of its own, and a command the sandbox blocked
/// folds into the run of the same command that followed (outside the
/// sandbox, or refused).
struct PermissionFold {
    /// Answered prompts filed under a call of this entry (request ids).
    var filed: Set<String> = []
    /// Calls an answered prompt gated (part ids), for a call the extension
    /// keeps no record of.
    var prompted: Set<String> = []
    /// Blocked attempts folded into a later run (part ids): no row.
    var folded: Set<String> = []
    /// Later runs (part ids) a blocked attempt folded into.
    var retries: Set<String> = []

    init(_ entry: MessageEntry) {
        var toolIds = Set<String>()
        for part in entry.parts {
            if case .tool(let id, _, _, _) = part { toolIds.insert(id) }
        }
        for part in entry.parts {
            if case .input(_, let requestId, let questions, true, _) = part,
                let callId = questions.first?.permission?.toolCallId,
                toolIds.contains(callId)
            {
                filed.insert(requestId)
                prompted.insert(callId)
            }
        }
        func command(_ part: MessagePart) -> (id: String, command: String, outcome: ToolPermission.Outcome)? {
            guard case .tool(let id, let call, _, true) = part, call.tag == "exec",
                let command = call.string("command"), let permission = call.permission
            else { return nil }
            return (id, command, permission.outcome)
        }
        for (ix, part) in entry.parts.enumerated() {
            guard let blocked = command(part), blocked.outcome == .blocked else { continue }
            let retry = entry.parts[(ix + 1)...].lazy.compactMap(command).first {
                $0.command == blocked.command && ($0.outcome == .outside || $0.outcome == .denied)
            }
            if let retry {
                folded.insert(blocked.id)
                retries.insert(retry.id)
            }
        }
    }

    /// The call's badge: its record, or for a call a prompt gated that has
    /// none, whether it ran.
    func permission(id: String, call: RenderToolCall, isError: Bool, resolved: Bool) -> ToolPermission? {
        if let permission = call.permission { return permission }
        guard prompted.contains(id), resolved else { return nil }
        return ToolPermission(outcome: isError ? .denied : .allowed)
    }
}

/// Whether a question is a permission prompt rather than one the agent asks:
/// it says so, or (from a Runtime that does not) it offers "Deny and stop".
func isPermissionPrompt(_ questions: [UserInputQuestion]) -> Bool {
    guard let question = questions.first else { return false }
    return question.permission != nil || question.options.contains(PermissionRequest.stopOption)
}

struct TranscriptRow: Identifiable {
    var id: String
    /// Content fingerprint — SwiftUI diff key; a changed version re-renders
    /// exactly one row.
    var version: UInt64
    var turnStart: Bool
    var kind: RowKind
    var entryId: String
    /// Epoch-ms for the message strip UNDER this row (date, answering model,
    /// fork / restart / copy): set on the LAST row of a settled entry — user
    /// rows always, replies once they stop streaming (transcript.rs).
    var timestamp: Int64?
    /// The model(s) that wrote the answer, shown after the date. Travels
    /// with `timestamp`; only on settled replies whose host recorded it.
    var answered: AnsweredLabel?
    /// The entry has text the strip's copy button can put on the clipboard.
    var copyable = false
    /// "{entryId}#{partId}" for markdown rows, nil otherwise — two adjacent
    /// rows sharing it are blocks of the same part (the tighter gap).
    var partKey: String?
    /// Leading gap, resolved at build time. It depends on the PREVIOUS row, so
    /// deriving it in the view body forced an `enumerated()` copy of the whole
    /// row array on every frame; now the body just reads it.
    var topGap: CGFloat = 0
    /// The owning entry's role — what a selection's actions may do with it
    /// (fork before a prompt / after a reply; never a system row).
    var role: MessageRole = .assistant
    /// The owning entry is complete (a prompt the host has, a finished
    /// reply) — only those anchor a fork or a restart.
    var settled = false
    /// A block of the model's thinking: painted in the muted tone.
    var muted = false
    /// Part of a work run (`activity`): a tool group shows only its chips, a
    /// thought is a chip, and a thought's blocks sit indented under it.
    var nested = false
    /// Leading chips of a tool group that its work run's cap folds away
    /// (`capWorkRuns`); 0 outside a run, where the group caps itself.
    var skip = 0
}

/// rows.rs `AnsweredLabel`: what a settled answer's strip says about the
/// model(s) that wrote it.
struct AnsweredLabel: Equatable {
    /// The answering models' display names (else ids, round 7 A12), in the
    /// order they first answered.
    var text: String
    /// Set when a model answered that wasn't the one requested: the strip
    /// shows the label in the warning tone and this explains it.
    var substituted: String?

    /// nil when the entry records no model (another harness, or written
    /// before models were recorded).
    init?(_ models: [AnsweredModel]) {
        var served: [String] = []
        var swaps: [String] = []
        for answered in models {
            if !served.contains(answered.shown) { served.append(answered.shown) }
            if answered.substituted, let requested = answered.requested {
                let swap = "Requested \(requested), answered by \(answered.shown)"
                if !swaps.contains(swap) { swaps.append(swap) }
            }
        }
        guard !served.isEmpty else { return nil }
        text = served.joined(separator: ", ")
        substituted = swaps.isEmpty ? nil : swaps.joined(separator: "\n")
    }
}

/// rows.rs `message_copy_text`: what a message's copy button puts on the
/// clipboard. Markdown stays intact; tool payloads and question internals
/// aren't prose. A prompt copies as its bubble reads — no attachment
/// transport lines, mentions as their `@name` chips.
enum MessageCopy {
    static func text(_ entry: MessageEntry) -> String? {
        let entry = NoticeText.withoutReplyNotices(entry)
        let joined = entry.parts.compactMap { part -> String? in
            switch part {
            case .text(_, let text, _), .post(_, let text, _): return text
            case .error(_, let message) where entry.role != .user: return message
            default: return nil
            }
        }
        .filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
        .joined(separator: "\n\n")
        let text =
            entry.role == .user
            ? Mentions.project(parseUserMessageImages(joined).text).display
            : joined
        return text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : text
    }
}

/// A settled part's parse, keyed by content so a completed block is parsed
/// once rather than on every rebuild.
struct CompletedParse {
    var source: String
    var blocks: [TopBlock]
}

enum TranscriptRowBuilder {
    /// Split entries into rows. `parsers` caches one incremental parser per
    /// "{entryId}#{partId}" so the streaming tail re-parses O(delta + tail);
    /// `completed` memoizes settled parts so they parse exactly once.
    /// `memoryCards`: the `memory` calls (tool part ids) a held write was
    /// made by, drawn as cards rather than chips; `planCalls`: the
    /// `propose_plan` calls a plan was written for.
    static func rows(
        entries: [MessageEntry],
        pendingSends: [PendingSend],
        parsers: inout [String: IncrementalMarkdownParser],
        completed: inout [String: CompletedParse],
        memoryCards: Set<String> = [],
        planCalls: Set<String> = []
    ) -> [TranscriptRow] {
        var rows: [TranscriptRow] = []
        var live = Set<String>()
        for entry in entries {
            let first = rows.count
            rowsForEntry(
                entry, into: &rows, parsers: &parsers,
                completed: &completed, live: &live, memoryCards: memoryCards, planCalls: planCalls)
            let settled = entry.role == .user || entry.status != .streaming
            for ix in first..<rows.count {
                rows[ix].role = entry.role
                rows[ix].settled = settled
            }
        }
        // Optimistic echo: pending sends share their client-minted id, so the
        // host's real entry replaces them without a flicker.
        let ids = Set(entries.map(\.id))
        for pending in pendingSends where !ids.contains(pending.messageId) {
            rows.append(
                TranscriptRow(
                    id: pending.messageId,
                    version: userVersion(pending.text, isSteer: pending.isSteer, comments: pending.comments) | 1,
                    turnStart: true,
                    kind: .user(text: pending.text, isSteer: pending.isSteer, comments: pending.comments),
                    entryId: pending.messageId,
                    timestamp: nil,
                    partKey: nil,
                    role: .user))
        }
        // Drop memos for parts that no longer exist. The count guard keeps the
        // common (append-only) rebuild from copying the dict every token.
        if completed.count > live.count {
            completed = completed.filter { live.contains($0.key) }
        }
        for ix in rows.indices {
            rows[ix].topGap = gap(
                for: rows[ix],
                previous: ix > 0 ? rows[ix - 1] : nil,
                isFirst: ix == 0)
        }
        return rows
    }

    /// The leading gap of a transcript's first row.
    static let firstGap = TranscriptView.gapTurn + 10

    private static func gap(
        for row: TranscriptRow,
        previous: TranscriptRow?,
        isFirst: Bool
    ) -> CGFloat {
        if isFirst { return firstGap }
        // Separate exchanges without pulling a user's prompt away from its
        // reply. Pending sends follow this same path as confirmed messages.
        if case .user(_, let isSteer, _, _) = row.kind {
            return isSteer ? TranscriptView.gapTurn : TranscriptView.gapExchange
        }
        if row.turnStart { return TranscriptView.gapTurn }
        if row.nested { return nestedGap(for: row, previous: previous) }
        // Same part ⇒ these are sibling markdown blocks, not a new turn.
        if let key = row.partKey, key == previous?.partKey { return MD.blockGap }
        return TranscriptView.gapBlock
    }

    /// transcript.rs `nested_gap`: chips in a work run stack like a tool
    /// group's (their cards carry their own margins), a thought's text sits
    /// just under its chip, and the chip after it gets some air.
    private static func nestedGap(for row: TranscriptRow, previous: TranscriptRow?) -> CGFloat {
        guard let previous else { return 0 }
        if case .activity = previous.kind { return 2 }
        let isBlock = { (r: TranscriptRow) in r.partKey != nil }
        if isBlock(row) {
            return row.partKey == previous.partKey ? MD.blockGap : 2
        }
        return isBlock(previous) ? 6 : 0
    }

    /// How the engine answers a `propose_plan` call it accepted (`The plan
    /// "<title>" (work <id>) is waiting for your owner's approval…`, since
    /// the tool shipped). Older builds answered a refusal as an ordinary
    /// result (not flagged an error), so their transcripts tell a refused
    /// call by its answer: anything else (bot_plan.rs `PLAN_MADE_PREFIX`).
    static let planMadePrefix = "The plan \""

    /// How the engine answers a `delegate_work` call it accepted (`Delegated work
    /// "<title>" (work <id>) in <project> is …`; bot_plan.rs `DELEGATE_MADE_PREFIX`).
    static let delegateMadePrefix = "Delegated work \""

    /// Whether a `propose_plan` call is drawn as a plan card: one with a
    /// plan record, else one that did not fail. A refused call stays an
    /// ordinary chip: flagged an error, or (from builds before that)
    /// answered with anything but `planMadePrefix`. A twin of bot_plan.rs
    /// `is_plan_call`.
    static func isPlanCard(
        callId: String, isError: Bool, resolved: Bool, output: String?, planCalls: Set<String>
    ) -> Bool {
        if planCalls.contains(callId) { return true }
        let made = !resolved || (output.map { $0.drop(while: \.isWhitespace).hasPrefix(planMadePrefix) } ?? false)
        return !isError && made
    }

    /// Whether a `delegate_work` call is drawn as an inline delegated Work card:
    /// one with a `BotWork` record, else one that did not fail. A refused
    /// `delegate_work` call stays an ordinary failed chip (bot_plan.rs
    /// `is_delegate_call`).
    static func isDelegateCard(
        callId: String, isError: Bool, resolved: Bool, output: String?, planCalls: Set<String>
    ) -> Bool {
        if planCalls.contains(callId) { return true }
        let made = !resolved || (output.map { $0.drop(while: \.isWhitespace).hasPrefix(delegateMadePrefix) } ?? false)
        return !isError && made
    }

    private static func rowsForEntry(
        _ entry: MessageEntry,
        into rows: inout [TranscriptRow],
        parsers: inout [String: IncrementalMarkdownParser],
        completed: inout [String: CompletedParse],
        live: inout Set<String>,
        memoryCards: Set<String>,
        planCalls: Set<String>
    ) {
        let streaming = entry.status == .streaming

        if entry.role == .user {
            // The turn a host starts to tell the workspace's agent a job
            // ended: the notice's card stands before it, so its own message
            // draws nothing.
            guard !entry.id.hasPrefix(BotPost.eventPrefix) else { return }
            // One bubble row per user message.
            let text = entry.parts.compactMap { part -> String? in
                if case .text(_, let t, _) = part { return t }
                return nil
            }.joined(separator: "\n")
            // A comments-only prompt still shows its comments (render.rs
            // `render_user_row`: the bubble is what an empty text drops).
            guard !text.isEmpty || !entry.comments.isEmpty else { return }
            var row = TranscriptRow(
                id: entry.id,
                version: userVersion(
                    text, isSteer: entry.isSteer, recovery: entry.recovery, comments: entry.comments),
                turnStart: true,
                kind: .user(
                    text: text, isSteer: entry.isSteer, recovery: entry.recovery, comments: entry.comments),
                entryId: entry.id, timestamp: entry.createdAt,
                partKey: nil)
            row.copyable = !parseUserMessageImages(text).text
                .trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            rows.append(row)
            return
        }

        // Notices an older harness streamed into the reply text (an
        // extension's rate-limit warning): never the reply's.
        let entry = NoticeText.withoutReplyNotices(entry)
        let entryStart = rows.count
        let fold = PermissionFold(entry)
        var first = true
        var pendingTools: [ToolItem] = []
        var groupIx = 0
        let lastPartIx = entry.parts.indices.last
        // The open work run: where its rows start and the part that opened
        // it (the activity row's id). Tool calls and thoughts extend it;
        // anything the reader sees between them closes it.
        var run: (start: Int, firstPart: String)?

        func openRun(_ partId: String) {
            if run == nil { run = (rows.count, partId) }
        }

        /// transcript.rs `fold_work_run`: a run that mixed tool calls with
        /// thinking folds behind one activity row. A run of only tools is one
        /// group already and a lone thought its own toggle.
        func closeRun(autoOpen: Bool) {
            guard let open = run else { return }
            run = nil
            let start = open.start
            var thoughts = 0
            var tools: [ToolItem] = []
            for row in rows[start...] {
                switch row.kind {
                case .thought: thoughts += 1
                case .toolGroup(let group, _): tools += group
                default: break
                }
            }
            guard thoughts > 0, !tools.isEmpty else { return }
            for ix in start..<rows.count {
                rows[ix].nested = true
                // A thought that gains its first tool call redraws as a chip.
                rows[ix].version ^= 1 << 61
            }
            let bundle = toolGroupSummaryBundle(tools, thoughts: thoughts)
            let summary = bundle.summary
            let items = bundle.items
            let count = rows.count - start
            var versionHash = fnv1a(summary) ^ UInt64(count)
            for item in items {
                for iconId in item.icons {
                    versionHash = ((versionHash << 7) | (versionHash >> 57)) ^ fnv1a(iconId)
                }
                versionHash =
                    ((versionHash << 5) | (versionHash >> 59)) ^ UInt64(max(0, item.count))
            }
            let activity = TranscriptRow(
                id: "\(entry.id)#\(open.firstPart).activity",
                version: (versionHash << 1) | (autoOpen ? 1 : 0),
                turnStart: rows[start].turnStart,
                kind: .activity(rows: count, summary: summary, items: items, autoOpen: autoOpen),
                entryId: entry.id, timestamp: nil, partKey: nil)
            rows[start].turnStart = false
            rows.insert(activity, at: start)
        }

        func flushTools(lastIx: Int?) {
            guard !pendingTools.isEmpty else { return }
            let autoOpen = streaming && lastIx == lastPartIx
            let id = "\(entry.id)#g\(groupIx)"
            let tools = nestToolCalls(pendingTools)
            var version = toolFingerprint(tools)
            if autoOpen { version ^= 1 }
            rows.append(
                TranscriptRow(
                    id: id, version: version, turnStart: first,
                    kind: .toolGroup(tools: tools, autoOpen: autoOpen),
                    entryId: entry.id, timestamp: nil, partKey: nil))
            first = false
            pendingTools = []
            groupIx += 1
        }

        /// One row per prose run / other block of a part, named by its first
        /// block so a run keeps its id as blocks join it.
        func appendBlockRows(
            key: String, blocks: [TopBlock], runs: [Range<Int>],
            liveTail: Bool, muted: Bool
        ) {
            for run in runs {
                let live = liveTail && run.upperBound == blocks.count
                let kind: RowKind
                let version: UInt64
                if TranscriptTextStyle.isProse(blocks[run.lowerBound].block) {
                    var hash: UInt64 = 0xcbf2_9ce4_8422_2325
                    for top in blocks[run] { hash = (hash ^ top.fingerprint) &* 0x100_0000_01b3 }
                    version = (hash << 1) | (live ? 1 : 0)
                    kind = .prose(blocks: blocks[run].map(\.block), streaming: live)
                } else {
                    version = (blocks[run.lowerBound].fingerprint << 1) | (live ? 1 : 0)
                    kind = .markdown(block: blocks[run.lowerBound].block, streaming: live)
                }
                rows.append(
                    TranscriptRow(
                        id: "\(key).\(run.lowerBound)", version: version, turnStart: first,
                        kind: kind,
                        entryId: entry.id,
                        timestamp: nil,
                        partKey: key,
                        muted: muted))
                first = false
            }
        }

        /// A card of its own between the entry's other rows: it ends the
        /// tool group and the work run before it.
        func appendCard(id: String, version: UInt64, kind: RowKind, before ix: Int) {
            flushTools(lastIx: ix - 1)
            closeRun(autoOpen: false)
            rows.append(
                TranscriptRow(
                    id: id, version: version, turnStart: first, kind: kind,
                    entryId: entry.id, timestamp: nil, partKey: nil))
            first = false
        }

        for (ix, part) in entry.parts.enumerated() {
            // A result notice is one compact card (its text is read from
            // the card's details); a source this app doesn't know is plain
            // text.
            // A topic's opening post draws nothing: the divider above the
            // topic stands in for it (docs/design/workspace-segments.md §8.2).
            if case .post(_, _, .topic) = part {
                if ix == lastPartIx { flushTools(lastIx: ix) }
                continue
            }
            if case .post(let partId, _, let from) = part, from != .unknown {
                appendCard(
                    id: "\(entry.id)#\(partId).from", version: UInt64(truncatingIfNeeded: from.hashValue) << 1,
                    kind: .botPost(entryId: entry.id, from: from), before: ix)
                continue
            }
            switch part.transcriptShape {
            case .tool(let partId, let call, let isError, let resolved):
                // A blocked attempt folded into its retry renders nothing and
                // splits nothing.
                if fold.folded.contains(partId) {
                    if ix == lastPartIx { flushTools(lastIx: ix) }
                    continue
                }
                // Retired workspace decision tools render nothing and split
                // nothing so historical chats show zero decision chips or
                // activity mentions while parsing stays lossless.
                if call.botToolKind == .recordDecision || call.botToolKind == .listDecisions {
                    if ix == lastPartIx { flushTools(lastIx: ix) }
                    continue
                }
                // A workspace's plan and a held memory write are cards. A
                // refused plan call stays a chip.
                if let kind = call.botToolKind {
                    if kind == .proposePlan,
                        isPlanCard(
                            callId: partId, isError: isError, resolved: resolved,
                            output: call.string(SavedRoutine.outputField), planCalls: planCalls)
                    {
                        appendCard(
                            id: "\(entry.id)#\(partId)", version: fnv1a(partId) | (resolved ? 1 : 0),
                            kind: .botPlan(callId: partId, resolved: resolved), before: ix)
                        continue
                    }
                    if kind == .delegateWork,
                        isDelegateCard(
                            callId: partId, isError: isError, resolved: resolved,
                            output: call.string(SavedRoutine.outputField), planCalls: planCalls)
                    {
                        let title = (call.inputString("title") ?? call.string("title") ?? "")
                            .trimmingCharacters(in: .whitespacesAndNewlines)
                        let project = (call.inputString("project") ?? call.string("project") ?? "")
                            .trimmingCharacters(in: .whitespacesAndNewlines)
                        appendCard(
                            id: "\(entry.id)#\(partId)",
                            version: fnv1a("\(partId)\u{0}\(title)\u{0}\(project)") | (resolved ? 1 : 0),
                            kind: .botDelegate(callId: partId, title: title, project: project, resolved: resolved),
                            before: ix)
                        continue
                    }
                    // A routine it saved, named by the call's answer (a
                    // refused or unreadable one stays a chip).
                    if kind == .saveRoutine, !isError, resolved,
                        let saved = SavedRoutine(output: call.string(SavedRoutine.outputField))
                    {
                        appendCard(
                            id: "\(entry.id)#\(partId)", version: fnv1a(saved.id + saved.name),
                            kind: .botRoutine(name: saved.name, routineId: saved.id), before: ix)
                        continue
                    }
                    if kind.isMemory, memoryCards.contains(partId) {
                        appendCard(
                            id: "\(entry.id)#\(partId)", version: fnv1a(partId),
                            kind: .memoryWrite(callId: partId), before: ix)
                        continue
                    }
                }
                // A plan or delegate call that stays a chip was refused, flagged or
                // not (an older build's refusal reads as one too; rows.rs `tool_item`).
                let failed = isError || call.botToolKind == .proposePlan || call.botToolKind == .delegateWork
                // Nothing is appended until the group flushes, so the run's
                // rows start here.
                openRun(partId)
                var itemCall = call
                if !streaming, itemCall.isWaitTool {
                    itemCall.progress = nil
                }
                pendingTools.append(
                    ToolItem(
                        id: partId, call: itemCall, isError: failed, resolved: resolved,
                        permission: fold.permission(id: partId, call: call, isError: isError, resolved: resolved),
                        blockedFirst: fold.retries.contains(partId)))
                if ix == lastPartIx { flushTools(lastIx: ix) }

            case .text(let partId, let text, let agentText):
                // An empty text part renders nothing, so it splits nothing.
                guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { continue }
                flushTools(lastIx: ix - 1)
                closeRun(autoOpen: false)
                let key = "\(entry.id)#\(partId)"
                live.insert(key)
                let isLiveTail = streaming && ix == lastPartIx
                let blocks = parse(
                    text: text, key: key, streaming: isLiveTail,
                    parsers: &parsers, completed: &completed)
                let runs = proseRuns(blocks, liveTail: isLiveTail)
                // Block rows keep their ids either way, so the toggle only
                // ever hides or shows rows. The rule closing the original is
                // never prose, so no run straddles the fold.
                if let agentText,
                    let folded = appendedOriginalBlocks(text: text, agent: agentText, blocks: blocks)
                {
                    let hidden = runs.filter { $0.lowerBound < folded }.count
                    rows.append(
                        TranscriptRow(
                            id: "\(key).original", version: UInt64(hidden) << 1,
                            turnStart: first,
                            kind: .translationOriginal(rows: hidden),
                            entryId: entry.id, timestamp: nil, partKey: nil))
                    first = false
                }
                appendBlockRows(
                    key: key, blocks: blocks, runs: runs,
                    liveTail: isLiveTail, muted: false)

            case .reasoning(let partId, let text):
                guard !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { continue }
                flushTools(lastIx: ix - 1)
                openRun(partId)
                let key = "\(entry.id)#\(partId)"
                live.insert(key)
                // Still thinking: the reasoning is the live tail.
                let isLiveTail = streaming && ix == lastPartIx
                let blocks = parse(
                    text: text, key: key, streaming: isLiveTail,
                    parsers: &parsers, completed: &completed)
                let runs = proseRuns(blocks, liveTail: isLiveTail)
                let preview = thoughtPreview(text)
                rows.append(
                    TranscriptRow(
                        id: "\(key).thought",
                        version: (UInt64(runs.count) << 1 | (isLiveTail ? 1 : 0))
                            ^ fnv1a(preview) << 8,
                        turnStart: first,
                        kind: .thought(rows: runs.count, live: isLiveTail, preview: preview),
                        entryId: entry.id, timestamp: nil, partKey: nil))
                first = false
                appendBlockRows(
                    key: key, blocks: blocks, runs: runs,
                    liveTail: isLiveTail, muted: true)

            case .input(let partId, let requestId, let questions, let resolved, let answers):
                // An answered prompt filed under its call: no row, no split.
                if fold.filed.contains(requestId) {
                    if ix == lastPartIx { flushTools(lastIx: ix) }
                    continue
                }
                flushTools(lastIx: ix - 1)
                closeRun(autoOpen: false)
                let permission = isPermissionPrompt(questions)
                let header =
                    permission
                    ? questions.first.map { PermissionRequest.question(of: $0) } ?? "Permission request"
                    : questions.first.map { QuestionPresentation($0).header } ?? "Question"
                let pairs = inputAnswerPairs(questions: questions, answers: answers)
                var version = (fnv1a(header) << 2) | (permission ? 2 : 0) | (resolved ? 1 : 0)
                for pair in pairs {
                    version = (version << 7 | version >> 57) ^ fnv1a(pair.question) ^ fnv1a(pair.answer)
                }
                rows.append(
                    TranscriptRow(
                        id: "\(entry.id)#\(partId)",
                        version: version,
                        turnStart: first,
                        kind: .inputChip(header: header, resolved: resolved, permission: permission, answers: pairs),
                        entryId: entry.id, timestamp: nil, partKey: nil))
                first = false

            case .error(let partId, let message):
                flushTools(lastIx: ix - 1)
                closeRun(autoOpen: false)
                rows.append(
                    TranscriptRow(
                        id: "\(entry.id)#\(partId)", version: fnv1a(message),
                        turnStart: first,
                        kind: .errorChip(message: message),
                        entryId: entry.id, timestamp: nil, partKey: nil))
                first = false

            case .post:
                break  // `transcriptShape` draws a post as its text
            }
        }
        flushTools(lastIx: lastPartIx)
        // Still the tail of a streaming reply: open, like a live tool group.
        closeRun(autoOpen: streaming)

        // A turn the owner stopped ends with a quiet "Stopped" rule, on every
        // runtime (round 6 N5). A segment with an error part already says
        // why it ended.
        if entry.role == .assistant, let mark = TurnEndMark.mark(status: entry.status, parts: entry.parts) {
            rows.append(
                TranscriptRow(
                    id: "\(entry.id)#stopped", version: fnv1a(mark), turnStart: first,
                    kind: .endMark(label: mark), entryId: entry.id, timestamp: nil, partKey: nil))
            first = false
        }

        // The round's changed files close its last answer; the strip rides
        // under them.
        if !streaming, let changes = entry.turnChanges {
            rows.append(
                TranscriptRow(
                    id: "\(entry.id)#changes",
                    version: fnv1a("\(changes.base)\(changes.head)\(changes.fileCount)\(changes.files.count)"),
                    turnStart: first, kind: .turnChanges(changes),
                    entryId: entry.id, timestamp: nil, partKey: nil))
            first = false
        }

        // The message strip under the entry's LAST row, whatever it is, once
        // the turn has settled ("no timestamp mid-stream"). The version bits
        // keep the diff key honest for rows whose own version wouldn't change
        // when streaming flips off (chips).
        guard !streaming, rows.count > entryStart else { return }
        let last = rows.count - 1
        rows[last].timestamp = stripTime(entry)
        rows[last].version ^= 1 << 62
        rows[last].copyable = entry.parts.contains { part in
            switch part {
            case .text(_, let text, _), .error(_, let text), .post(_, let text, _):
                return !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            default: return false
            }
        }
        if entry.role == .assistant, let label = AnsweredLabel(entry.models) {
            rows[last].answered = label
            rows[last].version ^= fnv1a(label.text + (label.substituted ?? ""))
        }
    }

    /// rows.rs `strip_time`: the time the strip under an entry shows — the
    /// entry's own, except under a result notice, whose card shows when its
    /// job ended rather than when the host got to writing it
    /// (`BotPost.shownAt`). Only the label moves: the entry keeps its
    /// `createdAt` and its place in the transcript.
    static func stripTime(_ entry: MessageEntry) -> Int64 {
        for part in entry.parts {
            if case .post(_, _, let from) = part { return from.shownAt(entryAt: entry.createdAt) }
        }
        return entry.createdAt
    }

    /// transcript.rs `thought_preview`: a thought's label in a work run — its
    /// first line, without the heading or emphasis markers models often
    /// title a thought with ("**Planning**").
    static func thoughtPreview(_ text: String) -> String {
        let line =
            text.split(whereSeparator: \.isNewline)
            .lazy
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { !$0.isEmpty } ?? ""
        var title = Substring(line.drop { $0 == "#" }.drop { $0 == " " })
        for marker in ["**", "__", "*", "_"]
        where title.count > marker.count * 2 && title.hasPrefix(marker) && title.hasSuffix(marker) {
            title = title.dropFirst(marker.count).dropLast(marker.count)
            break
        }
        return title.split(whereSeparator: \.isWhitespace).joined(separator: " ")
    }

    /// transcript.rs `appended_original_blocks`: how many top-level blocks of
    /// an append-mode translation belong to the folded original — its own
    /// blocks plus the separator rule. nil unless `text` is `agent`, the
    /// separator and a translation that has begun; until then (and whenever
    /// the rendering doesn't parse as expected, e.g. an original ending
    /// inside an open code fence) the text shows whole.
    static func appendedOriginalBlocks(text: String, agent: String, blocks: [TopBlock]) -> Int? {
        let rest = text.utf8.dropFirst(agent.utf8.count)
        guard text.utf8.starts(with: agent.utf8),
            rest.starts(with: translationAppendSeparator.utf8)
        else { return nil }
        // Blocks carry source lines, not offsets: the original ends on line
        // `agentLines`, so the first block past it must be the rule.
        let agentLines = agent.utf8.reduce(1) { $1 == UInt8(ascii: "\n") ? $0 + 1 : $0 }
        guard let rule = blocks.firstIndex(where: { $0.startLine > agentLines }),
            rule > 0, rule + 1 < blocks.count,
            case .rule = blocks[rule].block
        else { return nil }
        return rule + 1
    }

    /// transcript.rs `toggle_span`: the rows a toggle covers and whether it
    /// starts open, if `kind` is one. A translation's original and a thought
    /// start closed, a work run only while it streams.
    static func toggleSpan(_ kind: RowKind) -> (rows: Int, openByDefault: Bool)? {
        switch kind {
        case .translationOriginal(let rows), .thought(let rows, _, _): return (rows, false)
        case .activity(let rows, _, _, let autoOpen): return (rows, autoOpen)
        default: return nil
        }
    }

    /// Whether the toggle `row` is open: the reader's tap (`pins`, by row
    /// id) wins, else the toggle's default.
    static func isOpen(_ row: TranscriptRow, pins: [String: Bool]) -> Bool {
        guard let span = toggleSpan(row.kind) else { return false }
        return pins[row.id] ?? span.openByDefault
    }

    /// transcript.rs `fold_closed_toggles`: drop the rows each CLOSED toggle
    /// covers. `pins` holds the toggles the reader tapped; every other
    /// toggle keeps its default. The row after a fold re-takes its gap from
    /// the toggle it now follows, and a folded row's timestamp (a reply that
    /// ended while thinking) moves onto its toggle.
    static func foldClosedToggles(_ rows: [TranscriptRow], pins: [String: Bool]) -> [TranscriptRow] {
        guard rows.contains(where: { toggleSpan($0.kind) != nil }) else { return rows }
        var folded: [TranscriptRow] = []
        folded.reserveCapacity(rows.count)
        var hide = 0
        var regap = false
        for var row in rows {
            if hide > 0 {
                hide -= 1
                if let stamp = row.timestamp, let toggle = folded.indices.last {
                    folded[toggle].timestamp = stamp
                    folded[toggle].answered = row.answered
                    folded[toggle].copyable = row.copyable
                    folded[toggle].version ^= 1 << 62
                    if let label = row.answered {
                        folded[toggle].version ^= fnv1a(label.text + (label.substituted ?? ""))
                    }
                }
                continue
            }
            if regap {
                row.topGap = gap(for: row, previous: folded.last, isFirst: folded.isEmpty)
                regap = false
            }
            folded.append(row)
            if let span = toggleSpan(row.kind), !isOpen(row, pins: pins) {
                hide = span.rows
                regap = span.rows > 0
            }
        }
        return folded
    }

    /// fold.rs `cap_work_runs`: cap each open work run the way a tool group
    /// caps its chips. The run keeps its LAST `limit` tool calls
    /// (`ToolCallCap.hidden`), and everything before them, earlier calls and
    /// thoughts alike, folds behind one `runOverflow` row. The cut lands
    /// right after the last hidden call, so the thinking that led into the
    /// first kept one stays; a cut inside a tool group hides that group's
    /// leading chips (`skip`). `revealed` holds the runs the reader
    /// unfolded, by `activity` row id: they show whole, under a row that
    /// folds them back.
    ///
    /// Runs after `foldClosedToggles`: a closed run has no rows left to cap.
    static func capWorkRuns(
        _ rows: [TranscriptRow], limit: Int = ToolCallCap.limit, revealed: Set<String>
    ) -> [TranscriptRow] {
        let isRun = { (row: TranscriptRow) in
            if case .activity = row.kind { return true }
            return false
        }
        guard limit > 0, rows.contains(where: isRun) else { return rows }
        var rows = rows
        var ix = 0
        while ix < rows.count {
            guard isRun(rows[ix]) else {
                ix += 1
                continue
            }
            let run = rows[ix].id
            let start = ix + 1
            var end = start
            var total = 0
            while end < rows.count, rows[end].nested {
                if case .toolGroup(let tools, _) = rows[end].kind { total += tools.count }
                end += 1
            }
            guard ToolCallCap.overflows(total: total, limit: limit) else {
                ix = end
                continue
            }
            let hidden = ToolCallCap.hidden(total: total, limit: limit, revealed: revealed.contains(run))
            // `rows[start..<cut]` fold away whole; `skip` chips of `rows[cut]` too.
            var cut = start
            var left = hidden
            var skip = 0
            var thoughts = 0
            walk: while left > 0 {
                switch rows[cut].kind {
                case .toolGroup(let tools, _) where tools.count > left:
                    skip = left
                    break walk
                case .toolGroup(let tools, _):
                    left -= tools.count
                case .thought:
                    thoughts += 1
                default:
                    break
                }
                cut += 1
            }
            if skip > 0 {
                rows[cut].skip = skip
                rows[cut].version ^= UInt64(skip) << 48
            }
            var overflow = TranscriptRow(
                id: "\(run).overflow",
                version: UInt64(hidden) << 32 | UInt64(thoughts),
                turnStart: false,
                kind: .runOverflow(run: run, tools: hidden, thoughts: thoughts),
                entryId: rows[ix].entryId, timestamp: nil, partKey: nil,
                role: rows[ix].role, settled: rows[ix].settled, nested: true)
            overflow.topGap = gap(for: overflow, previous: rows[ix], isFirst: false)
            rows.replaceSubrange(start..<cut, with: [overflow])
            // The row the fold now stands before takes its gap from it.
            let next = start + 1
            if next < rows.count {
                rows[next].topGap = gap(for: rows[next], previous: overflow, isFirst: false)
            }
            ix = end - (cut - start) + 1
        }
        return rows
    }

    /// A part's blocks in rows: each run of consecutive prose blocks
    /// (`TranscriptTextStyle.isProse`) together, every other block alone.
    /// While the part streams, its last block keeps a row of its own: only
    /// that block re-lays out per frame as text arrives, and it joins the
    /// run above it once the reply settles.
    static func proseRuns(_ blocks: [TopBlock], liveTail: Bool) -> [Range<Int>] {
        var runs: [Range<Int>] = []
        let mergeable = liveTail ? blocks.count - 1 : blocks.count
        var start = 0
        while start < blocks.count {
            var end = start + 1
            if start < mergeable, TranscriptTextStyle.isProse(blocks[start].block) {
                while end < mergeable, TranscriptTextStyle.isProse(blocks[end].block) { end += 1 }
            }
            runs.append(start..<end)
            start = end
        }
        return runs
    }

    private static func userVersion(
        _ text: String, isSteer: Bool, recovery: ContextRecovery? = nil, comments: [MessageComment] = []
    ) -> UInt64 {
        // rows.rs `user_row`: a record is fixed when the entry is written;
        // keyed anyway so a malformed one dropping out still re-renders.
        let recoveryKey = recovery.map { fnv1a($0.context) ^ (UInt64($0.attempt) << 7) } ?? 0
        // Comments are fixed at send too, but the echo and the host's entry
        // must agree on them; uncommented prompts keep the plain key.
        let commentsKey =
            comments.isEmpty
            ? 0 : fnv1a(comments.map { "\(fnv1a($0.quote)):\(fnv1a($0.comment))" }.joined(separator: ";"))
        return fnv1a(text) ^ recoveryKey ^ commentsKey ^ (isSteer ? UInt64(1) << 63 : 0)
    }

    private static func parse(
        text: String, key: String, streaming: Bool,
        parsers: inout [String: IncrementalMarkdownParser],
        completed: inout [String: CompletedParse]
    ) -> [TopBlock] {
        if streaming {
            let parser = parsers[key] ?? IncrementalMarkdownParser()
            parser.setText(text)
            parsers[key] = parser
            return parser.blocks
        }
        // Completed. Drop the live parser either way, then serve from the memo:
        // rows are rebuilt on every doc update, and re-parsing every settled
        // part each time made a rebuild O(whole transcript) — the dominant cost
        // of opening a long cached session, and paid again per streamed token.
        let handoff = parsers.removeValue(forKey: key)
        if let hit = completed[key], hit.source == text {
            return hit.blocks
        }
        // Adopt the live parser's tree on the live→complete flip, else parse.
        let blocks =
            handoff?.source == text
            ? (handoff?.blocks ?? MarkdownParser.parse(text))
            : MarkdownParser.parse(text)
        completed[key] = CompletedParse(source: text, blocks: blocks)
        return blocks
    }

    private static func toolFingerprint(_ tools: [ToolItem]) -> UInt64 {
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        for tool in tools {
            for byte in tool.call.tag.utf8 {
                hash ^= UInt64(byte)
                hash = hash &* 0x100_0000_01b3
            }
            hash ^=
                UInt64(tool.call.fields.count) &+ (tool.isError ? 2 : 0) &+ (tool.resolved ? 4 : 0)
                &+ (tool.blockedFirst ? 8 : 0)
            hash = hash &* 0x100_0000_01b3
            // The permission badge arriving or changing redraws the row.
            if let permission = tool.permission {
                for byte in "\(permission.outcome)/\(permission.scope?.rawValue ?? "")/\(permission.rule ?? "")".utf8 {
                    hash ^= UInt64(byte)
                    hash = hash &* 0x100_0000_01b3
                }
            }
            // A call nesting under its caller once the caller's part arrives
            // re-indents the chip.
            hash ^= UInt64(tool.depth)
            hash = hash &* 0x100_0000_01b3
            for (k, v) in tool.call.fields.sorted(by: { $0.key < $1.key }) {
                for byte in "\(k)=\(v)".utf8 {
                    hash ^= UInt64(byte)
                    hash = hash &* 0x100_0000_01b3
                }
            }
            if let liveProgress = tool.liveProgress {
                hash ^= 1
                hash = hash &* 0x100_0000_01b3
                for byte in liveProgress.utf8 {
                    hash ^= UInt64(byte)
                    hash = hash &* 0x100_0000_01b3
                }
            } else {
                hash ^= 0
                hash = hash &* 0x100_0000_01b3
            }
        }
        return hash << 3
    }

    /// transcript.rs `nest_tool_calls`: order a tool group so each call made
    /// from inside another call's run follows that call, one level deeper.
    /// Pi runs the calls a codemode script makes (`await tools.read(…)`) as
    /// tool calls of their own, with the id `{caller id}/{n}`; the doc keeps
    /// those ids, so the nesting needs no field of its own.
    ///
    /// A call whose caller is not in the group (a different group, or an id
    /// that merely contains `/`) stays where it is at depth 0. Siblings keep
    /// their arrival order.
    static func nestToolCalls(_ items: [ToolItem]) -> [ToolItem] {
        var index: [String: Int] = [:]
        for (ix, item) in items.enumerated() {
            index[item.id] = ix
        }
        var children = Array(repeating: [Int](), count: items.count)
        var roots: [Int] = []
        for (ix, item) in items.enumerated() {
            // A caller's id is a strict prefix of its calls' ids, so this
            // never cycles.
            if let slash = item.id.lastIndex(of: "/"),
                let caller = index[String(item.id[..<slash])]
            {
                children[caller].append(ix)
            } else {
                roots.append(ix)
            }
        }
        guard roots.count < items.count else { return items }
        var nested: [ToolItem] = []
        nested.reserveCapacity(items.count)
        var stack: [(ix: Int, depth: Int)] = roots.reversed().map { ($0, 0) }
        while let (ix, depth) = stack.popLast() {
            var item = items[ix]
            item.depth = depth
            nested.append(item)
            for child in children[ix].reversed() {
                stack.append((child, depth + 1))
            }
        }
        return nested
    }

    static func fnv1a(_ text: String) -> UInt64 {
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        for byte in text.utf8 {
            hash ^= UInt64(byte)
            hash = hash &* 0x100_0000_01b3
        }
        return hash << 1
    }
}

/// Pair each question in an input prompt with the user's answer (matched by
/// `questionId`, falling back to position when lengths match).
private func inputAnswerPairs(
    questions: [UserInputQuestion],
    answers: [UserInputAnswer]
) -> [InputAnswerPair] {
    guard !answers.isEmpty else { return [] }
    var out: [InputAnswerPair] = []
    for (ix, q) in questions.enumerated() {
        let matched =
            answers.first { $0.questionId == q.id }
            ?? (questions.count == answers.count ? answers[ix] : nil)
        guard let matched else { continue }
        let joined = matched.labels
            .map { $0.split(whereSeparator: \.isWhitespace).joined(separator: " ") }
            .filter { !$0.isEmpty }
            .joined(separator: ", ")
        guard !joined.isEmpty else { continue }
        let presentation = QuestionPresentation(q)
        let cleanQ = presentation.prompt.isEmpty ? presentation.header : presentation.prompt
        let collapsedQ = cleanQ.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        out.append(InputAnswerPair(question: collapsedQ, answer: joined))
    }
    return out
}

/// The mark that closes an assistant segment (protocol/vectors/
/// turn-end-marks-v1.json; cypher-proto `view::turn_end_mark`): a Stop ends
/// the run interrupted on every runtime, written as the segment's `aborted`
/// status; an error part already says why a segment ended.
enum TurnEndMark {
    static let stopped = "Stopped"

    static func mark(status: MessageStatus?, parts: [MessagePart]) -> String? {
        guard status == .aborted else { return nil }
        let hasError = parts.contains { part in
            if case .error = part { return true }
            return false
        }
        return hasError ? nil : stopped
    }
}
