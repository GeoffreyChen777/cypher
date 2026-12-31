// Parallel Topics Workspace two-zone hierarchy rules and RPC wire shapes:
// pure, deterministic Swift mirror of `crates/proto/src/parallel_topics.rs`,
// pinned by `protocol/vectors/workspace-topics-v1.json`.
//
// Two-zone layout:
// - Active Topics (upper zone): up to `openTopicsSoftCap` open topics with
//   subtle 8 pt colour dots from `topicPalette` and strictly shallow 2-level
//   child spines (`topicSpineChildren`: live/unread `Work` and live
//   topic-scoped `Routine` items only; completed & read `Work` collapses off
//   the spine), led by aggregated **Needs you** with source-topic context
//   (`aggregatedNeedsYou`).
// - Workspace Base (lower zone): standing workspace routines
//   (`standingRoutines`, `standingRoutineIsUnread`), projects, connections,
//   shortcuts, and archived topic history.

import Foundation

/// Soft cap on open topics shown in the Active Topics zone. Opening a topic
/// beyond this cap succeeds with a warning rather than failing.
let openTopicsSoftCap = 5

/// One topic dot hue: sRGB `0xRRGGBB`, a deeper tone for light themes and a
/// lighter tone for dark themes. Used ONLY as subtle 8 pt dots and source-topic
/// pings — never glowing borders or coloured frames.
struct TopicHue: Hashable, Sendable {
    let name: String
    let light: UInt32
    let dark: UInt32
}

/// Six refined hues ordered so consecutive topics sit far apart on the wheel.
let topicPalette: [TopicHue] = [
    TopicHue(name: "blue", light: 0x2F6FEB, dark: 0x6EA8FF),
    TopicHue(name: "amber", light: 0xC9700A, dark: 0xFFB454),
    TopicHue(name: "violet", light: 0x8250DF, dark: 0xB794F6),
    TopicHue(name: "green", light: 0x0F9D76, dark: 0x4FD6A8),
    TopicHue(name: "rose", light: 0xD6336C, dark: 0xFF7AA8),
    TopicHue(name: "cyan", light: 0x0E8FB3, dark: 0x56C8E8),
]

/// Deterministic preferred palette index for a topic's 1-based `seq`.
func topicColourIndex(seq: Int) -> Int {
    max(seq - 1, 0) % topicPalette.count
}

/// Collision-avoiding palette indices for a list of open topic `seq`s.
/// Each topic takes `topicColourIndex(seq:)`, shifting to the next free slot
/// modulo `topicPalette.count` so no two open topics share a dot colour until
/// more than 6 topics are open simultaneously (beyond 6, wraps to own).
func topicColours(seqs: [Int]) -> [Int] {
    let n = topicPalette.count
    var taken: [Int] = []
    taken.reserveCapacity(seqs.count)
    for seq in seqs {
        let own = topicColourIndex(seq: seq)
        var chosen = own
        for shift in 0..<n {
            let candidate = (own + shift) % n
            if !taken.contains(candidate) {
                chosen = candidate
                break
            }
        }
        taken.append(chosen)
    }
    return taken
}

/// Stable collision-avoiding dot colour map (`chatId -> palette index`) for
/// open topics, assigned in `(seq, id)` ascending order so activity-based
/// reordering never swaps two open topics' dot colours.
func openTopicColours(_ openTopics: [BotSegment]) -> [String: Int] {
    let ordered = openTopics.sorted { lhs, rhs in
        if lhs.seq != rhs.seq { return lhs.seq < rhs.seq }
        return utf8Less(lhs.id, rhs.id)
    }
    let colours = topicColours(seqs: ordered.map(\.seq))
    var out: [String: Int] = [:]
    out.reserveCapacity(ordered.count)
    for (seg, ix) in zip(ordered, colours) {
        out[seg.chatId] = ix
    }
    return out
}

// MARK: - Active Topics projection

/// Live status of an open topic, derived from its chat's session / indicator.
enum TopicStatus: String, Codable, Hashable, Sendable {
    /// A turn or coordinated work is actively running.
    case working
    /// Waiting on the owner (question, permission prompt, or blocked goal).
    case awaitingInput
    /// Finished (or errored) and not yet seen by the owner.
    case unread
    /// Quiet / idle.
    case idle

    static func of(_ indicator: ChatIndicator) -> TopicStatus {
        switch indicator {
        case .working: .working
        case .awaitingInput: .awaitingInput
        case .completed, .errored: .unread
        case .idle: .idle
        }
    }

    /// Whether the topic is actively working or awaiting input (sorted at the
    /// top of the Active Topics zone).
    var isActive: Bool {
        self == .working || self == .awaitingInput
    }

    fileprivate var sortTier: UInt8 {
        switch self {
        case .awaitingInput: 0
        case .working: 1
        case .unread, .idle: 2
        }
    }
}

/// Per-topic live activity snapshot fed into `openTopics`.
struct TopicActivity: Hashable, Sendable {
    var status: TopicStatus = .idle
    /// Most recent activity time (epoch ms). `<= 0` falls back to the
    /// segment's `lastAt ?? openedAt`.
    var lastActivityAt: Int64 = 0
}

extension TopicActivity: Codable {
    private enum CodingKeys: String, CodingKey {
        case status, lastActivityAt
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        status = (try? c.decodeIfPresent(TopicStatus.self, forKey: .status)) ?? .idle
        lastActivityAt = (try? c.decodeIfPresent(Int64.self, forKey: .lastActivityAt)) ?? 0
    }
}

