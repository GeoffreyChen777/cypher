// Scroll-performance benchmark and root-cause regression suite for iOS History:
// - `WorkspaceData.historyVersion` / `historySnapshot()` observation isolation
// - `TopicPlainSummaryCache` & `topicPlainParagraphPreview` bounded caching + parity
// - `HistoryProjectionMemo` O(1) hits & flattened Topic -> Work row parity
// - `WorkspaceSidebarBoard.executedWorkCountsByChat` O(W) precomputation
// - `HostedWindow` continuous DOWN+UP scroll benchmarks (Phone, GlassPanel, All Work, TopicLead)
// - Optional snapshot capture when `TEST_RUNNER_HISTORY_SNAPSHOT_DIR` is set

import Foundation
import Observation
import SwiftUI
import UIKit
import XCTest
import os
@testable import Cypher

@MainActor
final class HistoryScrollPerformanceTests: XCTestCase {
    private static let botId = "bot-history-bench"
    private static let baseAt: Int64 = 1_765_000_000_000

    // MARK: - Fixture Builders

    /// Builds a realistic heavy workspace History dataset:
    /// - 80 archived topics with 900–1,500 char Chinese+Markdown summaries
    /// - 3 open topics (2 with spawned works)
    /// - 120 `BotWork` items distributed 0–10 works per topic (bimodal heights)
    private func makeHeavyHistoryModel(includeRunningWorks: Bool = true) throws -> (
        model: AppModel, demo: DemoDataset, bot: Bot, segments: [BotSegment], works: [BotWork]
    ) {
        let model = AppModel()
        model.enterDemoMode()
        let demo = try XCTUnwrap(model.demo)

        let now = Self.baseAt + 86_400_000 * 30
        var segments: [BotSegment] = []
        var works: [BotWork] = []
        var chats: [Chat] = []

        var prevId: String? = nil
        for ix in 1...80 {
            let id = "\(Self.botId)-arch-\(ix)"
            let openedAt = Self.baseAt + Int64(ix) * 7_200_000
            let closedAt = openedAt + 3_600_000
            let summary = Self.realisticChineseMarkdownSummary(index: ix)
            let seg = BotSegment(
                id: id,
                botId: Self.botId,
                chatId: id,
                seq: ix,
                state: .closed,
                reason: ix == 1 ? .first : .owner,
                openedAt: openedAt,
                closedAt: closedAt,
                firstAt: openedAt + 1_000,
                lastAt: closedAt - 1_000,
                entries: 28 + (ix % 15),
                ownerMessages: 9 + (ix % 6),
                bytes: Int64(42_000 + ix * 512),
                title: "归档话题 \(ix)：iOS 历史列表滚动与渲染排查（批次 #\(ix)）",
                summary: summary,
                summaryState: .done,
                prev: prevId,
                next: nil)
            segments.append(seg)
            prevId = id
        }

        var openChatIds: [String] = []
        for ix in 1...3 {
            let id = "\(Self.botId)-open-\(ix)"
            let openedAt = Self.baseAt + Int64(80 + ix) * 7_200_000
            openChatIds.append(id)
            segments.append(
                BotSegment(
                    id: id,
                    botId: Self.botId,
                    chatId: id,
                    seq: 80 + ix,
                    state: .open,
                    reason: .owner,
                    openedAt: openedAt,
                    firstAt: openedAt + 1_000,
                    lastAt: openedAt + 300_000,
                    entries: 12,
                    ownerMessages: 4,
                    bytes: Int64(16_000),
                    title: "进行中话题 \(ix)：桌面与移动端性能基准对齐",
                    prev: prevId))
            chats.append(
                Chat(
                    id: id,
                    deviceId: "dev-mac",
                    title: "进行中话题 \(ix)",
                    archived: false,
                    cwd: "/tmp/history-bench",
                    branch: "main",
                    config: ChatConfig(
                        harness: "pi", model: HarnessCatalog.demoModels.first?.id, sandbox: "workspace-write"),
                    lastMessageAt: now - Int64(ix * 60_000),
                    createdAt: openedAt,
                    spaceId: nil,
                    lastSeenAt: now,
                    bot: BotChatMarker(botId: Self.botId, origin: .owner, thread: .main)))
        }

        // Distribute 120 works across topics (0–10 works/topic).
        var distribution: [(chatId: String, baseTs: Int64, count: Int, allowRunning: Bool)] = []
        for idx in 0..<5 {
            let seg = segments[79 - idx * 3]
            distribution.append((seg.chatId, seg.closedAt ?? seg.openedAt, 10, false))
        }
        for idx in 0..<5 {
            let seg = segments[78 - idx * 4]
            distribution.append((seg.chatId, seg.closedAt ?? seg.openedAt, 6, false))
        }
        for idx in 0..<10 {
            let seg = segments[77 - idx * 5]
            distribution.append((seg.chatId, seg.closedAt ?? seg.openedAt, 3, false))
        }
        for idx in 0..<6 {
            let seg = segments[76 - idx * 7]
            distribution.append((seg.chatId, seg.closedAt ?? seg.openedAt, 1, false))
        }
        distribution.append((openChatIds[0], now - 120_000, 2, includeRunningWorks))
        distribution.append((openChatIds[1], now - 240_000, 2, false))

        var workSeq = 0
        for bucket in distribution {
            for k in 0..<bucket.count {
                workSeq += 1
                let isRunning = bucket.allowRunning && k == 0
                let kind: WorkKind = workSeq.isMultiple(of: 2) ? .delegate : .orchestrate
                let state: WorkState =
                    if isRunning {
                        .running
                    } else if workSeq.isMultiple(of: 11) {
                        .failed
                    } else if workSeq.isMultiple(of: 17) {
                        .stopped
                    } else {
                        .done
                    }
                let created = bucket.baseTs - Int64((bucket.count - k) * 90_000)
                let ended: Int64? = isRunning ? nil : created + 45_000
                let steps: [WorkStep] =
                    kind == .delegate
                    ? [
                        WorkStep(
                            id: "s1", title: "执行单任务验证 #\(workSeq)",
                            state: isRunning ? .running : .done)
                    ]
                    : [
                        WorkStep(id: "s1", title: "基线采样与定位 #\(workSeq)", state: .done),
                        WorkStep(id: "s2", title: "机制修复与回归 #\(workSeq)", state: isRunning ? .running : .done),
                        WorkStep(id: "s3", title: "全量单测验收 #\(workSeq)", state: isRunning ? .pending : .done),
                    ]
                works.append(
                    BotWork(
                        id: "work-\(workSeq)",
                        botId: Self.botId,
                        title: "任务 #\(workSeq)：\(kind == .delegate ? "定向排查" : "多步编排") iOS History 滚动与缓存优化",
                        instruction: "Analyze History scrolling performance and verify parity for batch \(workSeq).",
                        summary: "验证列表虚拟化、缓存命中与主线程帧耗时（批次 \(workSeq)）。",
                        steps: steps,
                        state: state,
                        chatId: bucket.chatId,
                        createdAt: created,
                        startedAt: created + 1_000,
                        endedAt: ended,
                        result: isRunning ? nil : "已完成批次 \(workSeq) 验证，确认数据一致。",
                        lastSeenAt: ended,
                        kind: kind))
            }
        }
        XCTAssertEqual(works.count, 120)

        let bot = Bot(
            id: Self.botId,
            name: "History Bench",
            hostDeviceId: "dev-mac",
            chatId: openChatIds[0],
            createdAt: Self.baseAt - 86_400_000)
        demo.bots.append(bot)
        demo.chats.append(contentsOf: chats)
        var records = demo.botRecords
        records.segments.append(contentsOf: segments)
        records.work.append(contentsOf: works)
        demo.botRecords = records
        model.focusedTopicChatByBot[Self.botId] = openChatIds[0]

        return (model, demo, bot, segments, works)
    }

