import XCTest
@testable import Cypher

final class NotificationTests: XCTestCase {
    private var info: [AnyHashable: Any] {
        [
            "cypher": [
                "version": 1, "scope": String(repeating: "a", count: 64),
                "eventId": UUID().uuidString, "chatId": "chat", "projectId": "project", "kind": "completed",
            ]
        ]
    }
    func testStrictPayloadParsingNeverAcceptsURLsOrForeignShapes() throws {
        XCTAssertNotNil(PushPayload.parse(info))
        XCTAssertNil(PushPayload.parse(["aps": ["alert": "arbitrary"]]))
        var bad = info["cypher"] as! [String: Any]
        bad["chatId"] = "https://example.com"
        XCTAssertNil(PushPayload.parse(["cypher": bad]))
        bad["chatId"] = "chat"
        bad["scope"] = "other-account"
        XCTAssertNil(PushPayload.parse(["cypher": bad]))
        bad["scope"] = String(repeating: "a", count: 64)
        bad["kind"] = "tool-output"
        XCTAssertNil(PushPayload.parse(["cypher": bad]))
    }
    func testWorkspaceFieldsParseStrictlyAndNeverTurnIntoASessionNotice() throws {
        var fields = info["cypher"] as! [String: Any]
        fields["chatId"] = "chat-atlas"
        fields["projectId"] = "bot-atlas"
        fields["workspaceId"] = "bot-atlas"
        let plain = try XCTUnwrap(PushPayload.parse(["cypher": fields]))
        XCTAssertEqual(plain.workspaceId, "bot-atlas")
        XCTAssertNil(plain.item)
        for (kind, item) in [
            ("plan", PushItem.plan("work-1")), ("approval", .approval("work-1")), ("review", .review("work-1")),
            ("asking", .asking("work-1")), ("routine", .routine("work-1")),
        ] {
            fields["itemKind"] = kind
            fields["itemId"] = "work-1"
            XCTAssertEqual(PushPayload.parse(["cypher": fields])?.item, item, kind)
        }
        // A kind this build doesn't know, a malformed id or half an item:
        // the tap still opens the workspace.
        let partial: [(Any, Any?)] = [
            ("future_item", "work-1"), ("plan", "https://example.com"), ("plan", ""), ("plan", nil), (7, "work-1"),
            ("plan", 7),
        ]
        for (kind, id) in partial {
            fields["itemKind"] = kind
            fields["itemId"] = id
            let payload = try XCTUnwrap(PushPayload.parse(["cypher": fields]), "\(kind) \(String(describing: id))")
            XCTAssertEqual(payload.workspaceId, "bot-atlas")
            XCTAssertNil(payload.item)
        }
        fields["itemId"] = nil
        fields["itemKind"] = nil
        // A workspace id that isn't a plain id is a foreign shape: dropped,
        // never routed as a session notice.
        let malformed: [Any] = ["https://example.com", "", String(repeating: "b", count: 129), "a/b", 7, ["x"]]
        for bad in malformed {
            fields["workspaceId"] = bad
            XCTAssertNil(PushPayload.parse(["cypher": fields]), "\(bad)")
        }
        // Item fields without a workspace mean nothing: a session notice.
        var session = info["cypher"] as! [String: Any]
        session["itemKind"] = "plan"
        session["itemId"] = "work-1"
        let parsed = try XCTUnwrap(PushPayload.parse(["cypher": session]))
        XCTAssertNil(parsed.workspaceId)
        XCTAssertNil(parsed.item)
    }
    func testDefaultPolicyIsSmartAndDoesNotEnableIndependentSubagentResults() throws {
        var prefs = NotificationPreferences()
        let payload = try XCTUnwrap(PushPayload.parse(info))
        XCTAssertEqual(prefs.mode, .always)
        XCTAssertFalse(prefs.subagents)
        XCTAssertTrue(prefs.permits(payload))
        prefs.mutedProjects = ["project"]
        XCTAssertFalse(prefs.permits(payload))
        prefs.mutedProjects = []
        XCTAssertTrue(prefs.permits(payload))
    }

