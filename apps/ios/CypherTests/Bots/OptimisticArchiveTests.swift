import XCTest
@testable import Cypher

@MainActor
final class OptimisticArchiveTests: XCTestCase {

    private func makeModel() -> (AppModel, DemoDataset, Bot) {
        let demo = DemoDataset.standard()
        let model = AppModel()
        model.demo = demo
        let atlas = demo.bot(id: DemoDataset.atlasId)!
        return (model, demo, atlas)
    }

    func testOptimisticHideImmediateFocusSwitchAndNoFlashbackUntilSynced() async throws {
        let (model, demo, atlas) = makeModel()
        let targetChat = "chat-atlas-topic-auth"
        model.focusedTopicChatByBot[atlas.id] = targetChat

        var rpcContinuation: CheckedContinuation<ArchiveWorkspaceTopicReply, Error>?
        var rpcStarted = false
        demo.archiveTopicHook = { _, chatId in
            rpcStarted = true
            return try await withCheckedThrowingContinuation { cont in
                XCTAssertEqual(chatId, targetChat)
                rpcContinuation = cont
            }
        }

        // Launch archive and yield once so the hook suspends in-flight.
        let archiveTask = Task {
            try await model.archiveWorkspaceTopic(botId: atlas.id, chatId: targetChat)
        }
        await Task.yield()
        XCTAssertTrue(rpcStarted)

        // 1. Before RPC returns: targetChat is immediately hidden and focus switched.
        XCTAssertTrue(model.isTopicArchiving(targetChat))
        XCTAssertFalse(model.visibleAllOpenTopics(of: atlas.id).contains { $0.chatId == targetChat })
        XCTAssertFalse(model.visibleOpenTopics(of: atlas).contains { $0.chatId == targetChat })
        let switchedFocus = model.focusedTopicChatId(for: atlas)
        XCTAssertNotEqual(switchedFocus, targetChat)
        XCTAssertTrue(["chat-atlas", "chat-atlas-topic-billing"].contains(switchedFocus))

        // Duplicate tap while in-flight is cleanly ignored (does not invoke hook again).
        let duplicate = try await model.archiveWorkspaceTopic(botId: atlas.id, chatId: targetChat)
        XCTAssertEqual(duplicate.closedChatId, targetChat)

        // 2. RPC returns success WITHOUT mutating demo.botRecords.segments yet (sync lag):
        //    targetChat MUST stay hidden with zero flash-back!
        rpcContinuation?.resume(
            returning: ArchiveWorkspaceTopicReply(
                closedChatId: targetChat,
                promotedRoutineIds: [],
                primaryChatId: switchedFocus))
        let reply = try await archiveTask.value
        XCTAssertEqual(reply.closedChatId, targetChat)
        XCTAssertTrue(
            model.isTopicArchiving(targetChat),
            "topic must stay filtered while botRecords.segments still reports .open")
        XCTAssertFalse(model.visibleOpenTopics(of: atlas).contains { $0.chatId == targetChat })

        // 3. Sync arrives: segment transitions to .closed -> pruning clears optimistic state.
        if let idx = demo.botRecords.segments.firstIndex(where: { $0.chatId == targetChat }) {
            demo.botRecords.segments[idx].state = .closed
        }
        model.pruneSettledArchivingTopics()
        XCTAssertFalse(model.isTopicArchiving(targetChat))
        XCTAssertNil(model.archivingTopics[targetChat])
    }

    func testOptimisticRollbackOnErrorRestoresFocusAndSurfacesError() async throws {
        let (model, demo, atlas) = makeModel()
        let targetChat = "chat-atlas-topic-auth"
        model.focusedTopicChatByBot[atlas.id] = targetChat

        var rpcContinuation: CheckedContinuation<ArchiveWorkspaceTopicReply, Error>?
        demo.archiveTopicHook = { _, _ in
            try await withCheckedThrowingContinuation { cont in
                rpcContinuation = cont
            }
        }

        let runner = BotActionRunner()
        runner.runConcurrent {
            _ = try await model.archiveWorkspaceTopic(botId: atlas.id, chatId: targetChat)
        }
        await Task.yield()

        XCTAssertTrue(model.isTopicArchiving(targetChat))
        XCTAssertNotEqual(model.focusedTopicChatId(for: atlas), targetChat)

        // Fail RPC -> rollback restores visibility, focus, and surfaces error in BotActionRunner.
        rpcContinuation?.resume(throwing: BotActionError("Host unreachable"))
        for _ in 0..<10 where runner.error == nil {
            await Task.yield()
        }

        XCTAssertEqual(runner.error, "Host unreachable")
        XCTAssertFalse(model.isTopicArchiving(targetChat))
        XCTAssertTrue(model.visibleOpenTopics(of: atlas).contains { $0.chatId == targetChat })
        XCTAssertEqual(model.focusedTopicChatId(for: atlas), targetChat)
    }