    private static func realisticChineseMarkdownSummary(index ix: Int) -> String {
        let variant = ix % 3
        let head = """
            ### \(ix). 共享缓存、`HistorySearchView` 与列表虚拟化排查（批次 #\(ix)）

            在 **iPhone** 与 **iPhone Duo** 模拟器上复现了 `HistorySearchView` 上下滚动偶发掉帧的问题。核心原因集中在三个方面：
            1. **行内同步解析**：每次 cell 滑入或复用时在 `historyTopicCardRow` 里直接执行 `singleLine(topicPlainParagraph(summary))`，并且把超过 1,000 字的完整纯文本直接交给 `Text(...).lineLimit(2)` 做 CoreText 排版，导致单帧文本整形开销放大；参考 [设计说明](https://example.com/docs/history-\(ix)) 与 `apps/ios/Cypher/Bots/Chat/HistorySearchView.swift`。
            2. **变高大单元格与线性扫描**：单条 Topic 行把 `0–10` 个嵌套 `BotWork` 塞进同一个 `UICollectionViewListCell`，高度在 `75pt` 到 `680pt` 间剧烈跳变；同时在渲染期间反复调用 `segments.first { $0.id == id }` 与 `model.data?.work(id: $0)` 进行 `O(S)` / `O(k * W)` 线性扫描，向上回滚时 self-sizing 容易出现抖动。
            3. **过宽观察订阅与毫秒级刷新**：读取 `model.focusedTopicChatId(for: bot)` 间接订阅了 `workspace.chats`，读取 `model.botRecords` 订阅了 `botActivity`、`botRoutines`、`botDecisions` 等无关记录；每次刷新都取新的 `nowMs()`，导致可见行全部失配重算。

            | 指标 | 现状 | 目标 |
            | --- | --- | --- |
            | 摘要长度 | 950–1,400 字 | 缓存 + 安全截断 |
            | 行高变化 | 75–680 pt | 扁平化均高虚拟行 |
            | 外部写入失效 | 每次全量重算 | 0 次无关失效 |

            - 已核对 `protocol/vectors/workspace-topics-v1.json` 与 `work-v2-v1.json` 边界约束；
            - 保留所有 `history-archived-*`、`history-topic-work-*`、`history-work-*` 无障碍标识与跳转逻辑。

            > 备注 #\(ix)：请确保明暗主题、phone `insetGrouped` 以及 tablet/Duo `hostedInGlassPanel` 下的分隔线与缩进导轨视觉一致。
            """
        if variant == 0 {
            return head
        } else if variant == 1 {
            return head
                + "\n\n补充记录（批次 #\(ix)）：本轮还检查了 `TopicAbstractLayout.lines` 在冷缓存下连续创建 `NSTextStorage`、`NSLayoutManager`、`NSTextContainer` 与 `UIFont(name:)` 的开销，以及 `WorkspaceSidebarBoard` 展开 History 卡片时的二次过滤排序问题。"
        } else {
            return head
                + "\n\n```swift\n// batch-\(ix)\nlet key = HistoryKey(botId: bot.id, version: version)\n```\n\n最终结论：统一通过版本号隔离、分钟级时间分桶与不可变 Equatable 行模型消除主线程卡顿（记录编号 #\(ix)）。"
        }
    }

    // MARK: - CADisplayLink Scroll Driver

    private struct ScrollPassMetrics {
        let direction: String
        let frames: Int
        let p50Ms: Double
        let p95Ms: Double
        let maxMs: Double
        let dropped16ms: Int
        let dropped8ms: Int
        let hitchMs: Double
        let totalWallMs: Double
        let hitTimeout: Bool
    }

    private struct ScrollBenchResult {
        let down: ScrollPassMetrics
        let up: ScrollPassMetrics
        let contentHeight: CGFloat
        let viewportHeight: CGFloat

        func summary(_ label: String) -> String {
            String(
                format:
                    "[HistoryBench:%@] content=%.0fpt viewport=%.0fpt | "
                    + "DOWN(n=%d p50=%.2fms p95=%.2fms max=%.2fms >16.7ms=%d >8.3ms=%d hitch=%.1fms wall=%.0fms%@) | "
                    + "UP(n=%d p50=%.2fms p95=%.2fms max=%.2fms >16.7ms=%d >8.3ms=%d hitch=%.1fms wall=%.0fms%@)",
                label, contentHeight, viewportHeight,
                down.frames, down.p50Ms, down.p95Ms, down.maxMs, down.dropped16ms, down.dropped8ms, down.hitchMs,
                down.totalWallMs, down.hitTimeout ? " TIMEOUT" : "",
                up.frames, up.p50Ms, up.p95Ms, up.maxMs, up.dropped16ms, up.dropped8ms, up.hitchMs, up.totalWallMs,
                up.hitTimeout ? " TIMEOUT" : "")
        }
    }