    func testPhase1AdditiveFieldsParseLenientlyAndRespectWorkspacePrivacy() throws {
        var sessionFields = info["cypher"] as! [String: Any]
        sessionFields["kind"] = "input"
        sessionFields["eventKind"] = "permission_warning"
        sessionFields["sourceKind"] = "session"
        sessionFields["projectName"] = "  cypher\n\tapp\u{0007}  "
        let session = try XCTUnwrap(PushPayload.parse(["cypher": sessionFields]))
        XCTAssertEqual(session.eventKind, .permissionWarning)
        XCTAssertEqual(session.sourceKind, .session)
        XCTAssertEqual(session.projectName, "cypher app")
        XCTAssertEqual(session.title, "High-risk approval needed")

        // Unknown future eventKind/sourceKind or wrong types must not drop the push.
        var futureFields = info["cypher"] as! [String: Any]
        futureFields["eventKind"] = "future_event_v2"
        futureFields["sourceKind"] = "future_source_v2"
        futureFields["projectName"] = 42
        let future = try XCTUnwrap(PushPayload.parse(["cypher": futureFields]))
        XCTAssertNil(future.eventKind)
        XCTAssertNil(future.sourceKind)
        XCTAssertNil(future.projectName)
        XCTAssertEqual(future.resolvedEventKind, .sessionCompleted)
        XCTAssertEqual(future.resolvedSourceKind, .session)

        // Workspace notices always omit projectName on wire parsing even if supplied.
        var wsFields = info["cypher"] as! [String: Any]
        wsFields["kind"] = "completed"
        wsFields["eventKind"] = "reminder"
        wsFields["sourceKind"] = "routine"
        wsFields["projectId"] = "bot-atlas"
        wsFields["workspaceId"] = "bot-atlas"
        wsFields["itemKind"] = "routine"
        wsFields["itemId"] = "routine-release"
        wsFields["projectName"] = "Secret Bot Name"
        let ws = try XCTUnwrap(PushPayload.parse(["cypher": wsFields]))
        XCTAssertEqual(ws.eventKind, .reminder)
        XCTAssertEqual(ws.sourceKind, .routine)
        XCTAssertEqual(ws.item, .routine("routine-release"))
        XCTAssertNil(ws.projectName)

        // Legacy Edge payloads without eventKind/sourceKind derive graceful fallbacks.
        var legacyPlan = info["cypher"] as! [String: Any]
        legacyPlan["kind"] = "input"
        legacyPlan["projectId"] = "bot-atlas"
        legacyPlan["workspaceId"] = "bot-atlas"
        legacyPlan["itemKind"] = "plan"
        legacyPlan["itemId"] = "work-1"
        let parsedLegacyPlan = try XCTUnwrap(PushPayload.parse(["cypher": legacyPlan]))
        XCTAssertNil(parsedLegacyPlan.eventKind)
        XCTAssertEqual(parsedLegacyPlan.resolvedEventKind, .planProposed)
        XCTAssertEqual(parsedLegacyPlan.resolvedSourceKind, .plan)
        XCTAssertEqual(parsedLegacyPlan.title, "Plan awaiting approval")
    }