/// Soft-cap status for a workspace's open topics.
struct OpenTopicsCap: Codable, Hashable, Sendable {
    let openCount: Int
    let softCap: Int
    /// `openCount >= openTopicsSoftCap` (at or above the soft cap).
    let reached: Bool
    /// `openCount > openTopicsSoftCap` (strictly past the soft cap).
    let exceeded: Bool

    static func of(_ openCount: Int) -> OpenTopicsCap {
        OpenTopicsCap(
            openCount: openCount,
            softCap: openTopicsSoftCap,
            reached: openCount >= openTopicsSoftCap,
            exceeded: openCount > openTopicsSoftCap)
    }
}

/// Every deduplicated whole-doc `.open` topic of workspace `botId`, ordered by
/// `(seq, id)` ascending (uncapped).
func allOpenTopics(segments: [BotSegment], botId: String) -> [BotSegment] {
    let ordered =
        segments
        .filter { $0.botId == botId && $0.state == .open && !$0.isRange }
        .sorted { lhs, rhs in
            if lhs.seq != rhs.seq { return lhs.seq < rhs.seq }
            return utf8Less(lhs.id, rhs.id)
        }
    var seen = Set<String>()
    return ordered.filter { seen.insert($0.chatId).inserted }
}

/// Soft-cap status for workspace `botId`'s open topics.
func openTopicsCap(segments: [BotSegment], botId: String) -> OpenTopicsCap {
    OpenTopicsCap.of(allOpenTopics(segments: segments, botId: botId).count)
}

private func effectiveActivity(
    segment: BotSegment,
    activity: (String) -> TopicActivity?
) -> TopicActivity {
    let fallbackAt = segment.lastAt ?? segment.openedAt
    if var snap = activity(segment.chatId) {
        if snap.lastActivityAt <= 0 {
            snap.lastActivityAt = fallbackAt
        }
        return snap
    }
    return TopicActivity(status: .idle, lastActivityAt: fallbackAt)
}

/// The open topics of workspace `botId` shown in the Active Topics zone:
/// - filters `botId`, `state == .open`, `!isRange`;
/// - deduplicates by `chatId` (keeping lowest `(seq, id)`);
/// - sorts `awaitingInput`, then `working`, then `unread`/`idle`, ordered by
///   most recent `lastActivityAt` descending, then `seq` descending, then
///   `id` ascending;
/// - applies `openTopicsSoftCap` (5), dropping lowest-priority non-primary
///   topics first so `primaryChat` is always preserved.
func openTopics(
    segments: [BotSegment],
    botId: String,
    primaryChat: String?,
    activity: (String) -> TopicActivity?
) -> [BotSegment] {
    var ranked: [(segment: BotSegment, activity: TopicActivity)] =
        allOpenTopics(segments: segments, botId: botId).map { seg in
            (seg, effectiveActivity(segment: seg, activity: activity))
        }

    ranked.sort { lhs, rhs in
        let lTier = lhs.activity.status.sortTier
        let rTier = rhs.activity.status.sortTier
        if lTier != rTier { return lTier < rTier }
        if lhs.activity.lastActivityAt != rhs.activity.lastActivityAt {
            return lhs.activity.lastActivityAt > rhs.activity.lastActivityAt
        }
        if lhs.segment.seq != rhs.segment.seq { return lhs.segment.seq > rhs.segment.seq }
        return utf8Less(lhs.segment.id, rhs.segment.id)
    }

    while ranked.count > openTopicsSoftCap {
        let dropIndex =
            ranked.lastIndex(where: { $0.segment.chatId != primaryChat }) ?? (ranked.count - 1)
        ranked.remove(at: dropIndex)
    }

    return ranked.map(\.segment)
}

// MARK: - Shallow 2-level topic spine children

/// Kind of child row nested directly under an open topic (strictly 2 levels).
enum SpineChildKind: String, Codable, Hashable, Sendable {
    case work
    case routine
}

/// Live status of a topic spine child row.
enum SpineChildStatus: String, Codable, Hashable, Sendable {
    /// Awaiting user approval (proposed plan) or input (asking session).
    case awaitingInput
    /// Actively executing.
    case running
    /// Approved plan waiting for a host running slot.
    case waiting
    /// Just finished (`done`/`failed`/`stopped` work, or finished routine run)
    /// and not yet seen by the owner.
    case unread
    /// Enabled topic-scoped routine currently quiet.
    case idle
}

/// One child item rendered directly beneath an open topic in the Active Topics
/// spine. Never nests deeper than 2 levels.
struct TopicSpineChild: Codable, Hashable, Sendable {
    var kind: SpineChildKind
    var id: String
    var title: String
    var status: SpineChildStatus

    /// Stable composite identity for SwiftUI lists across work + routine rows.
    var listId: String { "\(kind.rawValue):\(id)" }
}

private func spineRank(_ kind: SpineChildKind, _ status: SpineChildStatus) -> UInt8 {
    switch (kind, status) {
    case (.work, .awaitingInput): 0
    case (.work, .running): 1
    case (.work, .waiting): 2
    case (.work, .unread), (.work, .idle): 3
    case (.routine, .awaitingInput): 4
    case (.routine, .running): 5
    case (.routine, .unread): 6
    case (.routine, .idle), (.routine, .waiting): 7
    }
}