    private func findPrimaryScrollView(in root: UIView) -> UIScrollView? {
        var all: [UIScrollView] = []
        func collect(_ view: UIView) {
            if let sv = view as? UIScrollView, !(sv is UITextView) {
                all.append(sv)
            }
            for sub in view.subviews {
                collect(sub)
            }
        }
        collect(root)
        if let cv = all.first(where: { $0 is UICollectionView && $0.bounds.height > 150 }) {
            return cv
        }
        return
            all
            .filter { $0.bounds.height > 150 }
            .max { $0.contentSize.height < $1.contentSize.height }
    }

    private func driveContinuousScroll(
        scrollView: UIScrollView,
        stepPoints: CGFloat = 150,
        maxStepsPerPass: Int = 110,
        onTick: (@MainActor (Int) -> Void)? = nil
    ) async -> ScrollBenchResult {
        func runPass(direction: String, goingDown: Bool) async -> ScrollPassMetrics {
            let driver = ScrollDisplayDriver(
                scrollView: scrollView,
                stepPoints: stepPoints,
                goingDown: goingDown,
                maxSteps: maxStepsPerPass,
                onTick: onTick)
            let samples = await driver.run()
            let sorted = samples.frameDeltasMs.sorted()
            func pct(_ p: Double) -> Double {
                guard !sorted.isEmpty else { return 0 }
                let idx = min(sorted.count - 1, max(0, Int(Double(sorted.count - 1) * p)))
                return sorted[idx]
            }
            let dropped16 = samples.frameDeltasMs.filter { $0 > 16.7 }.count
            let dropped8 = samples.frameDeltasMs.filter { $0 > 8.33 }.count
            let hitch = samples.frameDeltasMs.reduce(0.0) { $0 + max(0.0, $1 - 16.67) }
            return ScrollPassMetrics(
                direction: direction,
                frames: samples.frameDeltasMs.count,
                p50Ms: pct(0.50),
                p95Ms: pct(0.95),
                maxMs: sorted.last ?? 0,
                dropped16ms: dropped16,
                dropped8ms: dropped8,
                hitchMs: hitch,
                totalWallMs: samples.totalWallMs,
                hitTimeout: samples.hitTimeout)
        }

        let down = await runPass(direction: "DOWN", goingDown: true)
        await nextFrames(3)
        let up = await runPass(direction: "UP", goingDown: false)
        return ScrollBenchResult(
            down: down,
            up: up,
            contentHeight: scrollView.contentSize.height,
            viewportHeight: scrollView.bounds.height)
    }

    private func injectUnrelatedChurn(demo: DemoDataset, tick: Int) {
        if let idx = demo.chats.firstIndex(where: { $0.id == "chat-veil" }) {
            var updated = demo.chats
            updated[idx].lastMessageAt = Self.baseAt + Int64(tick) * 1_000
            updated[idx].lastMessagePreview = "Background stream chunk #\(tick)"
            demo.chats = updated
        }
        var records = demo.botRecords
        records.activity.append(
            BotActivity(
                id: "act-churn-\(tick)",
                botId: Self.botId,
                at: Self.baseAt + Int64(tick) * 1_000,
                kind: .other,
                text: "Background activity tick \(tick)"))
        demo.botRecords = records
    }

    // MARK: - Mechanism Regression Tests

    func testHistoryVersionIsolationAcrossWorkspaceStoreAndDemoDataset() throws {
        // 1. Live WorkspaceStore: historySnapshot() subscribes ONLY to historyVersion
        // (botSegments + botWork), never chats/sessions/botActivity/botRoutines/botApprovals/botDecisions/focus.
        let doc = RegistryDoc(deviceId: "ios-phone")
        doc.write(
            kind: "chats", id: "c-topic", op: .upsert,
            set: [
                "id": .string("c-topic"), "deviceId": .string("mac-1"),
                "archived": .bool(false), "createdAt": .int(1_000),
            ])
        doc.write(
            kind: "chats", id: "c-other", op: .upsert,
            set: [
                "id": .string("c-other"), "deviceId": .string("mac-1"),
                "archived": .bool(false), "createdAt": .int(1_000),
            ])
        doc.write(
            kind: "bots", id: "b1", op: .upsert,
            set: [
                "id": .string("b1"), "name": .string("Atlas"),
                "hostDeviceId": .string("mac-1"), "chatId": .string("c-topic"), "createdAt": .int(1_000),
            ])
        doc.write(
            kind: "botSegments", id: "seg-1", op: .upsert,
            set: [
                "id": .string("seg-1"), "botId": .string("b1"), "chatId": .string("c-topic"),
                "seq": .int(1), "state": .string("open"), "reason": .string("first"), "openedAt": .int(1_000),
            ])
        let cfg = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:9")!, mode: .dev,
            userId: "u-iso", orgId: "o-iso", deviceId: "ios-phone", deviceName: "Phone", devBearer: "t")
        let ws = WorkspaceStore(
            config: cfg, initialDocument: doc, transport: FakeWebSocketTransport(), clock: ManualRoomClock())
        let model = AppModel()
        model.workspace = ws
        model.focusedTopicChatByBot["b1"] = "c-topic"

        func tracksHistoryInvalidation(_ mutate: () -> Void) -> Bool {
            let fired = OSAllocatedUnfairLock(initialState: false)
            withObservationTracking {
                _ = model.data?.historySnapshot()
            } onChange: {
                fired.withLock { $0 = true }
            }
            mutate()
            return fired.withLock { $0 }
        }