    func testPreferencesBackwardCompatibilityAndEventKindGating() throws {
        // Older server JSON omits standingRoutines -> defaults to false.
        let legacyJSON = Data(
            #"{"mode":"always","completed":true,"failed":true,"input":true,"subagents":false,"mutedProjects":["p1"]}"#
                .utf8)
        let decoded = try JSONDecoder().decode(NotificationPreferences.self, from: legacyJSON)
        XCTAssertFalse(decoded.standingRoutines)
        XCTAssertEqual(decoded.mutedProjects, ["p1"])

        // Encoding always writes standingRoutines matching Edge PUT /notifications/settings.
        var encodedPrefs = decoded
        encodedPrefs.standingRoutines = true
        let encodedObj =
            try JSONSerialization.jsonObject(with: JSONEncoder().encode(encodedPrefs)) as? [String: Any]
        XCTAssertEqual(encodedObj?["standingRoutines"] as? Bool, true)

        let scope = String(repeating: "a", count: 64)
        func makePayload(
            projectId: String = "space-1",
            workspaceId: String? = nil,
            kind: String,
            eventKind: NotificationEventKind,
            sourceKind: NotificationSourceKind,
            item: PushItem? = nil
        ) -> PushPayload {
            PushPayload(
                eventId: UUID().uuidString, scope: scope, chatId: "chat-1", projectId: projectId, kind: kind,
                workspaceId: workspaceId, item: item, eventKind: eventKind, sourceKind: sourceKind)
        }

        // Reminder bypasses completed/standingRoutines, but muted workspace still drops it.
        var prefs = NotificationPreferences(
            completed: false, failed: false, input: false, subagents: false, standingRoutines: false,
            mutedProjects: [])
        let reminder = makePayload(
            projectId: "bot-1", workspaceId: "bot-1", kind: "completed", eventKind: .reminder,
            sourceKind: .routine, item: .routine("r-once"))
        XCTAssertTrue(prefs.permits(reminder, standingRoutine: true))
        prefs.mutedProjects = ["bot-1"]
        XCTAssertFalse(prefs.permits(reminder, standingRoutine: true))

        // Standing routine_completed is gated by standingRoutines; topic-scoped by completed.
        let routineDone = makePayload(
            projectId: "bot-1", workspaceId: "bot-1", kind: "completed", eventKind: .routineCompleted,
            sourceKind: .routine, item: .routine("r-daily"))
        prefs = NotificationPreferences(completed: true, standingRoutines: false)
        XCTAssertFalse(prefs.permits(routineDone, standingRoutine: true))
        XCTAssertTrue(prefs.permits(routineDone, standingRoutine: false))

        prefs = NotificationPreferences(completed: false, standingRoutines: true)
        XCTAssertTrue(prefs.permits(routineDone, standingRoutine: true))
        XCTAssertFalse(prefs.permits(routineDone, standingRoutine: false))

        // Plan stopped/completed and topic replied follow completed.
        let planStopped = makePayload(
            projectId: "bot-1", workspaceId: "bot-1", kind: "completed", eventKind: .planStopped,
            sourceKind: .plan, item: .plan("w-1"))
        XCTAssertFalse(prefs.permits(planStopped))
        prefs.completed = true
        XCTAssertTrue(prefs.permits(planStopped))

        // Failures follow failed; standingRoutines=false never suppresses routine_failed.
        let routineFailed = makePayload(
            projectId: "bot-1", workspaceId: "bot-1", kind: "failed", eventKind: .routineFailed,
            sourceKind: .routine, item: .routine("r-daily"))
        prefs = NotificationPreferences(completed: false, failed: true, input: false, standingRoutines: false)
        XCTAssertTrue(prefs.permits(routineFailed, standingRoutine: true))
        prefs.failed = false
        XCTAssertFalse(prefs.permits(routineFailed, standingRoutine: true))

        // Subagent outcomes require subagents=true; subagent asks only require input=true.
        let subagentDone = makePayload(
            kind: "completed", eventKind: .subagentCompleted, sourceKind: .subagent)
        let subagentFailed = makePayload(
            kind: "failed", eventKind: .subagentFailed, sourceKind: .subagent)
        let subagentAsk = makePayload(
            kind: "input", eventKind: .permissionCommand, sourceKind: .subagent)
        prefs = NotificationPreferences(completed: true, failed: true, input: true, subagents: false)
        XCTAssertFalse(prefs.permits(subagentDone))
        XCTAssertFalse(prefs.permits(subagentFailed))
        XCTAssertTrue(prefs.permits(subagentAsk))
        prefs.subagents = true
        XCTAssertTrue(prefs.permits(subagentDone))
        XCTAssertTrue(prefs.permits(subagentFailed))
        prefs.input = false
        XCTAssertFalse(prefs.permits(subagentAsk))
    }