/// Shallow 2-level child spine for one open topic (`topicChatId`).
///
/// Includes ONLY:
/// - `BotWork` with `work.chatId == topicChatId` that is awaiting approval /
///   approved waiting / running / asking / just-finished unread (`done`,
///   `failed`, `stopped` with `isUnread`). Completed & read works and
///   cancelled works collapse off the spine.
/// - `BotRoutine` with trimmed `routine.topicChatId == topicChatId` that is
///   `enabled`, currently running, or asking.
///
/// Ordered deterministically: awaiting-input/running/waiting/unread works
/// first, then awaiting-input/running/unread/idle topic-scoped routines; ties
/// break by activity timestamp descending, then `id` ascending.
func topicSpineChildren(
    topicChatId: String,
    works: [BotWork],
    routines: [BotRoutine],
    asking: (String) -> Bool
) -> [TopicSpineChild] {
    guard !topicChatId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return [] }

    var rows: [(rank: UInt8, ts: Int64, child: TopicSpineChild)] = []

    for work in works where work.chatId == topicChatId {
        let isAsking = work.planChatIds.contains(where: asking)
        let status: SpineChildStatus?
        switch work.state {
        case .proposed:
            switch work.decision {
            case nil:
                status = .awaitingInput
            case .some(let decision) where decision.approve:
                status = isAsking ? .awaitingInput : .waiting
            case .some:
                status = nil
            }
        case .running:
            status = isAsking ? .awaitingInput : .running
        case .done, .failed, .stopped:
            if isAsking {
                status = .awaitingInput
            } else if work.isUnread {
                status = .unread
            } else {
                status = nil
            }
        case .cancelled:
            status = isAsking ? .awaitingInput : nil
        }

        if let status {
            rows.append(
                (
                    spineRank(.work, status),
                    work.activityAt,
                    TopicSpineChild(kind: .work, id: work.id, title: work.title, status: status)
                ))
        }
    }

    for routine in routines where routine.topicChatId?.trimmingCharacters(in: .whitespacesAndNewlines) == topicChatId {
        let isRunning = routine.lastRun?.outcome == .running
        let isAsking = routine.sessionIds.contains(where: asking)
        if !routine.enabled && !isRunning && !isAsking { continue }

        let status: SpineChildStatus
        if isAsking {
            status = .awaitingInput
        } else if isRunning {
            status = .running
        } else if routine.hasUnreadRun {
            status = .unread
        } else {
            status = .idle
        }
        let sortTs = routine.lastRun.map { $0.endedAt ?? $0.at } ?? routine.updatedAt
        rows.append(
            (
                spineRank(.routine, status),
                sortTs,
                TopicSpineChild(kind: .routine, id: routine.id, title: routine.name, status: status)
            ))
    }

    rows.sort { lhs, rhs in
        if lhs.rank != rhs.rank { return lhs.rank < rhs.rank }
        if lhs.ts != rhs.ts { return lhs.ts > rhs.ts }
        return utf8Less(lhs.child.id, rhs.child.id)
    }

    return rows.map(\.child)
}

// MARK: - Standing routines (Workspace Base)

/// Whether a standing workspace routine should show an unread dot in the lower
/// Workspace Base `Routines` list: its last run finished (`done` or `failed`)
/// after `lastSeenRunAt` (or `lastSeenRunAt` is absent).
func standingRoutineIsUnread(_ routine: BotRoutine) -> Bool {
    routine.hasUnreadRun
}

/// Standing workspace routines for `botId` shown in the lower Workspace Base:
/// routines with `topicChatId == nil` (or blank), PLUS safety fallback for any
/// routine whose `topicChatId` names a topic NOT in `openTopicIds` (e.g., an
/// already-closed topic before `topicChatId` is cleared).
///
/// Ordered deterministically: running first, then unread finished runs (both
/// ordered by most recent run timestamp descending), then enabled, then
/// disabled; ties break by ASCII-lowercased name ascending, then `id` ascending.
func standingRoutines(
    _ routines: [BotRoutine],
    botId: String,
    openTopicIds: [String]
) -> [BotRoutine] {
    let openSet = Set(openTopicIds)
    let filtered = routines.filter { routine in
        guard routine.botId == botId else { return false }
        let trimmed = routine.topicChatId?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if trimmed.isEmpty { return true }
        return !openSet.contains(trimmed)
    }

    struct Key {
        let rank: UInt8
        let runTs: Int64
        let loweredName: String
        let id: String
    }

    func key(for routine: BotRoutine) -> Key {
        let isRunning = routine.lastRun?.outcome == .running
        let unread = standingRoutineIsUnread(routine)
        let rank: UInt8 =
            if isRunning {
                0
            } else if unread {
                1
            } else if routine.enabled {
                2
            } else {
                3
            }
        let runTs: Int64 =
            rank <= 1
            ? (routine.lastRun.map { $0.endedAt ?? $0.at } ?? 0)
            : 0
        return Key(rank: rank, runTs: runTs, loweredName: asciiLowercased(routine.name), id: routine.id)
    }

    return
        filtered
        .map { ($0, key(for: $0)) }
        .sorted { lhs, rhs in
            if lhs.1.rank != rhs.1.rank { return lhs.1.rank < rhs.1.rank }
            if lhs.1.runTs != rhs.1.runTs { return lhs.1.runTs > rhs.1.runTs }
            if lhs.1.loweredName != rhs.1.loweredName {
                return utf8Less(lhs.1.loweredName, rhs.1.loweredName)
            }
            return utf8Less(lhs.1.id, rhs.1.id)
        }
        .map(\.0)
}

// MARK: - Aggregated Needs you with source-topic context

/// Originating topic context for an aggregated **Needs you** item. Open topics
/// carry a collision-free palette index; closed topics carry their
/// `topicChatId` and `topicTitle` with `topicColourIndex == nil`;
/// workspace-wide items (standing routines, peer reviews) leave all fields nil.
struct NeedsYouTopicContext: Codable, Hashable, Sendable {
    var topicChatId: String?
    var topicTitle: String?
    var topicColourIndex: Int?
}