        let initialVersion = ws.historyVersion
        XCTAssertFalse(
            tracksHistoryInvalidation {
                doc.write(kind: "chats", id: "c-other", op: .update, set: ["lastMessageAt": .int(9_999)])
                ws.project()
            }, "chats updates must not invalidate History")
        XCTAssertFalse(
            tracksHistoryInvalidation {
                doc.write(
                    kind: "sessions", id: "c-other", op: .upsert,
                    set: [
                        "chatId": .string("c-other"), "deviceId": .string("mac-1"),
                        "status": .string("working"), "updatedAt": .int(9_999),
                    ])
                ws.project()
            }, "sessions updates must not invalidate History")
        XCTAssertFalse(
            tracksHistoryInvalidation {
                doc.write(
                    kind: "botActivity", id: "a1", op: .upsert,
                    set: [
                        "id": .string("a1"), "botId": .string("b1"),
                        "at": .int(2_000), "kind": .string("other"), "text": .string("ping"),
                    ])
                ws.project()
            }, "botActivity updates must not invalidate History")
        XCTAssertFalse(
            tracksHistoryInvalidation {
                doc.write(
                    kind: "botRoutines", id: "r1", op: .upsert,
                    set: [
                        "id": .string("r1"), "botId": .string("b1"), "name": .string("R"),
                        "prompt": .string("p"), "schedule": .object(["kind": .string("manual")]),
                        "enabled": .bool(true), "createdAt": .int(1_000), "updatedAt": .int(1_000),
                    ])
                ws.project()
            }, "botRoutines updates must not invalidate History")
        XCTAssertFalse(
            tracksHistoryInvalidation {
                doc.write(
                    kind: "botDecisions", id: "d1", op: .upsert,
                    set: [
                        "id": .string("d1"), "botId": .string("b1"), "at": .int(2_000),
                        "recordedAt": .int(2_000), "text": .string("D"), "words": .string("W"),
                        "segmentId": .string("seg-1"), "chatId": .string("c-topic"),
                    ])
                ws.project()
            }, "botDecisions updates must not invalidate History")
        XCTAssertFalse(
            tracksHistoryInvalidation {
                model.focusedTopicChatByBot["b1"] = "c-other"
            }, "focusedTopicChatByBot updates must not invalidate browse History")
        XCTAssertEqual(ws.historyVersion, initialVersion)

        // Mutating botSegments MUST invalidate and update snapshot.
        XCTAssertTrue(
            tracksHistoryInvalidation {
                doc.write(
                    kind: "botSegments", id: "seg-2", op: .upsert,
                    set: [
                        "id": .string("seg-2"), "botId": .string("b1"), "chatId": .string("c-other"),
                        "seq": .int(2), "state": .string("closed"), "reason": .string("owner"),
                        "openedAt": .int(2_000), "closedAt": .int(3_000),
                    ])
                ws.project()
            }, "botSegments updates must invalidate History")
        let afterSegVersion = ws.historyVersion
        XCTAssertGreaterThan(afterSegVersion, initialVersion)
        XCTAssertEqual(ws.historySnapshot().segments.count, 2)

        // Mutating botWork MUST invalidate and update snapshot.
        XCTAssertTrue(
            tracksHistoryInvalidation {
                doc.write(
                    kind: "botWork", id: "w1", op: .upsert,
                    set: [
                        "id": .string("w1"), "botId": .string("b1"), "title": .string("Check"),
                        "state": .string("done"), "chatId": .string("c-topic"), "createdAt": .int(2_000),
                    ])
                ws.project()
            }, "botWork updates must invalidate History")
        XCTAssertGreaterThan(ws.historyVersion, afterSegVersion)
        XCTAssertEqual(ws.historySnapshot().work.count, 1)