    func testRollbackRespectsManualFocusSwitchDuringInFlightArchive() async throws {
        let (model, demo, atlas) = makeModel()
        let targetChat = "chat-atlas-topic-auth"
        let manualChat = "chat-atlas-topic-billing"
        model.focusedTopicChatByBot[atlas.id] = targetChat

        var rpcContinuation: CheckedContinuation<ArchiveWorkspaceTopicReply, Error>?
        demo.archiveTopicHook = { _, _ in
            try await withCheckedThrowingContinuation { cont in
                rpcContinuation = cont
            }
        }

        let task = Task {
            try await model.archiveWorkspaceTopic(botId: atlas.id, chatId: targetChat)
        }
        await Task.yield()

        // User manually selects another topic while archive RPC is in flight.
        model.focusedTopicChatByBot[atlas.id] = manualChat

        rpcContinuation?.resume(throwing: BotActionError("Timeout"))
        do {
            _ = try await task.value
            XCTFail("expected archive error")
        } catch {
            // Expected.
        }

        // Topic reappears in list, but user's manual focus choice is preserved.
        XCTAssertTrue(model.visibleOpenTopics(of: atlas).contains { $0.chatId == targetChat })
        XCTAssertEqual(model.focusedTopicChatByBot[atlas.id], manualChat)
    }

    func testConcurrentRapidArchiveOfTwoTopicsDoesNotBlock() async throws {
        let (model, demo, atlas) = makeModel()
        let first = "chat-atlas-topic-auth"
        let second = "chat-atlas"
        let remaining = "chat-atlas-topic-billing"
        model.focusedTopicChatByBot[atlas.id] = first

        var continuations: [String: CheckedContinuation<ArchiveWorkspaceTopicReply, Error>] = [:]
        demo.archiveTopicHook = { _, chatId in
            try await withCheckedThrowingContinuation { cont in
                continuations[chatId] = cont
            }
        }

        // Fire both archives concurrently via BotActionRunner.runConcurrent (no global busy lock).
        let runner = BotActionRunner()
        runner.runConcurrent {
            _ = try await model.archiveWorkspaceTopic(botId: atlas.id, chatId: first)
        }
        runner.runConcurrent {
            _ = try await model.archiveWorkspaceTopic(botId: atlas.id, chatId: second)
        }
        for _ in 0..<10 where continuations.count < 2 {
            await Task.yield()
        }

        // Both RPCs are simultaneously in flight, both rows hidden, focus on remaining topic.
        XCTAssertEqual(Set(continuations.keys), Set([first, second]))
        XCTAssertEqual(model.visibleAllOpenTopics(of: atlas.id).map(\.chatId), [remaining])
        XCTAssertEqual(model.focusedTopicChatId(for: atlas), remaining)

        // Resolve first RPC naming `second` as primary: must NOT bounce focus back to archiving `second`!
        continuations[first]?.resume(
            returning: ArchiveWorkspaceTopicReply(
                closedChatId: first,
                promotedRoutineIds: [],
                primaryChatId: second))
        for _ in 0..<10 where model.archivingTopics[first]?.inFlight == true {
            await Task.yield()
        }
        XCTAssertEqual(model.focusedTopicChatId(for: atlas), remaining)

        // Resolve second RPC naming `remaining` as primary.
        continuations[second]?.resume(
            returning: ArchiveWorkspaceTopicReply(
                closedChatId: second,
                promotedRoutineIds: [],
                primaryChatId: remaining))
        for _ in 0..<10 where model.archivingTopics[second]?.inFlight == true {
            await Task.yield()
        }
        XCTAssertNil(runner.error)
        XCTAssertEqual(model.focusedTopicChatId(for: atlas), remaining)

        // Archiving the last open topic adopts host's fresh replacement primaryChatId.
        let replacementId = "chat-atlas-replacement"
        var lastCont: CheckedContinuation<ArchiveWorkspaceTopicReply, Error>?
        demo.archiveTopicHook = { _, chatId in
            XCTAssertEqual(chatId, remaining)
            return try await withCheckedThrowingContinuation { cont in
                lastCont = cont
            }
        }
        let lastTask = Task {
            try await model.archiveWorkspaceTopic(botId: atlas.id, chatId: remaining)
        }
        await Task.yield()
        XCTAssertTrue(model.visibleAllOpenTopics(of: atlas.id).isEmpty)

        lastCont?.resume(
            returning: ArchiveWorkspaceTopicReply(
                closedChatId: remaining,
                promotedRoutineIds: [],
                primaryChatId: replacementId))
        _ = try await lastTask.value
        XCTAssertEqual(model.focusedTopicChatByBot[atlas.id], replacementId)
    }
}