/// One item in the workspace's aggregated **Needs you** list: direct questions
/// from any open topic plus every record-backed `NeedsYouItem`.
enum AggregatedNeedsYouKind: Hashable, Sendable {
    /// An open topic chat (or fallback primary chat) asking the owner directly.
    case topicAsking(chatId: String)
    /// An action awaiting approval (`BotApproval`).
    case approval(approvalId: String)
    /// A worker or routine session asking (`NeedsYouItem.asking`).
    case asking(chatId: String, workId: String?)
    /// A proposed plan awaiting approval (`BotWork`).
    case plan(workId: String)
    /// A peer exchange answer drafted in Review mode (`BotExchange`).
    case review(exchangeId: String)

    /// Equivalent `NeedsYouItem` used by existing detail routes and row models.
    var needsYouItem: NeedsYouItem {
        switch self {
        case .topicAsking(let chatId): .chat(chatId)
        case .approval(let approvalId): .approval(approvalId)
        case .asking(let chatId, let workId): .asking(chatId: chatId, workId: workId)
        case .plan(let workId): .plan(workId)
        case .review(let exchangeId): .review(exchangeId)
        }
    }
}

/// One aggregated **Needs you** entry paired with its originating topic context.
struct AggregatedNeedsYouItem: Hashable, Sendable {
    var item: AggregatedNeedsYouKind
    var topic: NeedsYouTopicContext
}

extension AggregatedNeedsYouItem: Codable {
    private enum CodingKeys: String, CodingKey {
        case kind, chatId, approvalId, workId, exchangeId
        case topicChatId, topicTitle, topicColourIndex
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try c.decode(String.self, forKey: .kind)
        switch kind {
        case "topicAsking":
            item = .topicAsking(chatId: try c.decode(String.self, forKey: .chatId))
        case "approval":
            item = .approval(approvalId: try c.decode(String.self, forKey: .approvalId))
        case "asking":
            item = .asking(
                chatId: try c.decode(String.self, forKey: .chatId),
                workId: try c.decodeIfPresent(String.self, forKey: .workId))
        case "plan":
            item = .plan(workId: try c.decode(String.self, forKey: .workId))
        case "review":
            item = .review(exchangeId: try c.decode(String.self, forKey: .exchangeId))
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .kind, in: c, debugDescription: "unknown aggregated needs-you kind \(kind)")
        }
        topic = NeedsYouTopicContext(
            topicChatId: try c.decodeIfPresent(String.self, forKey: .topicChatId),
            topicTitle: try c.decodeIfPresent(String.self, forKey: .topicTitle),
            topicColourIndex: try c.decodeIfPresent(Int.self, forKey: .topicColourIndex))
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch item {
        case .topicAsking(let chatId):
            try c.encode("topicAsking", forKey: .kind)
            try c.encode(chatId, forKey: .chatId)
        case .approval(let approvalId):
            try c.encode("approval", forKey: .kind)
            try c.encode(approvalId, forKey: .approvalId)
        case .asking(let chatId, let workId):
            try c.encode("asking", forKey: .kind)
            try c.encode(chatId, forKey: .chatId)
            try c.encodeIfPresent(workId, forKey: .workId)
        case .plan(let workId):
            try c.encode("plan", forKey: .kind)
            try c.encode(workId, forKey: .workId)
        case .review(let exchangeId):
            try c.encode("review", forKey: .kind)
            try c.encode(exchangeId, forKey: .exchangeId)
        }
        try c.encodeIfPresent(topic.topicChatId, forKey: .topicChatId)
        try c.encodeIfPresent(topic.topicTitle, forKey: .topicTitle)
        try c.encodeIfPresent(topic.topicColourIndex, forKey: .topicColourIndex)
    }
}