        // 2. DemoDataset mirrors the same isolation.
        let (demoModel, demo, _, _, _) = try makeHeavyHistoryModel()
        let demoStartVersion = demo.historyVersion
        let demoUnrelatedFired = OSAllocatedUnfairLock(initialState: false)
        withObservationTracking {
            _ = demoModel.data?.historySnapshot()
        } onChange: {
            demoUnrelatedFired.withLock { $0 = true }
        }
        injectUnrelatedChurn(demo: demo, tick: 1)
        XCTAssertFalse(demoUnrelatedFired.withLock { $0 })
        XCTAssertEqual(demo.historyVersion, demoStartVersion)
    }

    func testTopicPlainSummaryCacheAndHistoryProjectionMemoCaching() throws {
        let summaryCache = TopicPlainSummaryCache(maxEntries: 6)
        let memo = HistoryProjectionMemo(summaryCache: summaryCache)

        // Summary cache hits on identical input and stays bounded on eviction.
        let longSummary = Self.realisticChineseMarkdownSummary(index: 1)
        let firstPreview = try XCTUnwrap(summaryCache.preview(for: longSummary))
        let secondPreview = try XCTUnwrap(summaryCache.preview(for: "  \(longSummary)\n "))
        XCTAssertEqual(firstPreview, secondPreview)
        XCTAssertEqual(summaryCache.builds, 1)
        XCTAssertNil(summaryCache.preview(for: "   \n  "))

        // Bounded preview must strictly match prefix of topicPlainParagraph across shared vectors.
        let vectorURL = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/workspace-topics-v1.json")
        let vector = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: vectorURL)) as? [String: Any])
        let cases = try XCTUnwrap(vector["summaryAbstract"] as? [[String: Any]])
        for item in cases {
            guard let summary = item["summary"] as? String else { continue }
            let full = topicPlainParagraph(summary)
            let preview = topicPlainParagraphPreview(summary, maxColumns: TopicPlainSummaryCache.previewMaxColumns)
            if preview != full {
                XCTAssertTrue(preview.hasSuffix("…"))
                let body = String(preview.dropLast())
                XCTAssertTrue(full.hasPrefix(body), "Preview must be a strict prefix of topicPlainParagraph")
            }
        }

        for ix in 0..<20 {
            _ = summaryCache.preview(for: "Summary \(ix)")
        }
        XCTAssertLessThanOrEqual(summaryCache.count, 6)

        // Projection memo O(1) hit within same minute bucket & invalidation on version / minute / query.
        let (_, _, bot, segments, works) = try makeHeavyHistoryModel()
        let snap1 = HistoryRecordsSnapshot(version: 10, segments: segments, work: works)
        let t0: Int64 = 1_767_600_010_000  // minute bucket M
        let tSameMinute: Int64 = t0 + 15_000
        let tNextMinute: Int64 = t0 + 60_000
        let zone = TimeZone(secondsFromGMT: 0)!

        let rowsA = memo.browseTopicRows(
            botId: bot.id, snapshot: snap1, now: t0, zone: zone, usesNavigationLink: false)
        let rowsB = memo.browseTopicRows(
            botId: bot.id, snapshot: snap1, now: tSameMinute, zone: zone, usesNavigationLink: false)
        XCTAssertEqual(rowsA, rowsB)
        XCTAssertEqual(memo.browseBuilds, 1)

        _ = memo.browseTopicRows(
            botId: bot.id, snapshot: snap1, now: tNextMinute, zone: zone, usesNavigationLink: false)
        XCTAssertEqual(memo.browseBuilds, 2)

        let snap2 = HistoryRecordsSnapshot(version: 11, segments: segments, work: works)
        _ = memo.browseTopicRows(
            botId: bot.id, snapshot: snap2, now: tNextMinute, zone: zone, usesNavigationLink: false)
        XCTAssertEqual(memo.browseBuilds, 3)

        let allA = memo.allWorkRows(botId: bot.id, query: "", snapshot: snap1, now: t0, usesNavigationLink: false)
        let allB = memo.allWorkRows(
            botId: bot.id, query: "", snapshot: snap1, now: tSameMinute, usesNavigationLink: false)
        XCTAssertEqual(allA, allB)
        XCTAssertEqual(memo.allWorkBuilds, 1)
        _ = memo.allWorkRows(botId: bot.id, query: "批次", snapshot: snap1, now: tSameMinute, usesNavigationLink: false)
        XCTAssertEqual(memo.allWorkBuilds, 2)
    }

    func testFlattenedHistoryRowsParityWithReferenceProjections() throws {
        let (_, demo, bot, segments, works) = try makeHeavyHistoryModel()
        let now = Self.baseAt + 86_400_000 * 30
        let zone = TimeZone(secondsFromGMT: 0)!
        let cache = TopicPlainSummaryCache(maxEntries: 256)

        // 1. Browse Topics tab parity (order, open topics with works, nested work order, rail flags, a11y IDs).
        let expectedCards = historyTopicCards(works: works, segments: segments, botId: bot.id) { seg in
            TopicDates.card(at: seg.closedAt ?? seg.lastAt ?? seg.openedAt, now: now, zone: zone)
        }
        let flattened = HistoryProjectionMemo.buildBrowseTopicRows(
            botId: bot.id, segments: segments, works: works, now: now, zone: zone,
            usesNavigationLink: false, summaryCache: cache)

        var reconstructed: [(cardId: String, topicChatId: String, topicOpen: Bool, workIds: [String])] = []
        for row in flattened {
            switch row {
            case .topicHeader(let header):
                XCTAssertEqual(header.accessibilityId, "history-archived-\(header.segmentId ?? header.topicChatId)")
                reconstructed.append((header.id, header.topicChatId, header.topicOpen, []))
            case .topicWork(let work):
                XCTAssertFalse(reconstructed.isEmpty)
                reconstructed[reconstructed.count - 1].workIds.append(work.workId)
            }
        }
        XCTAssertEqual(reconstructed.map(\.cardId), expectedCards.map(\.id))
        XCTAssertEqual(reconstructed.map(\.topicChatId), expectedCards.map(\.topicChatId))
        XCTAssertEqual(reconstructed.map(\.topicOpen), expectedCards.map(\.topicOpen))
        for (got, exp) in zip(reconstructed, expectedCards) {
            XCTAssertEqual(got.workIds, exp.workIds, "Nested work order must match for \(exp.id)")
        }

        // Verify rail boundary flags (hasChildren, isFirstChild, isLastChild, hideTopSeparator).
        for idx in flattened.indices {
            switch flattened[idx] {
            case .topicHeader(let header):
                let nextIsWork: Bool =
                    if idx + 1 < flattened.count, case .topicWork = flattened[idx + 1] { true } else { false }
                XCTAssertEqual(header.hasChildren, nextIsWork)
            case .topicWork(let work):
                let prevIsHeader: Bool =
                    if idx > 0, case .topicHeader = flattened[idx - 1] { true } else { false }
                let nextIsWork: Bool =
                    if idx + 1 < flattened.count, case .topicWork = flattened[idx + 1] { true } else { false }
                XCTAssertEqual(work.isFirstChild, prevIsHeader)
                XCTAssertEqual(work.isLastChild, !nextIsWork)
                XCTAssertTrue(work.hideTopSeparator)
            }
        }

        // 2. All Work tab parity.
        let expectedAllWork = allWorkEntries(works: works, segments: segments, botId: bot.id)
        let builtAllWork = HistoryProjectionMemo.buildAllWorkRows(
            botId: bot.id, query: "", segments: segments, works: works, now: now, usesNavigationLink: false)
        XCTAssertEqual(builtAllWork.map(\.workId), expectedAllWork.map(\.workId))

        // 3. Offline search fallback parity.
        let query = "批次"
        let expectedLocal = TopicHitGroup.localMatches(segments, botId: bot.id, query: query)
        let expectedGroups = topicWorkGroups(
            works: works, segments: segments, botId: bot.id, query: query, includeCancelled: false)
        let localChats = Set(expectedLocal.map(\.chatId))
        let expectedExtra = expectedGroups.filter { !localChats.contains($0.topicChatId) }
        let offlineRows = HistoryProjectionMemo.buildOfflineSearchRows(
            botId: bot.id, query: query, segments: segments, works: works, now: now, usesNavigationLink: false)
        let offlineHeaders = offlineRows.compactMap { row -> HistoryTopicHeaderRowModel? in
            if case .topicHeader(let h) = row { return h }
            return nil
        }
        XCTAssertEqual(offlineHeaders.count, expectedLocal.count + expectedExtra.count)

        // 4. Sidebar executed work counts parity.
        let counts = WorkspaceSidebarBoard.executedWorkCountsByChat(works: demo.botRecords.work)
        for seg in segments where seg.state != .open {
            XCTAssertEqual(counts[seg.chatId] ?? 0, demo.executedWorks(in: seg.chatId).count)
        }
    }

    // MARK: - Benchmarks

    func testHistoryPhoneScrollBenchmark() async throws {
        TopicPlainSummaryCache.shared.removeAll()

        let (modelIdle, _, botIdle, _, _) = try makeHeavyHistoryModel()
        let hostedIdle = try HostedWindow(
            HistorySearchView(bot: botIdle, onOpenWork: { _ in }) { _ in }
                .environment(modelIdle),
            frame: CGRect(x: 0, y: 0, width: 393, height: 852))
        defer { hostedIdle.close() }

        var scrollIdle: UIScrollView?
        try await waitUntil("phone History List ready") {
            if let sv = self.findPrimaryScrollView(in: hostedIdle.window), sv.contentSize.height > 1500 {
                scrollIdle = sv
                return true
            }
            return false
        }
        await nextFrames(4)
        let resIdle = await driveContinuousScroll(scrollView: try XCTUnwrap(scrollIdle))
        print(resIdle.summary("Phone-Idle"))
        fflush(stdout)

        let (modelNoRun, _, botNoRun, _, _) = try makeHeavyHistoryModel(includeRunningWorks: false)
        let hostedNoRun = try HostedWindow(
            HistorySearchView(bot: botNoRun, onOpenWork: { _ in }) { _ in }
                .environment(modelNoRun),
            frame: CGRect(x: 0, y: 0, width: 393, height: 852))
        defer { hostedNoRun.close() }
        var scrollNoRun: UIScrollView?
        try await waitUntil("phone History List (no-running) ready") {
            if let sv = self.findPrimaryScrollView(in: hostedNoRun.window), sv.contentSize.height > 1500 {
                scrollNoRun = sv
                return true
            }
            return false
        }
        await nextFrames(4)
        let resNoRun = await driveContinuousScroll(scrollView: try XCTUnwrap(scrollNoRun))
        print(resNoRun.summary("Phone-Idle-NoRunning"))
        fflush(stdout)

        let (modelChurn, demoChurn, botChurn, _, _) = try makeHeavyHistoryModel()
        let hostedChurn = try HostedWindow(
            HistorySearchView(bot: botChurn, onOpenWork: { _ in }) { _ in }
                .environment(modelChurn),
            frame: CGRect(x: 0, y: 0, width: 393, height: 852))
        defer { hostedChurn.close() }

        var scrollChurn: UIScrollView?
        try await waitUntil("phone History List (churn) ready") {
            if let sv = self.findPrimaryScrollView(in: hostedChurn.window), sv.contentSize.height > 1500 {
                scrollChurn = sv
                return true
            }
            return false
        }
        await nextFrames(4)
        let resChurn = await driveContinuousScroll(scrollView: try XCTUnwrap(scrollChurn)) { tick in
            if tick.isMultiple(of: 3) {
                self.injectUnrelatedChurn(demo: demoChurn, tick: tick)
            }
        }
        print(resChurn.summary("Phone-Churn"))
        fflush(stdout)

        XCTAssertGreaterThan(resIdle.contentHeight, 2000)
        XCTAssertGreaterThan(resChurn.contentHeight, 2000)
        // Regression guards: churn must not degrade scrolling into multi-second stalls
        // (generous ceiling for shared CI simulator VMs; strict isolation is asserted
        // deterministically in testHistoryVersionIsolationAcrossWorkspaceStoreAndDemoDataset).
        XCTAssertFalse(resChurn.down.hitTimeout)
        XCTAssertFalse(resChurn.up.hitTimeout)
        XCTAssertLessThan(resChurn.down.p50Ms, 80.0)
        XCTAssertLessThan(resChurn.up.p50Ms, 80.0)
    }

    func testHistoryGlassPanelScrollBenchmark() async throws {
        let (modelIdle, _, botIdle, _, _) = try makeHeavyHistoryModel()
        let hostedIdle = try HostedWindow(
            HistorySearchView(bot: botIdle, onClose: {}, onOpenWork: { _ in }) { _ in }
                .environment(modelIdle)
                .environment(\.hostedInGlassPanel, true)
                .background(Theme.bg),
            frame: CGRect(x: 0, y: 0, width: 380, height: 820))
        defer { hostedIdle.close() }

        var scrollIdle: UIScrollView?
        try await waitUntil("glass panel History List ready") {
            if let sv = self.findPrimaryScrollView(in: hostedIdle.window), sv.contentSize.height > 1500 {
                scrollIdle = sv
                return true
            }
            return false
        }
        await nextFrames(4)
        let resIdle = await driveContinuousScroll(scrollView: try XCTUnwrap(scrollIdle))
        print(resIdle.summary("GlassPanel-Idle"))
        fflush(stdout)

        let (modelChurn, demoChurn, botChurn, _, _) = try makeHeavyHistoryModel()
        let hostedChurn = try HostedWindow(
            HistorySearchView(bot: botChurn, onClose: {}, onOpenWork: { _ in }) { _ in }
                .environment(modelChurn)
                .environment(\.hostedInGlassPanel, true)
                .background(Theme.bg),
            frame: CGRect(x: 0, y: 0, width: 380, height: 820))
        defer { hostedChurn.close() }

        var scrollChurn: UIScrollView?
        try await waitUntil("glass panel History List (churn) ready") {
            if let sv = self.findPrimaryScrollView(in: hostedChurn.window), sv.contentSize.height > 1500 {
                scrollChurn = sv
                return true
            }
            return false
        }
        await nextFrames(4)
        let resChurn = await driveContinuousScroll(scrollView: try XCTUnwrap(scrollChurn)) { tick in
            if tick.isMultiple(of: 3) {
                self.injectUnrelatedChurn(demo: demoChurn, tick: tick)
            }
        }
        print(resChurn.summary("GlassPanel-Churn"))
        fflush(stdout)
        XCTAssertGreaterThan(resIdle.contentHeight, 2000)
        XCTAssertFalse(resChurn.down.hitTimeout)
        XCTAssertFalse(resChurn.up.hitTimeout)
        XCTAssertLessThan(resChurn.down.p50Ms, 80.0)
        XCTAssertLessThan(resChurn.up.p50Ms, 80.0)
    }

    func testHistoryAllWorkScrollBenchmark() async throws {
        let (model, demo, bot, _, _) = try makeHeavyHistoryModel()
        let hosted = try HostedWindow(
            HistorySearchView(bot: bot, onOpenWork: { _ in }) { _ in }
                .environment(model),
            frame: CGRect(x: 0, y: 0, width: 393, height: 852))
        defer { hosted.close() }

        var picker: UISegmentedControl?
        try await waitUntil("segmented picker ready") {
            picker = firstSubview(UISegmentedControl.self, in: hosted.window)
            return picker != nil
        }
        let seg = try XCTUnwrap(picker)
        seg.selectedSegmentIndex = 1
        seg.sendActions(for: .valueChanged)
        await nextFrames(6)

        var scrollView: UIScrollView?
        try await waitUntil("All Work List ready") {
            if let sv = self.findPrimaryScrollView(in: hosted.window), sv.contentSize.height > 1500 {
                scrollView = sv
                return true
            }
            return false
        }
        await nextFrames(4)
        let sv = try XCTUnwrap(scrollView)
        let resIdle = await driveContinuousScroll(scrollView: sv)
        print(resIdle.summary("AllWork-Idle"))
        fflush(stdout)

        await nextFrames(4)
        let resChurn = await driveContinuousScroll(scrollView: sv) { tick in
            if tick.isMultiple(of: 3) {
                self.injectUnrelatedChurn(demo: demo, tick: tick)
            }
        }
        print(resChurn.summary("AllWork-Churn"))
        fflush(stdout)
        XCTAssertGreaterThan(resIdle.contentHeight, 1500)
        XCTAssertFalse(resChurn.down.hitTimeout)
        XCTAssertFalse(resChurn.up.hitTimeout)
        XCTAssertLessThan(resChurn.down.p50Ms, 80.0)
        XCTAssertLessThan(resChurn.up.p50Ms, 80.0)
    }

    func testTopicLeadColdScrollBenchmark() async throws {
        let (_, _, _, segments, _) = try makeHeavyHistoryModel(includeRunningWorks: false)
        let archived = segments.filter { $0.state != .open }
        let now = Self.baseAt + 86_400_000 * 30
        let items = Topics.archivedLeadPrefix(
            botId: Self.botId, segments: archived, decisions: [], zone: TimeZone(secondsFromGMT: 0)!, now: now
        ).items
        let lead = TopicLeadContext(items: items, actions: TopicLeadActionBox())

        TopicAbstractCache.shared.removeAll()
        let hosted = try HostedWindow(
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 10) {
                    ForEach(lead.items) { item in
                        switch item {
                        case .card(let card):
                            TopicCardView(card: card, lead: lead)
                        case .divider(let divider):
                            TopicDividerView(divider: divider, lead: lead)
                        }
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
            }
            .background(Theme.bg),
            frame: CGRect(x: 0, y: 0, width: 393, height: 852))
        defer { hosted.close() }

        var scrollView: UIScrollView?
        try await waitUntil("TopicLead ScrollView ready") {
            if let sv = self.findPrimaryScrollView(in: hosted.window), sv.contentSize.height > 1500 {
                scrollView = sv
                return true
            }
            return false
        }
        await nextFrames(4)
        let sv = try XCTUnwrap(scrollView)
        let coldRes = await driveContinuousScroll(scrollView: sv)
        let buildsAfterCold = TopicAbstractCache.shared.builds
        print(coldRes.summary("TopicLead-Cold") + " | abstractBuilds=\(buildsAfterCold)")
        fflush(stdout)
        XCTAssertGreaterThan(coldRes.contentHeight, 1500)
    }

    func testMicrobenchmarksAndInvalidationAudit() throws {
        let (_, demo, bot, segments, works) = try makeHeavyHistoryModel()
        let archived = segments.filter { $0.state != .open }
        let summaries = archived.compactMap(\.summary)
        let now = Self.baseAt + 86_400_000 * 30

        // E1: Optimized TopicPlain + bounded preview + warm cache.
        let tFull0 = CFAbsoluteTimeGetCurrent()
        var fullChars = 0
        for s in summaries {
            fullChars += topicPlainParagraph(s).count
        }
        let plainFullMs = (CFAbsoluteTimeGetCurrent() - tFull0) * 1000.0

        let cache = TopicPlainSummaryCache(maxEntries: 256)
        let tPrevCold0 = CFAbsoluteTimeGetCurrent()
        var previewChars = 0
        for s in summaries {
            previewChars += cache.preview(for: s)?.count ?? 0
        }
        let previewColdMs = (CFAbsoluteTimeGetCurrent() - tPrevCold0) * 1000.0

        let tPrevWarm0 = CFAbsoluteTimeGetCurrent()
        for s in summaries {
            _ = cache.preview(for: s)
        }
        let previewWarmMs = (CFAbsoluteTimeGetCurrent() - tPrevWarm0) * 1000.0

        // E2: Memoized History projection (cold vs warm hits across 10 calls).
        let memo = HistoryProjectionMemo(summaryCache: cache)
        let snap = HistoryRecordsSnapshot(version: 1, segments: segments, work: works)
        let tMemoCold0 = CFAbsoluteTimeGetCurrent()
        let browseRows = memo.browseTopicRows(botId: bot.id, snapshot: snap, now: now, usesNavigationLink: false)
        let allRows = memo.allWorkRows(botId: bot.id, query: "", snapshot: snap, now: now, usesNavigationLink: false)
        let memoColdMs = (CFAbsoluteTimeGetCurrent() - tMemoCold0) * 1000.0

        let tMemoWarm0 = CFAbsoluteTimeGetCurrent()
        for _ in 0..<10 {
            _ = memo.browseTopicRows(botId: bot.id, snapshot: snap, now: now, usesNavigationLink: false)
            _ = memo.allWorkRows(botId: bot.id, query: "", snapshot: snap, now: now, usesNavigationLink: false)
        }
        let memoWarmPerCallMs = ((CFAbsoluteTimeGetCurrent() - tMemoWarm0) * 1000.0) / 10.0

        // E3: Cold TopicAbstractLayout.fitsLines + topicFittedAbstract across all 80 summaries at 337pt.
        let width: CGFloat = 337
        let fontPx: CGFloat = 13
        let cols = TopicLimits.abstractCols(width: Double(width), fontPx: Double(fontPx))
        let tFit0 = CFAbsoluteTimeGetCurrent()
        var fitCount = 0
        for s in summaries {
            let fitted = topicFittedAbstract(s, lines: 2, cols: cols) {
                TopicAbstractLayout.fitsLines($0, maxLines: 2, width: width, fontPx: fontPx)
            }
            fitCount += fitted.text.count
        }
        let fitTotalMs = (CFAbsoluteTimeGetCurrent() - tFit0) * 1000.0

        // E4: Precomputed WorkspaceSidebarBoard expanded History card work (80 archived segments).
        let tSidebar0 = CFAbsoluteTimeGetCurrent()
        let workCounts = WorkspaceSidebarBoard.executedWorkCountsByChat(works: demo.botRecords.work)
        var sidebarWorkTotal = 0
        let sharedNow = nowMs()
        for seg in archived {
            sidebarWorkTotal += workCounts[seg.chatId] ?? 0
            _ = TopicDates.card(at: seg.closedAt ?? seg.lastAt ?? seg.openedAt, now: sharedNow)
        }
        let sidebarHistoryMs = (CFAbsoluteTimeGetCurrent() - tSidebar0) * 1000.0

        print(
            String(
                format:
                    "[HistoryMicro] 80 summaries (avg=%d chars) | "
                    + "topicPlainParagraph=%.2fms (%.3fms/call) | "
                    + "previewCold=%.2fms (%.3fms/call, avgPreviewChars=%d) | "
                    + "previewWarm(80)=%.3fms | "
                    + "memoCold(rows=%d,work=%d)=%.2fms memoWarm=%.4fms/call | "
                    + "coldTopicFittedAbstract(80)=%.2fms (%.3fms/call, chars=%d) | "
                    + "sidebarHistory(80, works=%d)=%.2fms",
                summaries.map(\.count).reduce(0, +) / max(1, summaries.count),
                plainFullMs, plainFullMs / Double(summaries.count),
                previewColdMs, previewColdMs / Double(summaries.count), previewChars / max(1, summaries.count),
                previewWarmMs,
                browseRows.count, allRows.count, memoColdMs, memoWarmPerCallMs,
                fitTotalMs, fitTotalMs / Double(summaries.count), fitCount,
                sidebarWorkTotal, sidebarHistoryMs))
        fflush(stdout)

        XCTAssertGreaterThan(fullChars, 0)
        XCTAssertEqual(browseRows.count, 82 + 120)
        XCTAssertEqual(allRows.count, 120)
    }

    // MARK: - Optional Visual Parity Snapshots

    func testRenderHistoryVisualParitySnapshots() async throws {
        guard let dir = ProcessInfo.processInfo.environment["HISTORY_SNAPSHOT_DIR"] else {
            throw XCTSkip("set TEST_RUNNER_HISTORY_SNAPSHOT_DIR to render visual parity screenshots")
        }
        try FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
        let (model, _, bot, _, _) = try makeHeavyHistoryModel()

        for style in [UIUserInterfaceStyle.light, .dark] {
            let styleName = style == .dark ? "dark" : "light"

            // 1. Phone insetGrouped History sheet.
            let phoneHosted = try HostedWindow(
                HistorySearchView(bot: bot, onOpenWork: { _ in }) { _ in }
                    .environment(model),
                frame: CGRect(x: 0, y: 0, width: 393, height: 852))
            phoneHosted.window.overrideUserInterfaceStyle = style
            await nextFrames(8)
            let phoneImg = UIGraphicsImageRenderer(bounds: phoneHosted.window.bounds).image { _ in
                phoneHosted.window.drawHierarchy(in: phoneHosted.window.bounds, afterScreenUpdates: true)
            }
            try XCTUnwrap(phoneImg.pngData()).write(
                to: URL(fileURLWithPath: dir).appendingPathComponent("history-phone-\(styleName).png"))
            phoneHosted.close()

            // 2. Tablet / Duo hostedInGlassPanel History panel.
            let glassHosted = try HostedWindow(
                HistorySearchView(bot: bot, onClose: {}, onOpenWork: { _ in }) { _ in }
                    .environment(model)
                    .environment(\.hostedInGlassPanel, true)
                    .background(Theme.bg),
                frame: CGRect(x: 0, y: 0, width: 380, height: 820))
            glassHosted.window.overrideUserInterfaceStyle = style
            await nextFrames(8)
            let glassImg = UIGraphicsImageRenderer(bounds: glassHosted.window.bounds).image { _ in
                glassHosted.window.drawHierarchy(in: glassHosted.window.bounds, afterScreenUpdates: true)
            }
            try XCTUnwrap(glassImg.pngData()).write(
                to: URL(fileURLWithPath: dir).appendingPathComponent("history-glass-\(styleName).png"))
            glassHosted.close()
        }
    }
}

