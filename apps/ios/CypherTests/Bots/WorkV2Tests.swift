// Work v2 cross-client parity tests (docs/design/work-v2.md):
// - Executes every case of `protocol/vectors/work-v2-v1.json` (wireCompat,
//   steerTarget, spineProjection, displayLabels, historyProjection).
// - Verifies `protocol/vectors/e2e-rows-v1.json` `botWork` fields match
//   `E2EFields` with zero steer prose persisted on `BotWork`.
// - Verifies `BotWork` lenient decode of unknown `kind`, `SteerBotWork` RPC
//   wire encoding/decoding, `delegate_work` inline card gating & model,
//   single-task Delegate detail & live Steer gating, board spine corner copy,
//   Topic-anchored History projection, `DemoDataset.steerBotWork`, and
//   `WorkspaceStore.steerBotWork` guards.

import XCTest

@testable import Cypher

final class WorkV2Tests: XCTestCase {
    private func vector() throws -> [String: Any] {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/work-v2-v1.json")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    private func decode<T: Decodable>(_ type: T.Type, _ value: Any) throws -> T {
        let data = try JSONSerialization.data(withJSONObject: value, options: .fragmentsAllowed)
        return try JSONDecoder().decode(type, from: data)
    }

    private func encodeJSON(_ value: some Encodable) throws -> Any {
        let data = try JSONEncoder().encode(value)
        return try JSONSerialization.jsonObject(with: data, options: .fragmentsAllowed)
    }

    private func sameJSON(_ a: Any?, _ b: Any?) -> Bool {
        switch (a, b) {
        case (nil, nil), (is NSNull, is NSNull):
            return true
        case (let x as [String: Any], let y as [String: Any]):
            guard x.count == y.count else { return false }
            return x.allSatisfy { k, v in y.keys.contains(k) && sameJSON(v, y[k]) }
        case (let x as [Any], let y as [Any]):
            guard x.count == y.count else { return false }
            return zip(x, y).allSatisfy { sameJSON($0, $1) }
        case (let x as NSNumber, let y as NSNumber):
            // Distinguish booleans from numbers (NSNumber bridges both).
            let xBool = CFGetTypeID(x) == CFBooleanGetTypeID()
            let yBool = CFGetTypeID(y) == CFBooleanGetTypeID()
            guard xBool == yBool else { return false }
            return x == y
        case (let x as String, let y as String):
            return x == y
        default:
            return false
        }
    }

    func testWireJSONDistinguishesBooleansFromNumbers() {
        XCTAssertFalse(sameJSON(["flag": [true]], ["flag": [1]]))
        XCTAssertFalse(sameJSON(0, false))
    }

    // MARK: - protocol/vectors/work-v2-v1.json