/// Aggregate every **Needs you** item for workspace `botId` (open topic chats
/// asking directly + approvals + asking worker/routine sessions + proposed
/// plans + peer reviews) and resolve each item's originating topic context
/// against `records.segments` and the open-topic palette assignment without
/// duplicating items.
func aggregatedNeedsYou(
    records: BotRecords,
    botId: String,
    primaryChat: String?,
    asking: (String) -> Bool
) -> [AggregatedNeedsYouItem] {
    let open = allOpenTopics(segments: records.segments, botId: botId)
    let openColours = openTopicColours(open)

    // Every whole-doc segment for this workspace by chatId (lowest (seq, id) wins).
    let wholeSegments = records.segments
        .filter { $0.botId == botId && !$0.isRange }
        .sorted { lhs, rhs in
            if lhs.seq != rhs.seq { return lhs.seq < rhs.seq }
            return utf8Less(lhs.id, rhs.id)
        }
    var segmentsByChat: [String: BotSegment] = [:]
    for seg in wholeSegments where segmentsByChat[seg.chatId] == nil {
        segmentsByChat[seg.chatId] = seg
    }

    func resolveTopic(_ rawChatId: String?) -> NeedsYouTopicContext {
        let trimmed = rawChatId?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard !trimmed.isEmpty else { return NeedsYouTopicContext() }
        if let seg = segmentsByChat[trimmed] {
            return NeedsYouTopicContext(
                topicChatId: seg.chatId,
                topicTitle: seg.cardTitle,
                topicColourIndex: openColours[seg.chatId])
        }
        return NeedsYouTopicContext(topicChatId: trimmed, topicTitle: nil, topicColourIndex: nil)
    }

    func workTopic(_ workId: String) -> String? {
        records.work.first { $0.botId == botId && $0.id == workId }?.chatId
    }

    func routineTopicForSession(_ chatId: String) -> String? {
        records.routines
            .first { $0.botId == botId && $0.sessionIds.contains(chatId) }?
            .topicChatId
    }

    var out: [AggregatedNeedsYouItem] = []
    var seenTopicAsking = Set<String>()

    // 1. Direct open topic chats asking (in deterministic (seq, id) order),
    // plus fallback primaryChat for workspaces without an open segment row.
    var directChats = open.map(\.chatId)
    if let primary = primaryChat?.trimmingCharacters(in: .whitespacesAndNewlines),
        !primary.isEmpty,
        !directChats.contains(primary)
    {
        directChats.append(primary)
    }
    for chatId in directChats {
        if asking(chatId), seenTopicAsking.insert(chatId).inserted {
            out.append(
                AggregatedNeedsYouItem(
                    item: .topicAsking(chatId: chatId),
                    topic: resolveTopic(chatId)))
        }
    }

    // 2. Record-backed items in `BotRecords.needsYou` urgency order, deduplicated.
    var seenApprovals = Set<String>()
    var seenAsking = Set<String>()
    var seenPlans = Set<String>()
    var seenReviews = Set<String>()

    for need in records.needsYou(botId: botId, chatId: nil, asking: asking) {
        switch need {
        case .chat:
            continue
        case .approval(let approvalId):
            guard seenApprovals.insert(approvalId).inserted else { continue }
            let sourceChat: String? =
                records.approvals
                .first { $0.botId == botId && $0.id == approvalId }
                .flatMap { approval in
                    if let workId = approval.workId, let chat = workTopic(workId) {
                        return chat
                    }
                    if segmentsByChat[approval.threadChatId] != nil {
                        return approval.threadChatId
                    }
                    return routineTopicForSession(approval.threadChatId)
                }
            out.append(
                AggregatedNeedsYouItem(
                    item: .approval(approvalId: approvalId),
                    topic: resolveTopic(sourceChat)))
        case .asking(let chatId, let workId):
            let key = "\(chatId)\u{0}\(workId ?? "")"
            guard !seenTopicAsking.contains(chatId), seenAsking.insert(key).inserted else { continue }
            let sourceChat = workId.flatMap(workTopic) ?? routineTopicForSession(chatId)
            out.append(
                AggregatedNeedsYouItem(
                    item: .asking(chatId: chatId, workId: workId),
                    topic: resolveTopic(sourceChat)))
        case .plan(let workId):
            guard seenPlans.insert(workId).inserted else { continue }
            let sourceChat = workTopic(workId)
            out.append(
                AggregatedNeedsYouItem(
                    item: .plan(workId: workId),
                    topic: resolveTopic(sourceChat)))
        case .review(let exchangeId):
            guard seenReviews.insert(exchangeId).inserted else { continue }
            out.append(
                AggregatedNeedsYouItem(
                    item: .review(exchangeId: exchangeId),
                    topic: NeedsYouTopicContext()))
        }
    }

    return out
}

// MARK: - Topic-grouped Work history & All Work projections (Work v2)

/// One Topic paired with the Work deliverables spawned from it, for the
/// Topic-grouped History view (`parallel_topics.rs TopicWorkGroup`,
/// pinned by `protocol/vectors/work-v2-v1.json`).
struct TopicWorkGroup: Hashable, Sendable {
    var topicChatId: String
    var segmentId: String?
    var topicTitle: String?
    var topicColourIndex: Int?
    var topicOpen: Bool
    var workIds: [String]
    var latestWorkAt: Int64
}

extension TopicWorkGroup: Codable {
    private enum CodingKeys: String, CodingKey {
        case topicChatId, segmentId, topicTitle, topicColourIndex, topicOpen, workIds, latestWorkAt
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        topicChatId = try c.decode(String.self, forKey: .topicChatId)
        segmentId = try c.decodeIfPresent(String.self, forKey: .segmentId)
        topicTitle = try c.decodeIfPresent(String.self, forKey: .topicTitle)
        topicColourIndex = try c.decodeIfPresent(Int.self, forKey: .topicColourIndex)
        topicOpen = (try? c.decodeIfPresent(Bool.self, forKey: .topicOpen)) ?? false
        workIds = (try? c.decodeIfPresent([String].self, forKey: .workIds)) ?? []
        latestWorkAt = try c.decode(Int64.self, forKey: .latestWorkAt)
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(topicChatId, forKey: .topicChatId)
        try c.encodeIfPresent(segmentId, forKey: .segmentId)
        try c.encodeIfPresent(topicTitle, forKey: .topicTitle)
        try c.encodeIfPresent(topicColourIndex, forKey: .topicColourIndex)
        try c.encode(topicOpen, forKey: .topicOpen)
        try c.encode(workIds, forKey: .workIds)
        try c.encode(latestWorkAt, forKey: .latestWorkAt)
    }
}

/// One row in the global "All Work" History tab with parent Topic context
/// (`parallel_topics.rs WorkHistoryEntry`, pinned by
/// `protocol/vectors/work-v2-v1.json`).
struct WorkHistoryEntry: Hashable, Identifiable, Sendable {
    var workId: String
    var kind: WorkKind
    var state: WorkState
    var topicChatId: String
    var segmentId: String?
    var topicTitle: String?
    var topicColourIndex: Int?
    var topicOpen: Bool
    var activityAt: Int64

    var id: String { workId }
}

