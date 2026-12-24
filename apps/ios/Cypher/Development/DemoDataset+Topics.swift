// The demo's earlier topics (`-demo-topics`): Ember, the workspace that hasn't
// been asked anything, gets seven closed topics above its chat, one for each
// thing a topic card has to show — a legacy range with no title, a long
// Chinese summary, three decisions beside an undone and a superseded one,
// five decisions ("+2 more"), none at all, a fallback summary, and one still
// being summarized. The rows are the ones the desktop's live check seeds into
// a dev engine, so both clients can be looked at on the same topics.

import Foundation

extension DemoDataset {
    /// When the rows below were written (6 Dec 2026, 16:10 UTC): they are
    /// moved forward by whole days, so the cards keep their times of day
    /// and the legacy one stays a year behind.
    private static let topicsSeededAt: Int64 = 1_796_573_400_000

    /// `-demo-topics`: Ember's earlier topics and the owner's decisions.
    func addTopics() {
        let day: Int64 = 86_400_000
        let shift = max(0, (nowMs() - Self.topicsSeededAt) / day) * day
        let decoder = JSONDecoder()
        guard
            let segments = try? decoder.decode([DemoTopic].self, from: Data(Self.topicSegments.utf8)),
            let decisions = try? decoder.decode([DemoDecision].self, from: Data(Self.topicDecisions.utf8))
        else { return }
        botRecords.segments += segments.map { $0.row(botId: Self.emberId, shift: shift) }
        botRecords.decisions += decisions.map { $0.row(botId: Self.emberId, shift: shift) }
    }

    /// Parallel-topic rows seeded onto Atlas in `installWorkspaces(now:)`:
    /// three open topics (including a worktree-isolated working topic) plus one
    /// archived topic carrying executed work (`work-docs`) so both zones of the
    /// workspace board work out of the box in `-demo`.
    func installAtlasTopics(now: Int64) {
        let minute: Int64 = 60_000
        let hour: Int64 = 3_600_000
        let day: Int64 = 86_400_000
        botRecords.segments += [
            BotSegment(
                id: "chat-atlas-topic-onboarding", botId: Self.atlasId, chatId: "chat-atlas-topic-onboarding",
                seq: 1, state: .closed, reason: .owner, openedAt: now - 2 * day - 2 * hour,
                closedAt: now - 2 * day + 10 * minute, firstAt: now - 2 * day - 2 * hour, lastAt: now - 2 * day,
                entries: 12, ownerMessages: 4, bytes: 32_000, title: "Onboarding pairing rewrite",
                summary:
                    "Outlined the new device pairing flow in ONBOARDING.md before pausing the rewrite so sync reliability could land first.",
                summaryState: .done, next: "chat-atlas"),
            BotSegment(
                id: "chat-atlas", botId: Self.atlasId, chatId: "chat-atlas", seq: 2, state: .open, reason: .owner,
                openedAt: now - 5 * hour, firstAt: now - 5 * hour, lastAt: now - 2 * minute, entries: 18,
                ownerMessages: 6, bytes: 54_000, title: "Sync test reliability", prev: "chat-atlas-topic-onboarding"),
            BotSegment(
                id: "chat-atlas-topic-auth", botId: Self.atlasId, chatId: "chat-atlas-topic-auth", seq: 3,
                state: .open, reason: .owner, openedAt: now - 45 * minute, firstAt: now - 44 * minute,
                lastAt: now - minute, entries: 4, ownerMessages: 2, bytes: 14_000, title: "Auth token refresh",
                worktreePath: "/Users/dev/.cypher/worktrees/cypher-auth-refresh"),
            BotSegment(
                id: "chat-atlas-topic-billing", botId: Self.atlasId, chatId: "chat-atlas-topic-billing", seq: 4,
                state: .open, reason: .owner, openedAt: now - 30 * minute, firstAt: now - 28 * minute,
                lastAt: now - 22 * minute, entries: 4, ownerMessages: 2, bytes: 12_000,
                title: "Billing CSV rounding"),
        ]
    }