    func testWorkV2WireCompatVectors() throws {
        let cases = try XCTUnwrap(try vector()["wireCompat"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)
        for c in cases {
            let name = try XCTUnwrap(c["name"] as? String)
            let work = try decode(BotWork.self, try XCTUnwrap(c["input"]))
            XCTAssertEqual(work.kind.rawValue, c["expectKind"] as? String, name)
            XCTAssertEqual(work.isDelegate, c["expectIsDelegate"] as? Bool, name)
            XCTAssertEqual(work.contextEntryId, c["expectContextEntryId"] as? String, name)
            XCTAssertEqual(work.worktree, c["expectWorktree"] as? Bool, name)

            let encoded = try XCTUnwrap(try encodeJSON(work) as? [String: Any], name)
            for key in try XCTUnwrap(c["expectEmittedKeys"] as? [String]) {
                XCTAssertNotNil(encoded[key], "\(name): expected emitted key '\(key)'")
            }
            for key in try XCTUnwrap(c["expectOmittedKeys"] as? [String]) {
                XCTAssertNil(encoded[key], "\(name): expected omitted key '\(key)'")
            }

            let roundTrip = try decode(BotWork.self, encoded)
            XCTAssertEqual(roundTrip, work, "\(name): round-trip mismatch")
        }
    }

    func testWorkV2SteerTargetVectors() throws {
        let cases = try XCTUnwrap(try vector()["steerTarget"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)
        for c in cases {
            let name = try XCTUnwrap(c["name"] as? String)
            let work = try decode(BotWork.self, try XCTUnwrap(c["work"]))
            XCTAssertEqual(work.steerTargetChatId, c["expect"] as? String, name)
        }
    }

    func testWorkV2SpineProjectionVectors() throws {
        let cases = try XCTUnwrap(try vector()["spineProjection"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)
        for c in cases {
            let name = try XCTUnwrap(c["name"] as? String)
            let topicChatId = try XCTUnwrap(c["topicChatId"] as? String)
            let asking = Set(try XCTUnwrap(c["asking"] as? [String]))
            let works = try decode([BotWork].self, try XCTUnwrap(c["works"]))
            let routines = try decode([BotRoutine].self, try XCTUnwrap(c["routines"]))
            let expect = try decode([TopicSpineChild].self, try XCTUnwrap(c["expect"]))

            let actual = topicSpineChildren(
                topicChatId: topicChatId,
                works: works,
                routines: routines
            ) { asking.contains($0) }

            XCTAssertEqual(actual, expect, name)
            XCTAssertTrue(sameJSON(try encodeJSON(actual), c["expect"]), "\(name): wire JSON mismatch")
        }
    }

    func testWorkV2DisplayLabelsVectors() throws {
        let cases = try XCTUnwrap(try vector()["displayLabels"] as? [[String: Any]])
        XCTAssertFalse(cases.isEmpty)
        for c in cases {
            let name = try XCTUnwrap(c["name"] as? String)
            let work = try decode(BotWork.self, try XCTUnwrap(c["work"]))
            let place = c["place"] as? String
            let limitMinutes = (c["limitMinutes"] as? NSNumber)?.intValue
            let now = (try XCTUnwrap(c["nowMs"] as? NSNumber)).int64Value
            let expect = try XCTUnwrap(c["expect"] as? [String: Any])

            XCTAssertEqual(work.progressBadge, expect["progressBadge"] as? String, "\(name): progressBadge")
            XCTAssertEqual(work.stepCountLabel, expect["stepCountLabel"] as? String, "\(name): stepCountLabel")
            XCTAssertEqual(
                work.cardSubtitle(place: place, limitMinutes: limitMinutes),
                expect["cardSubtitle"] as? String,
                "\(name): cardSubtitle")
            XCTAssertEqual(work.phaseSummary(now: now), expect["phaseSummary"] as? String, "\(name): phaseSummary")
            XCTAssertEqual(work.phaseLine(now: now), expect["phaseSummary"] as? String, "\(name): phaseLine")
            XCTAssertEqual(
                work.runningStepSummary, expect["runningStepSummary"] as? String, "\(name): runningStepSummary")
            XCTAssertEqual(work.currentStepLine, expect["runningStepSummary"] as? String, "\(name): currentStepLine")
        }
    }

    func testWorkV2HistoryProjectionVectors() throws {
        let section = try XCTUnwrap(try vector()["historyProjection"] as? [String: Any])
        let botId = try XCTUnwrap(section["botId"] as? String)
        let segments = try decode([BotSegment].self, try XCTUnwrap(section["segments"]))
        let works = try decode([BotWork].self, try XCTUnwrap(section["works"]))

        for c in try XCTUnwrap(section["topicWorksCases"] as? [[String: Any]]) {
            let name = try XCTUnwrap(c["name"] as? String)
            let topicChatId = try XCTUnwrap(c["topicChatId"] as? String)
            let expectIds = try XCTUnwrap(c["expectWorkIds"] as? [String])
            let actual = topicWorks(works: works, botId: botId, topicChatId: topicChatId).map(\.id)
            XCTAssertEqual(actual, expectIds, name)
        }

        for c in try XCTUnwrap(section["cases"] as? [[String: Any]]) {
            let name = try XCTUnwrap(c["name"] as? String)
            let query = try XCTUnwrap(c["query"] as? String)
            let includeCancelled = try XCTUnwrap(c["includeCancelled"] as? Bool)
            let expectGroups = try decode([TopicWorkGroup].self, try XCTUnwrap(c["expectGroups"]))
            let expectAllWork = try decode([WorkHistoryEntry].self, try XCTUnwrap(c["expectAllWork"]))

            let actualGroups = topicWorkGroups(
                works: works, segments: segments, botId: botId, query: query, includeCancelled: includeCancelled)
            XCTAssertEqual(actualGroups, expectGroups, "\(name): topicWorkGroups")
            XCTAssertTrue(
                sameJSON(try encodeJSON(actualGroups), c["expectGroups"]),
                "\(name): topicWorkGroups wire JSON")

            let actualAllWork = allWorkEntries(
                works: works, segments: segments, botId: botId, query: query, includeCancelled: includeCancelled)
            XCTAssertEqual(actualAllWork, expectAllWork, "\(name): allWorkEntries")
            XCTAssertTrue(
                sameJSON(try encodeJSON(actualAllWork), c["expectAllWork"]),
                "\(name): allWorkEntries wire JSON")
        }
    }

    // MARK: - E2E rows vector parity & privacy invariant

    func testE2ERowsVectorIncludesWorkV2PlainFieldsAndNoSteerProse() throws {
        let url = try TestSupport.repoRoot().appendingPathComponent("protocol/vectors/e2e-rows-v1.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let registry = try XCTUnwrap(root["registryFields"] as? [String: Any])
        let table = try XCTUnwrap(registry["table"] as? [[String: Any]])

        XCTAssertEqual(E2EFields.table.count, table.count)
        for (mine, theirs) in zip(E2EFields.table, table) {
            XCTAssertTrue(E2EFields.same(mine.json, theirs), "E2EFields mismatch for \(mine.kind)")
        }

        let rule = try XCTUnwrap(E2EFields.table.first { $0.kind == "botWork" })
        XCTAssertTrue(rule.plain.contains("kind"))
        XCTAssertTrue(rule.plain.contains("contextEntryId"))
        XCTAssertTrue(rule.plain.contains("worktree"))
        XCTAssertFalse(rule.plain.contains("steerPrompt"))
        XCTAssertFalse(rule.plain.contains("prompt"))
        XCTAssertFalse(rule.sealed.contains { $0.0 == "steerPrompt" || $0.0 == "prompt" })
    }

    // MARK: - Lenient Codable & SteerBotWork wire shapes

    func testUnknownWorkKindFallsBackLenientlyToOrchestrate() throws {
        let raw = #"""
            {
              "id": "w-future",
              "botId": "b1",
              "kind": "swarmFutureMode",
              "title": "Future mode work",
              "chatId": "topic-1",
              "state": "running",
              "createdAt": 100
            }
            """#
        let decoded = try JSONDecoder().decode(BotWork.self, from: Data(raw.utf8))
        XCTAssertEqual(decoded.kind, .orchestrate)
        XCTAssertFalse(decoded.isDelegate)

        let reencoded = try XCTUnwrap(try encodeJSON(decoded) as? [String: Any])
        XCTAssertNil(reencoded["kind"], "orchestrate kind must be omitted on encode")
    }

    func testSteerBotWorkWireEncodingAndDecoding() throws {
        let withId = SteerBotWorkRequest(workId: "w-1", prompt: "Focus on auth tests", messageId: "msg-1")
        let withIdObj = try XCTUnwrap(try encodeJSON(withId) as? [String: Any])
        XCTAssertEqual(withIdObj["workId"] as? String, "w-1")
        XCTAssertEqual(withIdObj["prompt"] as? String, "Focus on auth tests")
        XCTAssertEqual(withIdObj["messageId"] as? String, "msg-1")
        XCTAssertEqual(withIdObj.count, 3)

        let withoutId = SteerBotWorkRequest(workId: "w-1", prompt: "Focus on auth tests", messageId: nil)
        let withoutIdObj = try XCTUnwrap(try encodeJSON(withoutId) as? [String: Any])
        XCTAssertEqual(withoutIdObj["workId"] as? String, "w-1")
        XCTAssertEqual(withoutIdObj["prompt"] as? String, "Focus on auth tests")
        XCTAssertNil(withoutIdObj["messageId"])
        XCTAssertEqual(withoutIdObj.count, 2)

        let replyJSON = #"{"workId":"w-1","targetChatId":"sess-worker-1","commandId":"cmd-9"}"#
        let reply = try JSONDecoder().decode(SteerBotWorkReply.self, from: Data(replyJSON.utf8))
        XCTAssertEqual(reply, SteerBotWorkReply(workId: "w-1", targetChatId: "sess-worker-1", commandId: "cmd-9"))
    }

    // MARK: - Inline Delegate card & transcript row classification

    func testDelegateCardGatingAndTranscriptRowBuilding() {
        XCTAssertTrue(
            TranscriptRowBuilder.isDelegateCard(
                callId: "c1", isError: false, resolved: false, output: nil, planCalls: []))
        XCTAssertTrue(
            TranscriptRowBuilder.isDelegateCard(
                callId: "c1", isError: false, resolved: true,
                output: "Delegated work \"Fix tests\" (work w1) in cypher is running.", planCalls: []))
        XCTAssertFalse(
            TranscriptRowBuilder.isDelegateCard(
                callId: "c1", isError: true, resolved: true,
                output: "Coordinate capability is turned off.", planCalls: []))
        XCTAssertFalse(
            TranscriptRowBuilder.isDelegateCard(
                callId: "c1", isError: false, resolved: true,
                output: "Refused: project not in workspace scope.", planCalls: []))
        XCTAssertTrue(
            TranscriptRowBuilder.isDelegateCard(
                callId: "c1", isError: true, resolved: true,
                output: "anything", planCalls: ["c1"]))

        let acceptedCall = RenderToolCall(
            tag: "unknown",
            fields: [
                "name": "delegate_work",
                "output": "Delegated work \"Fix auth\" (work w1) in cypher is running.",
            ],
            input: ["title": .string("Fix auth"), "project": .string("cypher")])
        let refusedCall = RenderToolCall(
            tag: "unknown",
            fields: [
                "name": "delegate_work",
                "output": "Refused: coordinate is disabled.",
            ],
            input: ["title": .string("Fix auth"), "project": .string("cypher")])

        let entry = MessageEntry(
            id: "e1", role: .assistant,
            parts: [
                .tool(id: "c-ok", call: acceptedCall, isError: false, resolved: true),
                .tool(id: "c-refused", call: refusedCall, isError: false, resolved: true),
            ],
            createdAt: 100, deviceId: "mac", status: .complete)

        var parsers: [String: IncrementalMarkdownParser] = [:]
        var completed: [String: CompletedParse] = [:]
        let rows = TranscriptRowBuilder.rows(
            entries: [entry], pendingSends: [], parsers: &parsers, completed: &completed)

        XCTAssertEqual(rows.count, 2)
        if case .botDelegate(let callId, let title, let project, let resolved) = rows[0].kind {
            XCTAssertEqual(callId, "c-ok")
            XCTAssertEqual(title, "Fix auth")
            XCTAssertEqual(project, "cypher")
            XCTAssertTrue(resolved)
        } else {
            XCTFail("Expected .botDelegate for accepted delegate_work call")
        }
        if case .toolGroup(let tools, _) = rows[1].kind {
            XCTAssertEqual(tools.count, 1)
            XCTAssertEqual(tools[0].id, "c-refused")
            XCTAssertTrue(tools[0].isError, "refused delegate_work must stay a failed tool chip")
        } else {
            XCTFail("Expected .toolGroup for refused delegate_work call")
        }
    }

    func testDelegateCardModelAndPendingCopy() {
        let pending = delegatePendingCopy(title: "Fix auth tests", project: "cypher", resolved: false)
        XCTAssertEqual(pending.title, "Fix auth tests")
        XCTAssertEqual(pending.subtitle, "Work · cypher · Starting…")

        let pendingNoProject = delegatePendingCopy(title: "", project: "", resolved: false)
        XCTAssertEqual(pendingNoProject.title, "Delegated work")
        XCTAssertEqual(pendingNoProject.subtitle, "Work · Starting…")

        let gone = delegatePendingCopy(title: "Old work", project: "cypher", resolved: true)
        XCTAssertEqual(gone.subtitle, "This work is no longer available.")

        var work = BotWork(
            id: "w-del", botId: "b1", title: "Fix auth tests",
            summary: "Isolate token refresh race",
            steps: [
                WorkStep(
                    id: "1", title: "Fix auth tests", project: "space-cypher", state: .running, sessions: ["s-1"])
            ],
            state: .running, chatId: "topic-1", createdAt: 1_000, startedAt: 2_000,
            kind: .delegate, worktree: true)

        let running = delegateCardModel(
            work: work, place: "cypher", branch: "cypher/auth-fix", limit: nil, sessionAsking: false)
        XCTAssertFalse(running.showApprovalControls)
        XCTAssertEqual(running.phase, .running)
        XCTAssertEqual(running.subtitle, "Work · cypher · cypher/auth-fix")
        XCTAssertFalse(running.subtitle.contains("1 step"))
        XCTAssertEqual(running.workerChatId, "s-1")
        XCTAssertEqual(running.summary, "Isolate token refresh race")

        let asking = delegateCardModel(work: work, place: "cypher", branch: nil, limit: 120, sessionAsking: true)
        XCTAssertEqual(asking.phase, .asking)
        XCTAssertEqual(asking.subtitle, "Work · cypher · up to 2h")

        work.stopRequestedAt = 3_000
        XCTAssertEqual(delegateCardPhase(work, sessionAsking: false), .stopping)

        work.stopRequestedAt = nil
        work.state = .proposed
        XCTAssertEqual(delegateCardPhase(work, sessionAsking: false), .starting)
        work.state = .done
        XCTAssertEqual(delegateCardPhase(work, sessionAsking: false), .done)
        work.state = .failed
        XCTAssertEqual(delegateCardPhase(work, sessionAsking: false), .failed)
        work.state = .stopped
        XCTAssertEqual(delegateCardPhase(work, sessionAsking: false), .stopped)
    }

    // MARK: - Work detail layout, time fallback, steer gating & history helpers

    func testDelegateDetailLayoutTimeSummaryAndSteerGating() {
        var delegate = BotWork(
            id: "w-d1", botId: "b1", title: "Fix auth tests",
            instruction: "Reproduce and fix the auth refresh race.",
            summary: "Single-flight lock on refresh.",
            steps: [
                WorkStep(
                    id: "1", title: "Fix auth tests", project: "space-1",
                    detail: "Add a lock around token refresh and test concurrent calls.",
                    state: .running, sessions: ["sess-w1"], note: "Running tests")
            ],
            state: .running, chatId: "topic-1", createdAt: 100_000, startedAt: 100_000,
            kind: .delegate, worktree: true)

        XCTAssertEqual(WorkDetailLayout.of(delegate), .delegate)
        XCTAssertTrue(delegate.canSteer)
        XCTAssertEqual(delegate.timeFallback(workspace: 240), 60)
        XCTAssertEqual(delegate.timeFallback(workspace: 30), 30)
        XCTAssertNil(delegate.ownLimit(workspace: 240))
        XCTAssertEqual(
            delegateTimeSummary(work: delegate, workspaceMinutes: 240, now: 100_000 + 12 * 60_000), "12m / 1h")
        XCTAssertEqual(delegate.times(now: 100_000 + 12 * 60_000).first?.label, "Delegated")

        let detail = delegateDetailView(work: delegate, text: PlanText.of(delegate, nil))
        XCTAssertEqual(detail.workerChatId, "sess-w1")
        XCTAssertEqual(detail.liveNote, "Running tests")
        XCTAssertEqual(detail.summary, "Single-flight lock on refresh.")
        XCTAssertEqual(detail.brief, "Add a lock around token refresh and test concurrent calls.")
        XCTAssertFalse(detail.showsStepRail)
        XCTAssertFalse(detail.showsCoordinatorLink)
        XCTAssertTrue(detail.showsSteerBar)

        // Stopping, proposed, or ended work hides the Steer bar.
        delegate.stopRequestedAt = 110_000
        XCTAssertFalse(delegate.canSteer)
        delegate.stopRequestedAt = nil
        delegate.state = .proposed
        XCTAssertFalse(delegate.canSteer)
        delegate.state = .done
        delegate.endedAt = 100_000 + 14 * 60_000
        XCTAssertFalse(delegate.canSteer)
        XCTAssertEqual(delegateTimeSummary(work: delegate, workspaceMinutes: 240, now: 999_000), "Took 14m")

        // Orchestrate layout keeps step rail & targets threadChatId.
        let orchestrate = BotWork(
            id: "w-o1", botId: "b1", title: "Ship release",
            steps: [WorkStep(id: "1", title: "Lint", state: .done), WorkStep(id: "2", title: "Test", state: .running)],
            state: .running, chatId: "topic-1", threadChatId: "thread-1", createdAt: 100_000, startedAt: 100_000)
        XCTAssertEqual(WorkDetailLayout.of(orchestrate), .orchestrate)
        XCTAssertEqual(orchestrate.timeFallback(workspace: 240), 240)
        XCTAssertTrue(orchestrate.canSteer)
        XCTAssertEqual(orchestrate.steerTargetChatId, "thread-1")
        XCTAssertEqual(orchestrate.times(now: 120_000).first?.label, "Proposed")
    }

    func testSpineWorkCornerAndHistoryHelpers() {
        let now: Int64 = 1_000_000
        let delegate = BotWork(
            id: "w-d", botId: "b1", title: "Fix tests",
            steps: [WorkStep(id: "1", title: "Fix tests", state: .running, sessions: ["s1"])],
            state: .running, chatId: "topic-1", createdAt: now - 12 * 60_000, startedAt: now - 12 * 60_000,
            kind: .delegate)
        let orchestrate = BotWork(
            id: "w-o", botId: "b1", title: "Rollout",
            steps: [
                WorkStep(id: "1", title: "A", state: .done),
                WorkStep(id: "2", title: "B", state: .running),
                WorkStep(id: "3", title: "C", state: .pending),
            ],
            state: .running, chatId: "topic-1", createdAt: now - 12 * 60_000, startedAt: now - 12 * 60_000)

        XCTAssertEqual(spineWorkCorner(work: delegate, status: .running, now: now) { _, _ in "ago" }, "12m")
        XCTAssertEqual(spineWorkCorner(work: delegate, status: .awaitingInput, now: now) { _, _ in "ago" }, "Asking")
        XCTAssertEqual(spineWorkCorner(work: delegate, status: .waiting, now: now) { _, _ in "ago" }, "Queued")
        XCTAssertEqual(spineWorkCorner(work: orchestrate, status: .running, now: now) { _, _ in "ago" }, "1/3 · 12m")
        XCTAssertEqual(
            spineWorkCorner(work: orchestrate, status: .awaitingInput, now: now) { _, _ in "ago" }, "1/3 · Asking")

        XCTAssertEqual(workKindCue(delegate), "Delegate")
        XCTAssertEqual(workKindCue(orchestrate), "Orchestrate · 1/3")
        XCTAssertEqual(WorkspaceHistoryTab.topics.rawValue, "Topics")
        XCTAssertEqual(WorkspaceHistoryTab.work.rawValue, "All Work")

        let segments = [
            BotSegment(
                id: "t-open", botId: "b1", chatId: "t-open", seq: 2, state: .open, openedAt: 2_000, title: "Open"),
            BotSegment(
                id: "t-arch", botId: "b1", chatId: "t-arch", seq: 1, state: .closed, openedAt: 1_000, closedAt: 1_500,
                title: "Archived"),
        ]
        let works = [
            BotWork(
                id: "w-open", botId: "b1", title: "Auth fix", state: .done, chatId: "t-open",
                createdAt: 2_500, endedAt: 3_000, kind: .delegate),
            BotWork(
                id: "w-arch", botId: "b1", title: "Old plan", state: .done, chatId: "t-arch",
                createdAt: 1_100, endedAt: 1_400),
            BotWork(
                id: "w-cancel", botId: "b1", title: "Rejected", state: .cancelled, chatId: "t-open",
                createdAt: 3_500, endedAt: 3_500),
        ]
        let cards = historyTopicCards(works: works, segments: segments, botId: "b1") { _ in "Yesterday" }
        XCTAssertEqual(cards.map(\.topicChatId), ["t-open", "t-arch"])
        XCTAssertEqual(cards[0].workIds, ["w-open"])
        XCTAssertTrue(cards[0].topicOpen)
        XCTAssertEqual(cards[0].when, "Open")
        XCTAssertEqual(cards[1].workIds, ["w-arch"])
        XCTAssertFalse(cards[1].topicOpen)
        XCTAssertEqual(cards[1].when, "Yesterday")
    }

    // MARK: - Demo & WorkspaceStore steerBotWork wiring

    @MainActor
    func testDemoSteerBotWorkRoutesToTargetSessionWithoutMutatingBotWork() async throws {
        let demo = DemoDataset.standard()
        demo.addDelegateWorkDemo()

        let delegateBefore = try XCTUnwrap(demo.work(id: "work-delegate-auth"))
        XCTAssertTrue(delegateBefore.isDelegate)
        XCTAssertEqual(delegateBefore.steerTargetChatId, "chat-atlas-delegate-auth")

        let reply = try await demo.steerBotWork(
            workId: "work-delegate-auth", prompt: "Also add an expiry test", messageId: "steer-1")
        XCTAssertEqual(reply.workId, "work-delegate-auth")
        XCTAssertEqual(reply.targetChatId, "chat-atlas-delegate-auth")
        XCTAssertEqual(reply.commandId, "cmd-steer-1")

        // E2E invariant: BotWork row itself is untouched by steering.
        let delegateAfter = try XCTUnwrap(demo.work(id: "work-delegate-auth"))
        XCTAssertEqual(delegateAfter, delegateBefore)

        // Steer landed on the worker session's transcript as a steer user entry.
        let workerEntries = demo.sessionStore(for: "chat-atlas-delegate-auth").fedEntries
        let steerEntry = try XCTUnwrap(workerEntries.last)
        XCTAssertEqual(steerEntry.id, "steer-1")
        XCTAssertTrue(steerEntry.isSteer)
        if case .text(_, let text, _) = steerEntry.parts.first {
            XCTAssertEqual(text, "Also add an expiry test")
        } else {
            XCTFail("Expected steer text entry on worker session")
        }

        // Orchestrate running work routes to its coordinator thread.
        let orchReply = try await demo.steerBotWork(
            workId: "work-flaky", prompt: "Skip slow integration tests", messageId: "steer-2")
        XCTAssertEqual(orchReply.targetChatId, "chat-atlas-thread-flaky")

        // Proposed / ended / empty-prompt steers are refused.
        do {
            _ = try await demo.steerBotWork(workId: "work-rounding", prompt: "Go", messageId: nil)
            XCTFail("Expected proposed work steer to throw")
        } catch {}
        do {
            _ = try await demo.steerBotWork(workId: "work-delegate-auth", prompt: "   ", messageId: nil)
            XCTFail("Expected blank prompt steer to throw")
        } catch {}
    }

    @MainActor
    func testWorkspaceStoreSteerBotWorkGuardsAndNeverWritesRegistryRow() async throws {
        let doc = RegistryDoc(deviceId: "ios-test")
        let config = AppConfig(
            edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
            userId: "test", orgId: "test", deviceId: "ios-test", deviceName: "Test")

        func put(_ kind: String, _ id: String, _ json: String) throws {
            guard case .object(let fields) = try jsonFixture(json) else { return XCTFail("not an object") }
            doc.write(kind: kind, id: id, op: .upsert, set: fields)
        }

        try put(
            "bots", "b1",
            #"""
            {"id":"b1","name":"Atlas","hostDeviceId":"mac","chatId":"c1",
             "scope":{"projects":{"mode":"all"}},"createdAt":1}
            """#)
        try put(
            "botWork", "w-prop",
            #"{"id":"w-prop","botId":"b1","title":"Plan","chatId":"c1","state":"proposed","createdAt":10}"#)
        try put(
            "botWork", "w-del-run",
            #"""
            {"id":"w-del-run","botId":"b1","kind":"delegate","worktree":true,"title":"Fix bug","chatId":"c1",
             "state":"running","createdAt":10,"startedAt":11,
             "steps":[{"id":"1","title":"Fix bug","state":"running","sessions":["sess-w1"]}]}
            """#)
        let store = WorkspaceStore(config: config, initialDocument: doc)

        // Blank prompt refused.
        do {
            _ = try await store.steerBotWork(workId: "w-del-run", prompt: "   ", messageId: nil)
            XCTFail("Expected blank prompt refusal")
        } catch {}

        // Proposed work refused.
        do {
            _ = try await store.steerBotWork(workId: "w-prop", prompt: "Hi", messageId: nil)
            XCTFail("Expected proposed work refusal")
        } catch {}

        // Offline host refused (host device "mac" is offline), and BotWork row is never mutated.
        let before = store.work(id: "w-del-run")
        do {
            _ = try await store.steerBotWork(workId: "w-del-run", prompt: "Change approach", messageId: "m1")
            XCTFail("Expected offline host error")
        } catch {}
        XCTAssertEqual(store.work(id: "w-del-run"), before)
    }
}