extension WorkHistoryEntry: Codable {
    private enum CodingKeys: String, CodingKey {
        case workId, kind, state, topicChatId, segmentId, topicTitle, topicColourIndex, topicOpen, activityAt
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        workId = try c.decode(String.self, forKey: .workId)
        if let rawKind = (try? c.decodeIfPresent(String.self, forKey: .kind)) ?? nil {
            kind = WorkKind(rawValue: rawKind) ?? .orchestrate
        } else {
            kind = .orchestrate
        }
        state = try c.decode(WorkState.self, forKey: .state)
        topicChatId = try c.decode(String.self, forKey: .topicChatId)
        segmentId = try c.decodeIfPresent(String.self, forKey: .segmentId)
        topicTitle = try c.decodeIfPresent(String.self, forKey: .topicTitle)
        topicColourIndex = try c.decodeIfPresent(Int.self, forKey: .topicColourIndex)
        topicOpen = (try? c.decodeIfPresent(Bool.self, forKey: .topicOpen)) ?? false
        activityAt = try c.decode(Int64.self, forKey: .activityAt)
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(workId, forKey: .workId)
        try c.encode(kind, forKey: .kind)
        try c.encode(state, forKey: .state)
        try c.encode(topicChatId, forKey: .topicChatId)
        try c.encodeIfPresent(segmentId, forKey: .segmentId)
        try c.encodeIfPresent(topicTitle, forKey: .topicTitle)
        try c.encodeIfPresent(topicColourIndex, forKey: .topicColourIndex)
        try c.encode(topicOpen, forKey: .topicOpen)
        try c.encode(activityAt, forKey: .activityAt)
    }
}

private func wholeSegmentsByChat(_ segments: [BotSegment], botId: String) -> [String: BotSegment] {
    let whole =
        segments
        .filter { $0.botId == botId && !$0.isRange }
        .sorted { lhs, rhs in
            if lhs.seq != rhs.seq { return lhs.seq < rhs.seq }
            return utf8Less(lhs.id, rhs.id)
        }
    var byChat: [String: BotSegment] = [:]
    for seg in whole where byChat[seg.chatId] == nil {
        byChat[seg.chatId] = seg
    }
    return byChat
}

private func workMatchesQuery(_ work: BotWork, topicTitle: String?, needle: String) -> Bool {
    if needle.isEmpty { return true }
    let has: (String) -> Bool = { asciiLowercased($0).contains(needle) }
    return has(work.title)
        || (work.summary.map(has) ?? false)
        || has(work.instruction)
        || (work.result.map(has) ?? false)
        || work.steps.contains { has($0.title) }
        || (topicTitle.map(has) ?? false)
}

/// Non-cancelled Work deliverables spawned from one Topic (`topicChatId`),
/// ordered by most recent `BotWork.activityAt` descending then `id` ascending
/// (`parallel_topics.rs topic_works`).
func topicWorks(works: [BotWork], botId: String, topicChatId: String) -> [BotWork] {
    let trimmed = topicChatId.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return [] }
    return
        works
        .filter { $0.botId == botId && $0.chatId == trimmed && $0.state != .cancelled }
        .sorted { lhs, rhs in
            if lhs.activityAt != rhs.activityAt { return lhs.activityAt > rhs.activityAt }
            return utf8Less(lhs.id, rhs.id)
        }
}

/// Group a workspace's Work deliverables under their originating Topic for the
/// Topic-grouped History view (`parallel_topics.rs topic_work_groups`).
func topicWorkGroups(
    works: [BotWork],
    segments: [BotSegment],
    botId: String,
    query: String = "",
    includeCancelled: Bool = false
) -> [TopicWorkGroup] {
    let needle = asciiLowercased(query.trimmingCharacters(in: .whitespacesAndNewlines))
    let open = allOpenTopics(segments: segments, botId: botId)
    let openColours = openTopicColours(open)
    let byChat = wholeSegmentsByChat(segments, botId: botId)

    var grouped: [String: [BotWork]] = [:]
    for work in works
    where work.botId == botId
        && (includeCancelled || work.state != .cancelled)
        && !work.chatId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    {
        let seg = byChat[work.chatId]
        let title = seg?.cardTitle
        guard workMatchesQuery(work, topicTitle: title, needle: needle) else { continue }
        grouped[work.chatId, default: []].append(work)
    }

    var groups: [TopicWorkGroup] = grouped.map { chatId, items in
        let sorted = items.sorted { lhs, rhs in
            if lhs.activityAt != rhs.activityAt { return lhs.activityAt > rhs.activityAt }
            return utf8Less(lhs.id, rhs.id)
        }
        let latestWorkAt = sorted[0].activityAt
        let seg = byChat[chatId]
        return TopicWorkGroup(
            topicChatId: chatId,
            segmentId: seg?.id,
            topicTitle: seg?.cardTitle,
            topicColourIndex: seg.flatMap { openColours[$0.chatId] },
            topicOpen: seg?.state == .open,
            workIds: sorted.map(\.id),
            latestWorkAt: latestWorkAt)
    }

    groups.sort { lhs, rhs in
        if lhs.latestWorkAt != rhs.latestWorkAt { return lhs.latestWorkAt > rhs.latestWorkAt }
        if lhs.topicOpen != rhs.topicOpen { return lhs.topicOpen && !rhs.topicOpen }
        return utf8Less(lhs.topicChatId, rhs.topicChatId)
    }
    return groups
}

