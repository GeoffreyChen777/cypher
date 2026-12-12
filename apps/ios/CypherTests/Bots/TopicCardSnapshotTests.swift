// Pictures of the quiet topic card for a person to look at, not assertions:
// the real `TopicCardView` rendered resting and open, light and dark, at an
// iPhone's width, from cards with markdown-heavy Chinese summaries, five
// decisions, one, and none. Runs only when TOPIC_CARD_SNAPSHOT_DIR is set
// (xcodebuild: TEST_RUNNER_TOPIC_CARD_SNAPSHOT_DIR=<dir>); PNGs land in that
// directory inside the simulator's file system.

import SwiftUI
import XCTest

@testable import Cypher

@MainActor
final class TopicCardSnapshotTests: XCTestCase {
    private func decision(_ n: Int, _ segment: String, _ text: String, _ words: String) throws -> TopicDecision {
        let row: [String: Any] = [
            "id": "d\(segment)\(n)", "botId": "b", "at": n + 1, "recordedAt": n + 1, "text": text, "words": words,
            "segmentId": segment, "chatId": segment,
        ]
        return try JSONDecoder().decode(TopicDecision.self, from: JSONSerialization.data(withJSONObject: row))
    }

    private func card(
        _ id: String, _ title: String, _ summary: String, _ decisions: [TopicDecision], fallback: Bool = false
    )
        -> TopicCardModel
    {
        var segment = BotSegment(
            id: id, botId: "b", chatId: id, seq: 1, state: .closed, reason: .idle, openedAt: 1_765_152_000_000)
        segment.title = title
        segment.summary = summary
        segment.summaryState = fallback ? .fallback : .done
        return TopicCardModel(segment, decisions: decisions, now: 1_765_497_600_000, zone: TimeZone(identifier: "UTC")!)
    }

    func testRenderCards() throws {
        guard let dir = ProcessInfo.processInfo.environment["TOPIC_CARD_SNAPSHOT_DIR"] else {
            throw XCTSkip("set TEST_RUNNER_TOPIC_CARD_SNAPSHOT_DIR to render the cards")
        }
        try FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true)
        let five = try [
            ("`num_workers_per_rank` 统一降到 4，**以后不要再往上调**，除非先确认 `/dev/shm` 的大小足够。", "worker 降到 4，别再加了"),
            ("所有启动脚本统一加 `--shm-size=64g`，写进模板里。", "shm 给 64g，写进模板"),
            ("先沿用 `data/rank_*.pt` 现有的切分方式，不重新打包。", "先别重新打包"),
            ("缓存目录放在 `cache/shared/`，**按日期清理**，保留最近七天。", "缓存留七天"),
            ("构建看板只在内网访问，不对外公开。", "看板别对外"),
        ].enumerated().map { try decision($0.offset, "c1", $0.element.0, $0.element.1) }
        let cards = [
            card(
                "c1", "共享内存写满与缓存目录",
                "### 1. `/dev/shm` 写满\n\n第 3 步数据加载进程把 `/dev/shm` 写满，构建中断。原因是 `num_workers_per_rank` 设得太大，"
                    + "每个进程都缓存了一份 `data/rank_*.pt`。改成 4 并加上 `--shm-size=64g` 后恢复正常。\n\n"
                    + "1. **缓存目录**：统一放到 `cache/shared/`，按日期清理。\n2. **构建看板**：只在内网访问，见 [构建看板](https://example.com/board)。\n\n"
                    + "- 启动脚本加 `--shm-size=64g`\n- 看板不对外\n\n"
                    + "> 旧模板再保留一个版本。\n\n```bash\ndocker run --shm-size=64g ...\n```", five),
            card(
                "c2", "发布说明改由脚本生成",
                "## 结论\n\n**发布说明**改由脚本生成：`scripts/release_notes.py` 读取合并记录，按模块分组。手写部分只保留开头一段。",
                [try decision(0, "c2", "发布说明由 **`scripts/release_notes.py`** 生成。", "以后发布说明用脚本出")]),
            card("c3", "周会：磁盘空间", "### 周会记录\n\n讨论了 **磁盘空间** 和 `target/` 目录的清理节奏，暂时没有结论。", [], fallback: true),
        ]
        let lead = TopicLeadContext(items: [], open: { _ in }, retry: { _ in }, digest: { _ in nil })
        for style in [UIUserInterfaceStyle.light, .dark] {
            for open in [false, true] {
                let view = VStack(alignment: .leading, spacing: 10) {
                    ForEach(Array(cards.enumerated()), id: \.offset) { n, card in
                        TopicCardView(card: card, lead: lead, expanded: open && n == 0)
                    }
                }
                .padding(16)
                .frame(width: 393, alignment: .topLeading)
                .background(Theme.bg)
                let host = UIHostingController(rootView: view)
                let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
                let window = UIWindow(windowScene: scene)
                window.overrideUserInterfaceStyle = style
                let size = host.sizeThatFits(in: CGSize(width: 393, height: 4000))
                window.frame = CGRect(origin: .zero, size: CGSize(width: 393, height: ceil(size.height) + 120))
                window.rootViewController = host
                window.isHidden = false
                RunLoop.main.run(until: Date().addingTimeInterval(0.8))
                let image = UIGraphicsImageRenderer(bounds: window.bounds).image { _ in
                    window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
                }
                let name = "ios-\(style == .dark ? "dark" : "light")-\(open ? "open" : "rest").png"
                try XCTUnwrap(image.pngData()).write(to: URL(fileURLWithPath: dir).appendingPathComponent(name))
                window.isHidden = true
            }
        }
    }
}