    @MainActor
    func testRichBannerFormatterResolvesDecryptedLocalContextAndGracefulFallbacks() {
        let demo = DemoDataset.standard()
        let scope = String(repeating: "a", count: 64)

        // Distinct SF Symbols across all 10 semantic categories.
        let categorySymbols: [NotificationEventKind] = [
            .permissionWarning, .permissionCommand, .question, .goalBlocked,
            .planProposed, .botApproval, .peerReview, .sessionFailed,
            .reminder, .routineCompleted, .sessionCompleted,
        ]
        let uniqueSymbols = Set(categorySymbols.map { NotificationBannerFormatter.icon(for: $0).symbol })
        XCTAssertEqual(uniqueSymbols.count, categorySymbols.count)

        // 1. Project session permission warning with decrypted title & ask metadata.
        demo.sessions["chat-veil"] = SessionRow(
            chatId: "chat-veil", deviceId: "dev-mac", status: .awaitingInput, updatedAt: nowMs(),
            asking: SessionAsk(
                requestId: "req-1", askedAt: nowMs(), permission: "escalate", tone: "warning",
                askedBy: "reviewer"))
        let permPush = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-veil", projectId: "space-cypher",
            kind: "input", eventKind: .permissionWarning, sourceKind: .subagent, projectName: "cypher")
        let permBanner = NotificationBannerFormatter.format(permPush, data: demo)
        XCTAssertEqual(permBanner.symbol, "exclamationmark.shield.fill")
        XCTAssertEqual(permBanner.tone, .warning)
        XCTAssertEqual(permBanner.title, "High-risk approval needed")
        XCTAssertEqual(permBanner.place, "cypher")
        XCTAssertTrue(permBanner.detail.contains("reviewer requested high-risk command execution"))