/// Global flat "All Work" view across every Topic of workspace `botId`, each
/// row carrying its parent Topic context (`parallel_topics.rs all_work_entries`).
func allWorkEntries(
    works: [BotWork],
    segments: [BotSegment],
    botId: String,
    query: String = "",
    includeCancelled: Bool = false
) -> [WorkHistoryEntry] {
    let needle = asciiLowercased(query.trimmingCharacters(in: .whitespacesAndNewlines))
    let open = allOpenTopics(segments: segments, botId: botId)
    let openColours = openTopicColours(open)
    let byChat = wholeSegmentsByChat(segments, botId: botId)

    var entries: [WorkHistoryEntry] = []
    for work in works
    where work.botId == botId
        && (includeCancelled || work.state != .cancelled)
        && !work.chatId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    {
        let seg = byChat[work.chatId]
        let title = seg?.cardTitle
        guard workMatchesQuery(work, topicTitle: title, needle: needle) else { continue }
        entries.append(
            WorkHistoryEntry(
                workId: work.id,
                kind: work.kind,
                state: work.state,
                topicChatId: work.chatId,
                segmentId: seg?.id,
                topicTitle: title,
                topicColourIndex: seg.flatMap { openColours[$0.chatId] },
                topicOpen: seg?.state == .open,
                activityAt: work.activityAt))
    }

    entries.sort { lhs, rhs in
        if lhs.activityAt != rhs.activityAt { return lhs.activityAt > rhs.activityAt }
        return utf8Less(lhs.workId, rhs.workId)
    }
    return entries
}

// MARK: - Parallel topic RPC wire shapes

/// `OpenWorkspaceTopic` request parameters (forwardable via `targetDeviceId`
/// to the workspace's host device).
struct OpenWorkspaceTopicRequest: Codable, Hashable, Sendable {
    var botId: String
    var title: String?
    var prompt: String?
    var fromRoutineId: String?
    var model: String?
    var thinking: String?
    var fast: Bool?
}

/// `OpenWorkspaceTopic` reply from the workspace's host device.
struct OpenWorkspaceTopicReply: Hashable, Sendable {
    var segment: BotSegment
    var chatId: String
    var openTopicCount: Int
    var softCapWarning: String?
}

extension OpenWorkspaceTopicReply: Codable {
    private enum CodingKeys: String, CodingKey {
        case segment, chatId, openTopicCount, softCapWarning
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        segment = try c.decode(BotSegment.self, forKey: .segment)
        chatId = try c.decode(String.self, forKey: .chatId)
        openTopicCount = (try? c.decodeIfPresent(Int.self, forKey: .openTopicCount)) ?? 0
        softCapWarning = try c.decodeIfPresent(String.self, forKey: .softCapWarning)
    }
}

/// `ArchiveWorkspaceTopic` request parameters.
struct ArchiveWorkspaceTopicRequest: Codable, Hashable, Sendable {
    var botId: String
    var chatId: String
}

/// `ArchiveWorkspaceTopic` reply from the workspace's host device.
struct ArchiveWorkspaceTopicReply: Hashable, Sendable {
    var closedChatId: String
    var promotedRoutineIds: [String]
    var primaryChatId: String?
}

extension ArchiveWorkspaceTopicReply: Codable {
    private enum CodingKeys: String, CodingKey {
        case closedChatId, promotedRoutineIds, primaryChatId
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        closedChatId = try c.decode(String.self, forKey: .closedChatId)
        promotedRoutineIds = (try? c.decodeIfPresent([String].self, forKey: .promotedRoutineIds)) ?? []
        primaryChatId = try c.decodeIfPresent(String.self, forKey: .primaryChatId)
    }
}

/// `FocusWorkspaceTopic` request parameters.
struct FocusWorkspaceTopicRequest: Codable, Hashable, Sendable {
    var botId: String
    var chatId: String
}

/// `FocusWorkspaceTopic` reply from the workspace's host device.
struct FocusWorkspaceTopicReply: Codable, Hashable, Sendable {
    var primaryChatId: String
}

// MARK: - Presentation helpers

/// Short label for a topic's optional linked worktree path (last path
/// component), or nil when absent/blank.
func worktreeChipLabel(_ path: String?) -> String? {
    guard let raw = path?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty else {
        return nil
    }
    let last = URL(fileURLWithPath: raw).lastPathComponent
    return last.isEmpty ? raw : last
}

/// Non-cancelled works executed under `topicChatId`, newest activity first,
/// for archived topic inspection in History and the Right Detail Panel.
func topicExecutedWorks(topicChatId: String, works: [BotWork]) -> [BotWork] {
    works
        .filter { $0.chatId == topicChatId && $0.state != .cancelled }
        .sorted { lhs, rhs in
            if lhs.activityAt != rhs.activityAt { return lhs.activityAt > rhs.activityAt }
            return utf8Less(lhs.id, rhs.id)
        }
}

/// Concise right-hand corner label for a `Work` child row on an Active Topic's
/// 2-level spine (matching desktop `topics.rs spine_work_corner`):
/// - `Orchestrate` running: `"2/4 · 12m"` (step progress badge + elapsed)
/// - `Delegate` running: `"12m"` (omits redundant `"0/1"` / `"1/1"`)
/// - Asking session: `"1/3 · Asking"` (`Orchestrate`) or `"Asking"` (`Delegate`)
/// - Proposed plan awaiting approval: `"3 steps"` (else relative age)
/// - Queued waiting for slot: `"Queued"`
/// - Finished unread: relative age since `finishedAt`
func spineWorkCorner(
    work: BotWork,
    status: SpineChildStatus,
    now: Int64,
    formatAgo: (Int64, Int64) -> String
) -> String? {
    switch status {
    case .running:
        let elapsed = formatWorkSpan(now - (work.startedAt ?? work.createdAt))
        if let badge = work.progressBadge {
            return "\(badge) · \(elapsed)"
        }
        return elapsed
    case .awaitingInput:
        if work.awaitingApproval {
            return work.stepCountLabel ?? formatAgo(work.createdAt, now)
        }
        if let badge = work.progressBadge {
            return "\(badge) · Asking"
        }
        return "Asking"
    case .waiting:
        return "Queued"
    case .unread:
        return formatAgo(work.finishedAt, now)
    case .idle:
        return nil
    }
}