    private static let topicSegments = #"""
        [
        {"id": "a1f0c3d2-0000-4000-8000-000000000001:1", "chatId": "a1f0c3d2-0000-4000-8000-000000000001", "seq": 1, "state": "closed", "reason": "migration", "openedAt": 1764230400000, "closedAt": 1764282600000, "range": {"from": "e-0001", "to": "e-0188"}, "firstAt": 1764231120000, "lastAt": 1764281100000, "entries": 188, "ownerMessages": 41, "bytes": 812000, "summary": "The workspace ran on one endless chat. We agreed to cut it into topics instead, each with its own room, and to keep an index on the registry so the phone and the desktop see the same list. Nothing was copied: the old doc is sealed and read as ranges.", "summaryState": "done"},
        {"id": "2c7b1a40-0000-4000-8000-000000000002", "chatId": "2c7b1a40-0000-4000-8000-000000000002", "seq": 2, "state": "closed", "reason": "idle", "openedAt": 1795856400000, "closedAt": 1795892400000, "firstAt": 1795857120000, "lastAt": 1795891200000, "entries": 86, "ownerMessages": 22, "bytes": 410000, "title": "话题卡片的安静版", "summary": "你决定把折叠的话题卡片改成安静的一版：一行日期和标题，两行摘要，再往下是你自己说过的决定。旧卡片把摘要压成三行，经常在半个词上截断，比如把“有两个 i”切开，中文里这件事更明显。我们先把四条规则写进 proto，再让桌面端和 iOS 端都按它们渲染，向量文件同时为两端作证。大小、时间和消息条数都移到展开后的那一行，因为它们是事后取证用的，决定才是会留下来的东西。", "summaryState": "done"},
        {"id": "3d8c2b50-0000-4000-8000-000000000003", "chatId": "3d8c2b50-0000-4000-8000-000000000003", "seq": 3, "state": "closed", "reason": "size", "openedAt": 1796113800000, "closedAt": 1796145000000, "firstAt": 1796114460000, "lastAt": 1796144520000, "entries": 142, "ownerMessages": 35, "bytes": 980000, "title": "Permissions that generalise", "summary": "A permission fix that names the phrase it saw is a fix for one report, not for the class. We moved the rules into a table both clients read, and every case the owner sent became a row in it rather than a branch in the code. The judge now answers from that table, so the desktop and the phone cannot drift apart.", "summaryState": "done"},
        {"id": "4e9d3c60-0000-4000-8000-000000000004", "chatId": "4e9d3c60-0000-4000-8000-000000000004", "seq": 4, "state": "closed", "reason": "owner", "openedAt": 1796288400000, "closedAt": 1796330700000, "firstAt": 1796288760000, "lastAt": 1796329860000, "entries": 203, "ownerMessages": 52, "bytes": 1430000, "title": "Durable Object cost", "summary": "The idle bill came almost entirely from alarms the rooms kept setting for themselves even while nobody was connected and from the heartbeat each device sent every thirty seconds regardless of whether anything had changed since the last one, which together kept every room warm around the clock. Four cuts measured locally take the idle charge down by about eighty-five percent.", "summaryState": "done"},
        {"id": "5f0e4d70-0000-4000-8000-000000000005", "chatId": "5f0e4d70-0000-4000-8000-000000000005", "seq": 5, "state": "closed", "reason": "idle", "openedAt": 1796378400000, "closedAt": 1796386800000, "firstAt": 1796378580000, "lastAt": 1796386260000, "entries": 24, "ownerMessages": 6, "bytes": 96000, "title": "Tidying the release notes", "summary": "We read through the notes for 0.4.11 and fixed the two lines that still named the old runtime. Nothing was decided here.", "summaryState": "done"},
        {"id": "60f15e80-0000-4000-8000-000000000006", "chatId": "60f15e80-0000-4000-8000-000000000006", "seq": 6, "state": "closed", "reason": "idle", "openedAt": 1796462100000, "closedAt": 1796514000000, "firstAt": 1796462520000, "lastAt": 1796512800000, "entries": 167, "ownerMessages": 44, "bytes": 1120000, "title": "Topic 6", "summary": "44 messages from you, 167 entries in all, from 09:22 to 23:20. The close pass could not reach a model, so this is the row's own account of the topic.", "summaryState": "fallback"},
        {"id": "71026f90-0000-4000-8000-000000000007", "chatId": "71026f90-0000-4000-8000-000000000007", "seq": 7, "state": "closed", "reason": "idle", "openedAt": 1796544000000, "closedAt": 1796563800000, "firstAt": 1796544240000, "lastAt": 1796562720000, "entries": 58, "ownerMessages": 15, "bytes": 320000, "summaryState": "pending"}
        ]
        """#

    private static let topicDecisions = #"""
        [
        {"id": "dec-1", "at": 1764237840000, "recordedAt": 1764237900000, "text": "Cut the old chat into ranges rather than copying it into new rooms.", "words": "don't copy anything — seal the old doc and read it as ranges, copying 4 MB per device is silly", "segmentId": "a1f0c3d2-0000-4000-8000-000000000001:1", "chatId": "a1f0c3d2-0000-4000-8000-000000000001"},
        {"id": "dec-2", "at": 1795858800000, "recordedAt": 1795858860000, "text": "卡片只留日期、标题、两行摘要和决定，大小和时间移到展开后。", "words": "卡片上别再写 14 messages 了，我要看的是决定；大小和时间放到展开里就行", "segmentId": "2c7b1a40-0000-4000-8000-000000000002", "chatId": "2c7b1a40-0000-4000-8000-000000000002"},
        {"id": "dec-3", "at": 1795879200000, "recordedAt": 1795879260000, "text": "摘要在整句处结束，不再按行数硬截。", "words": "摘要不要在词中间断开，宁可少写一句", "segmentId": "2c7b1a40-0000-4000-8000-000000000002", "chatId": "2c7b1a40-0000-4000-8000-000000000002"},
        {"id": "dec-4", "at": 1796115900000, "recordedAt": 1796115960000, "text": "Permission rules live in a shared table, never as per-phrase branches.", "words": "generalise it — I don't want a rule fitted to the two examples I sent you", "segmentId": "3d8c2b50-0000-4000-8000-000000000003", "chatId": "3d8c2b50-0000-4000-8000-000000000003"},
        {"id": "dec-5", "at": 1796124600000, "recordedAt": 1796124660000, "text": "A denied command is never retried verbatim; the agent asks instead.", "words": "if I say no, don't try the same line again — ask me", "segmentId": "3d8c2b50-0000-4000-8000-000000000003", "chatId": "3d8c2b50-0000-4000-8000-000000000003"},
        {"id": "dec-6", "at": 1796134500000, "recordedAt": 1796134560000, "text": "The vectors in protocol/vectors are the one source both clients test against.", "words": "两端必须读同一个 vector 文件，不然早晚又各写一套", "segmentId": "3d8c2b50-0000-4000-8000-000000000003", "chatId": "3d8c2b50-0000-4000-8000-000000000003"},
        {"id": "dec-7", "at": 1796137200000, "recordedAt": 1796137260000, "text": "UNDONE — Ask before every git fetch.", "words": "actually ask me before any git command", "segmentId": "3d8c2b50-0000-4000-8000-000000000003", "chatId": "3d8c2b50-0000-4000-8000-000000000003", "undo": {"undone": true, "at": 1796202000000}},
        {"id": "dec-8", "at": 1796139600000, "recordedAt": 1796139660000, "text": "SUPERSEDED — Keep the old three-line clamp for now.", "words": "先留着三行吧", "segmentId": "3d8c2b50-0000-4000-8000-000000000003", "chatId": "3d8c2b50-0000-4000-8000-000000000003", "supersededBy": "dec-9"},
        {"id": "dec-9", "at": 1796206200000, "recordedAt": 1796206260000, "text": "The clamp goes: two lines that end at a sentence.", "words": "三行那个就砍了吧，两行到整句就行", "segmentId": "3d8c2b50-0000-4000-8000-000000000003", "chatId": "3d8c2b50-0000-4000-8000-000000000003", "supersedes": ["dec-8"]},
        {"id": "dec-10", "at": 1796290200000, "recordedAt": 1796290260000, "text": "A room with nobody in it sets no alarm.", "words": "空房间就不要再设 alarm 了", "segmentId": "4e9d3c60-0000-4000-8000-000000000004", "chatId": "4e9d3c60-0000-4000-8000-000000000004"},
        {"id": "dec-11", "at": 1796295600000, "recordedAt": 1796295660000, "text": "Heartbeats carry only what changed.", "words": "heartbeat 只发变化的部分", "segmentId": "4e9d3c60-0000-4000-8000-000000000004", "chatId": "4e9d3c60-0000-4000-8000-000000000004"},
        {"id": "dec-12", "at": 1796304000000, "recordedAt": 1796304060000, "text": "The phone stops polling while it is in the background.", "words": "手机在后台就别轮询了", "segmentId": "4e9d3c60-0000-4000-8000-000000000004", "chatId": "4e9d3c60-0000-4000-8000-000000000004"},
        {"id": "dec-13", "at": 1796313900000, "recordedAt": 1796313960000, "text": "Cost goes in the weekly report, per room kind.", "words": "每周报告里按房间类型给我账单", "segmentId": "4e9d3c60-0000-4000-8000-000000000004", "chatId": "4e9d3c60-0000-4000-8000-000000000004"},
        {"id": "dec-14", "at": 1796326800000, "recordedAt": 1796326860000, "text": "Nothing ships to production without a measurement next to it.", "words": "没有实测数字就先别上生产", "segmentId": "4e9d3c60-0000-4000-8000-000000000004", "chatId": "4e9d3c60-0000-4000-8000-000000000004"},
        {"id": "dec-20", "at": 1796505000000, "recordedAt": 1796505060000, "text": "A failed close pass keeps the topic's own account and offers to try again.", "words": "总结失败就先放着，给我一个重试的按钮", "segmentId": "60f15e80-0000-4000-8000-000000000006", "chatId": "60f15e80-0000-4000-8000-000000000006"}
        ]
        """#
}

/// A `botSegments` row as the demo writes it down: no workspace yet.
private struct DemoTopic: Decodable {
    var id: String
    var chatId: String
    var seq: Int
    var state: SegmentState
    var reason: SegmentReason
    var openedAt: Int64
    var closedAt: Int64?
    var range: SegmentRange?
    var firstAt: Int64?
    var lastAt: Int64?
    var entries: Int
    var ownerMessages: Int
    var bytes: Int64
    var title: String?
    var summary: String?
    var summaryState: SummaryState

    func row(botId: String, shift: Int64) -> BotSegment {
        BotSegment(
            id: id, botId: botId, chatId: chatId, seq: seq, state: state, reason: reason,
            openedAt: openedAt + shift, closedAt: closedAt.map { $0 + shift }, range: range,
            firstAt: firstAt.map { $0 + shift }, lastAt: lastAt.map { $0 + shift }, entries: entries,
            ownerMessages: ownerMessages, bytes: bytes, title: title, summary: summary, summaryState: summaryState)
    }
}

/// A `botDecisions` row as the demo writes it down.
private struct DemoDecision: Decodable {
    var id: String
    var at: Int64
    var recordedAt: Int64
    var text: String
    var words: String
    var segmentId: String
    var chatId: String
    var supersedes: [String]?
    var supersededBy: String?
    var undo: DecisionUndo?

    func row(botId: String, shift: Int64) -> TopicDecision {
        TopicDecision(
            id: id, botId: botId, at: at + shift, recordedAt: recordedAt + shift, text: text, words: words,
            segmentId: segmentId, chatId: chatId, supersedes: supersedes ?? [], supersededBy: supersededBy,
            undo: undo.map { DecisionUndo(undone: $0.undone, at: $0.at + shift) })
    }
}