@MainActor
private final class ScrollDisplayDriver: NSObject {
    struct Output {
        var frameDeltasMs: [Double]
        var totalWallMs: Double
        var hitTimeout: Bool
    }

    private weak var scrollView: UIScrollView?
    private let stepPoints: CGFloat
    private let goingDown: Bool
    private let maxSteps: Int
    private let onTick: (@MainActor (Int) -> Void)?

    private var link: CADisplayLink?
    private var continuation: CheckedContinuation<Output, Never>?
    private var step = 0
    private var startWall: CFTimeInterval = 0
    private var lastWall: CFTimeInterval = 0
    private var deltas: [Double] = []

    init(
        scrollView: UIScrollView,
        stepPoints: CGFloat,
        goingDown: Bool,
        maxSteps: Int,
        onTick: (@MainActor (Int) -> Void)?
    ) {
        self.scrollView = scrollView
        self.stepPoints = stepPoints
        self.goingDown = goingDown
        self.maxSteps = maxSteps
        self.onTick = onTick
    }

    func run() async -> Output {
        await withCheckedContinuation { cont in
            self.continuation = cont
            let now = CACurrentMediaTime()
            self.startWall = now
            self.lastWall = now
            let link = CADisplayLink(target: self, selector: #selector(tick))
            link.add(to: .main, forMode: .common)
            self.link = link
        }
    }

    @objc private func tick() {
        let now = CACurrentMediaTime()
        if step > 0 {
            deltas.append((now - lastWall) * 1000.0)
        }
        lastWall = now

        guard let scrollView else {
            finish(now: now)
            return
        }

        let inset = scrollView.adjustedContentInset
        let minY = -inset.top
        let maxY = max(minY, scrollView.contentSize.height - scrollView.bounds.height + inset.bottom)

        if step >= maxSteps || (now - startWall) > 12.0 {
            finish(now: now, hitTimeout: (now - startWall) > 12.0)
            return
        }

        onTick?(step)

        let curY = scrollView.contentOffset.y
        let nextY: CGFloat
        let reachedEnd: Bool
        if goingDown {
            nextY = min(maxY, curY + stepPoints)
            reachedEnd = curY >= maxY - 1 && step > 4
        } else {
            nextY = max(minY, curY - stepPoints)
            reachedEnd = curY <= minY + 1 && step > 4
        }

        if reachedEnd {
            finish(now: now, hitTimeout: false)
            return
        }

        scrollView.setContentOffset(CGPoint(x: scrollView.contentOffset.x, y: nextY), animated: false)
        step += 1
    }

    private func finish(now: CFTimeInterval, hitTimeout: Bool = false) {
        link?.invalidate()
        link = nil
        let out = Output(frameDeltasMs: deltas, totalWallMs: (now - startWall) * 1000.0, hitTimeout: hitTimeout)
        continuation?.resume(returning: out)
        continuation = nil
    }
}