/// Concise single-task-aware mode cue for a Work row in History (matching
/// desktop `history.rs work_kind_cue`):
/// - `Delegate`: `"Delegate"` (omits redundant `"1 step"`).
/// - `Orchestrate`: `"Orchestrate · 2/4"` while running, `"Orchestrate · 3 steps"`
///   otherwise, else `"Orchestrate"`.
func workKindCue(_ work: BotWork) -> String {
    if work.isDelegate { return "Delegate" }
    if work.state == .running, let badge = work.progressBadge {
        return "Orchestrate · \(badge)"
    }
    if let steps = work.stepCountLabel {
        return "Orchestrate · \(steps)"
    }
    return "Orchestrate"
}

/// One Topic card in the default History `Topics` tab, anchoring its spawned
/// Work deliverables (`workIds`, from `topicWorkGroups`) directly beneath the
/// parent Topic (both archived and open topics; matching desktop
/// `history.rs HistoryTopicCard`).
struct HistoryTopicCard: Hashable, Identifiable, Sendable {
    var topicChatId: String
    var segmentId: String?
    var title: String
    var topicOpen: Bool
    var topicColourIndex: Int?
    var when: String
    var workIds: [String]
    var sortAt: Int64
    var seq: Int

    var id: String { segmentId ?? "topic:\(topicChatId)" }
}

/// Build the Topic-anchored cards for the default History `Topics` tab when
/// browsing (empty query): combines archived Topics and any open/legacy Topics
/// that spawned non-cancelled Work deliverables, reusing `topicWorkGroups`
/// (matching desktop `history.rs history_topic_cards`).
func historyTopicCards(
    works: [BotWork],
    segments: [BotSegment],
    botId: String,
    formatWhen: (BotSegment) -> String
) -> [HistoryTopicCard] {
    let groups = topicWorkGroups(works: works, segments: segments, botId: botId, query: "", includeCancelled: false)
    var byChat: [String: TopicWorkGroup] = [:]
    for group in groups {
        byChat[group.topicChatId] = group
    }
    var coveredChats = Set<String>()
    var cards: [HistoryTopicCard] = []

    let archived =
        segments
        .filter { $0.botId == botId && $0.state != .open }
        .sorted { lhs, rhs in
            let lAt = lhs.closedAt ?? lhs.lastAt ?? lhs.openedAt
            let rAt = rhs.closedAt ?? rhs.lastAt ?? rhs.openedAt
            if lAt != rAt { return lAt > rAt }
            if lhs.seq != rhs.seq { return lhs.seq > rhs.seq }
            return utf8Less(lhs.id, rhs.id)
        }

    for segment in archived {
        let group = segment.isRange ? nil : byChat.removeValue(forKey: segment.chatId)
        if !segment.isRange {
            coveredChats.insert(segment.chatId)
        }
        let segAt = segment.closedAt ?? segment.lastAt ?? segment.openedAt
        let sortAt = group.map { max($0.latestWorkAt, segAt) } ?? segAt
        let cleanTitle = segment.cardTitle.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        cards.append(
            HistoryTopicCard(
                topicChatId: segment.chatId,
                segmentId: segment.id,
                title: cleanTitle,
                topicOpen: false,
                topicColourIndex: nil,
                when: formatWhen(segment),
                workIds: group?.workIds ?? [],
                sortAt: sortAt,
                seq: segment.seq))
    }

    var seqBySegmentId: [String: Int] = [:]
    seqBySegmentId.reserveCapacity(segments.count)
    for segment in segments where seqBySegmentId[segment.id] == nil {
        seqBySegmentId[segment.id] = segment.seq
    }

    for group in groups where !coveredChats.contains(group.topicChatId) {
        let seq = group.segmentId.flatMap { seqBySegmentId[$0] } ?? 0
        let cleanTitle =
            group.topicTitle
            .map { $0.split(whereSeparator: \.isWhitespace).joined(separator: " ") }
            .flatMap { $0.isEmpty ? nil : $0 } ?? "Earlier topic"
        cards.append(
            HistoryTopicCard(
                topicChatId: group.topicChatId,
                segmentId: group.segmentId,
                title: cleanTitle,
                topicOpen: group.topicOpen,
                topicColourIndex: group.topicColourIndex,
                when: group.topicOpen ? "Open" : "",
                workIds: group.workIds,
                sortAt: group.latestWorkAt,
                seq: seq))
    }

    cards.sort { lhs, rhs in
        if lhs.sortAt != rhs.sortAt { return lhs.sortAt > rhs.sortAt }
        if lhs.topicOpen != rhs.topicOpen { return lhs.topicOpen && !rhs.topicOpen }
        if lhs.seq != rhs.seq { return lhs.seq > rhs.seq }
        return utf8Less(lhs.topicChatId, rhs.topicChatId)
    }
    return cards
}

// MARK: - Rust-parity string helpers

private func utf8Less(_ lhs: String, _ rhs: String) -> Bool {
    lhs.utf8.lexicographicallyPrecedes(rhs.utf8)
}

private func asciiLowercased(_ text: String) -> String {
    var out = String.UnicodeScalarView()
    out.reserveCapacity(text.unicodeScalars.count)
    for scalar in text.unicodeScalars {
        if scalar.value >= 0x41 && scalar.value <= 0x5A,
            let lower = Unicode.Scalar(scalar.value + 32)
        {
            out.append(lower)
        } else {
            out.append(scalar)
        }
    }
    return String(out)
}