        // 2. Blocked goal resolves decrypted goal reason locally.
        demo.sessions["chat-veil"] = SessionRow(
            chatId: "chat-veil", deviceId: "dev-mac", status: .awaitingInput, updatedAt: nowMs(),
            asking: SessionAsk(
                requestId: "goal:g-1", askedAt: nowMs(),
                goal: GoalAsk(goalId: "g-1", objective: "Ship build", reason: "Need staging credentials")))
        let goalPush = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-veil", projectId: "space-cypher",
            kind: "input", eventKind: .goalBlocked, sourceKind: .session)
        let goalBanner = NotificationBannerFormatter.format(goalPush, data: demo)
        XCTAssertEqual(goalBanner.symbol, "flag.fill")
        XCTAssertEqual(goalBanner.title, "Goal blocked")
        XCTAssertTrue(goalBanner.detail.contains("Need staging credentials"))

        // 3. Proposed plan resolves workspace name + plan title + step count.
        let planPush = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-atlas-topic-billing",
            projectId: DemoDataset.atlasId, kind: "input", workspaceId: DemoDataset.atlasId,
            item: .plan("work-rounding"), eventKind: .planProposed, sourceKind: .plan)
        let planBanner = NotificationBannerFormatter.format(planPush, data: demo)
        XCTAssertEqual(planBanner.symbol, "checklist")
        XCTAssertEqual(planBanner.title, "Plan awaiting approval")
        XCTAssertEqual(planBanner.place, "Atlas")
        XCTAssertTrue(planBanner.detail.contains("Fix invoice rounding in CSV exports"))
        XCTAssertTrue(planBanner.detail.contains("3 steps"))

        // 4. Approval resolves workspace name + decrypted action & reason.
        let approvalPush = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-atlas",
            projectId: DemoDataset.atlasId, kind: "input", workspaceId: DemoDataset.atlasId,
            item: .approval("approval-staging"), eventKind: .botApproval, sourceKind: .plan)
        let approvalBanner = NotificationBannerFormatter.format(approvalPush, data: demo)
        XCTAssertEqual(approvalBanner.symbol, "hand.raised.circle")
        XCTAssertEqual(approvalBanner.place, "Atlas")
        XCTAssertTrue(approvalBanner.detail.contains("Start a session in webapp"))

        // 5. Peer review resolves peer name + question.
        let reviewPush = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-atlas",
            projectId: DemoDataset.atlasId, kind: "input", workspaceId: DemoDataset.atlasId,
            item: .review("ex-review"), eventKind: .peerReview, sourceKind: .topic)
        let reviewBanner = NotificationBannerFormatter.format(reviewPush, data: demo)
        XCTAssertEqual(reviewBanner.symbol, "paperplane")
        XCTAssertEqual(reviewBanner.place, "Atlas")
        XCTAssertTrue(reviewBanner.detail.hasPrefix("Reply to Ledger — "))

        // 6. Routine & reminder resolve routine name + summary/prompt.
        let reminderPush = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-atlas",
            projectId: DemoDataset.atlasId, kind: "completed", workspaceId: DemoDataset.atlasId,
            item: .routine("routine-release"), eventKind: .reminder, sourceKind: .routine)
        let reminderBanner = NotificationBannerFormatter.format(reminderPush, data: demo)
        XCTAssertEqual(reminderBanner.symbol, "bell.fill")
        XCTAssertEqual(reminderBanner.title, "Reminder")
        XCTAssertEqual(reminderBanner.place, "Atlas")
        XCTAssertTrue(reminderBanner.detail.contains("Cut the 0.9 release"))

        // 7. Secondary parallel topic reply resolves segment title & workspace name.
        let topicPush = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-atlas-topic-auth",
            projectId: DemoDataset.atlasId, kind: "completed", workspaceId: DemoDataset.atlasId,
            eventKind: .topicReplied, sourceKind: .topic)
        let topicBanner = NotificationBannerFormatter.format(topicPush, data: demo)
        XCTAssertEqual(topicBanner.symbol, "checkmark.circle.fill")
        XCTAssertEqual(topicBanner.place, "Atlas")
        XCTAssertTrue(topicBanner.detail.contains("Auth token refresh"))

        // 8. Unhydrated / nil workspace data falls back gracefully to semantic copy.
        let coldSessionBanner = NotificationBannerFormatter.format(permPush, data: nil)
        XCTAssertEqual(coldSessionBanner.place, "cypher")
        XCTAssertEqual(coldSessionBanner.detail, "A subagent is waiting for your approval.")

        let missingPlanPush = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-atlas",
            projectId: DemoDataset.atlasId, kind: "input", workspaceId: DemoDataset.atlasId,
            item: .plan("work-not-yet-synced"), eventKind: .planProposed, sourceKind: .plan)
        let coldPlanBanner = NotificationBannerFormatter.format(missingPlanPush, data: demo)
        XCTAssertEqual(coldPlanBanner.place, "Atlas")
        XCTAssertEqual(coldPlanBanner.detail, "Open Cypher to review the proposed plan.")
    }
    func testLeaseEpochsAndOfflineRevocationsSurviveSerialization() throws {
        var state = PushRegistrationState()
        let first = state.nextEpoch()
        state.binding = PushBinding(
            account: "account-a", baseURL: URL(string: "https://edge.test")!,
            scope: String(repeating: "a", count: 64), bindingId: String(repeating: "b", count: 64),
            lease: UUID().uuidString, epoch: first)
        state.retire()
        XCTAssertNil(state.binding)
        XCTAssertEqual(state.revocations.count, 1)
        XCTAssertGreaterThan(state.revocations[0].epoch, first)
        let next = state.nextEpoch()
        XCTAssertGreaterThan(next, state.revocations[0].epoch)
        let restored = try JSONDecoder().decode(PushRegistrationState.self, from: JSONEncoder().encode(state))
        XCTAssertEqual(restored.installationId, state.installationId)
        XCTAssertEqual(restored.epoch, next)
        XCTAssertEqual(restored.revocations.first?.binding.account, "account-a")
    }
    func testAPNsEnvironmentMatchesBuildConfiguration() {
        #if DEBUG || CYPHER_DEVELOPMENT
            XCTAssertEqual(Bundle.main.object(forInfoDictionaryKey: "CypherAPNSEnvironment") as? String, "development")
        #else
            XCTAssertEqual(Bundle.main.object(forInfoDictionaryKey: "CypherAPNSEnvironment") as? String, "production")
        #endif
    }
    func testInvalidatedAuthConfigCannotRefreshOrClearANewAccount() async {
        let config = AppConfig(
            edgeURL: URL(string: "https://edge.test")!, mode: .workos,
            userId: "old", orgId: "org", deviceId: "phone", deviceName: "Test",
            tokens: AuthTokens(accessToken: "old-access", refreshToken: "old-refresh"))
        config.invalidate()
        let previous = Keychain.load(key: "accessToken")
        let previousRefresh = Keychain.load(key: "refreshToken")
        defer {
            if let previous { Keychain.save(previous, key: "accessToken") } else { Keychain.delete(key: "accessToken") }
            if let previousRefresh {
                Keychain.save(previousRefresh, key: "refreshToken")
            } else {
                Keychain.delete(key: "refreshToken")
            }
        }
        let saveStatus = Keychain.save("new-account", key: "accessToken")
        XCTAssertEqual(saveStatus, 0, "Keychain fixture setup must succeed before testing invalidation")
        let token = await config.currentToken()
        XCTAssertNil(token)
        XCTAssertTrue(Keychain.load(key: "accessToken") == "new-account")
    }

    func testLateRefreshCannotRestoreSignedOutCredentials() async {
        let gate = NotificationRefreshProbe()
        let config = AppConfig(
            edgeURL: URL(string: "https://edge.test")!, mode: .workos,
            userId: "old", orgId: "org", deviceId: "phone", deviceName: "Test",
            tokens: AuthTokens(accessToken: "a.eyJleHAiOjF9.b", refreshToken: "expired"))
        var client = AuthClient(baseURL: config.edgeURL)
        client.perform = { request in await gate.wait(request) }
        config.makeClient = { _ in client }
        let task = Task { await config.currentToken() }
        while !(await gate.entered) { await Task.yield() }
        config.invalidate()
        let previous = Keychain.load(key: "accessToken")
        let previousRefresh = Keychain.load(key: "refreshToken")
        defer {
            if let previous { Keychain.save(previous, key: "accessToken") } else { Keychain.delete(key: "accessToken") }
            if let previousRefresh {
                Keychain.save(previousRefresh, key: "refreshToken")
            } else {
                Keychain.delete(key: "refreshToken")
            }
        }
        let saveStatus = Keychain.save("new-account", key: "accessToken")
        XCTAssertEqual(saveStatus, 0, "Keychain fixture setup must succeed before testing late refresh")
        await gate.finish()
        let result = await task.value
        XCTAssertNil(result)
        XCTAssertTrue(Keychain.load(key: "accessToken") == "new-account")
    }
}

private actor NotificationRefreshProbe {
    var entered = false
    private var continuation: CheckedContinuation<(Data, HTTPURLResponse), Never>?
    func wait(_ request: URLRequest) async -> (Data, HTTPURLResponse) {
        entered = true
        return await withCheckedContinuation { continuation = $0 }
    }
    func finish() {
        continuation?.resume(
            returning: (
                Data(#"{"accessToken":"late-old-access","refreshToken":"late-old-refresh"}"#.utf8),
                HTTPURLResponse(
                    url: URL(string: "https://edge.test/auth/refresh")!,
                    statusCode: 200, httpVersion: nil, headerFields: nil)!
            ))
        continuation = nil
    }
}

final class NotificationBadgeTests: XCTestCase {
    func testBadgeOnlyAndAlertPayloadsCarryTheSameSnapshot() {
        for kind in ["badge", "completed"] {
            let fields: [String: Any] = [
                "version": 1, "scope": String(repeating: "a", count: 64),
                "kind": kind, "badgeCount": 3, "badgeRevision": 12,
            ]
            XCTAssertEqual(
                NotificationBadge.parse(["cypher": fields]),
                NotificationBadge(scope: String(repeating: "a", count: 64), badgeCount: 3, badgeRevision: 12))
        }
    }

    func testZeroClearsAndMalformedOrLegacyPayloadsAreIgnored() {
        let fields: [String: Any] = [
            "version": 1, "scope": String(repeating: "a", count: 64),
            "badgeCount": 0, "badgeRevision": 1,
        ]
        XCTAssertEqual(NotificationBadge.parse(["cypher": fields])?.badgeCount, 0)
        for (key, value): (String, Any) in [
            ("badgeCount", -1), ("badgeCount", 1.5), ("badgeCount", true),
            ("badgeRevision", -1), ("scope", "bad"), ("version", 2),
        ] {
            var bad = fields
            bad[key] = value
            XCTAssertNil(NotificationBadge.parse(["cypher": bad]))
        }
        XCTAssertNil(NotificationBadge.parse(["cypher": ["version": 1]]))
    }
}
