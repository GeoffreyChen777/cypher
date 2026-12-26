import XCTest
import UserNotifications
@testable import Cypher

@MainActor
private final class NotificationFixture {
    let controller = NotificationController()
    var storage: String?
    var permission: UNAuthorizationStatus = .notDetermined
    var preferences = NotificationPreferences()
    var registrations: [[String: Any]] = []
    var revocations: [URLRequest] = []
    var activities: [[String: Any]] = []
    var settingsReads = 0
    var readEventIds: [String] = []
    var badgeCount = 0
    var badgeRevision = 0
    var includeRegisterBadge = false
    var appliedBadges: [Int] = []
    var badgesOn = true
    var osToken = Data(repeating: 7, count: 32)
    var environment = "development"
    var clock: ContinuousClock.Instant = ContinuousClock.now
    var leases: [String: String] = [:]
    init() {
        controller.readRegistration = { [weak self] in self?.storage }
        controller.writeRegistration = { [weak self] text in
            self?.storage = text
            return self != nil
        }
        controller.authorization = { [weak self] in self?.permission ?? .notDetermined }
        controller.requestPermission = { [weak self] in
            self?.permission = .authorized
            return true
        }
        controller.registerWithOS = { [weak self] in
            guard let self else { return }
            self.controller.receivedToken(self.osToken)
        }
        controller.clearDelivered = {}
        controller.setBadge = { [weak self] count in self?.appliedBadges.append(count) }
        controller.badgeAuthorization = { [weak self] in self?.badgesOn ?? true }
        controller.monotonicNow = { [weak self] in self?.clock ?? ContinuousClock.now }
        controller.apnsEnvironment = { [weak self] in self?.environment }
        controller.perform = { [weak self] request in
            guard let self, let url = request.url else { throw RelayError.notConnected }
            let scope = String(
                repeating: request.value(forHTTPHeaderField: "Authorization")?.contains("alice") == true ? "a" : "b",
                count: 64)
            var body: [String: Any] = ["ok": true]
            if url.path.hasSuffix("/settings") {
                if request.httpMethod == "PUT", let data = request.httpBody {
                    preferences = try JSONDecoder().decode(NotificationPreferences.self, from: data)
                } else {
                    settingsReads += 1
                }
                let settings = try JSONSerialization.jsonObject(with: JSONEncoder().encode(preferences))
                body = ["scope": scope, "available": true, "settings": settings]
            } else if url.path.hasSuffix("/register"), let data = request.httpBody {
                let registration = try JSONSerialization.jsonObject(with: data) as! [String: Any]
                registrations.append(registration)
                let key = "\(scope)/\(registration["epoch"]!)"
                let lease = leases[key] ?? UUID().uuidString.lowercased()
                leases[key] = lease
                body = ["scope": scope, "bindingId": String(repeating: "c", count: 64), "lease": lease]
                if includeRegisterBadge {
                    body["badgeCount"] = badgeCount
                    body["badgeRevision"] = badgeRevision
                }
            } else if url.path.hasSuffix("/revoke") {
                revocations.append(request)
            } else if url.path.hasSuffix("/activity"), let data = request.httpBody {
                let activity = try JSONSerialization.jsonObject(with: data) as! [String: Any]
                activities.append(activity)
                body = [
                    "ok": true, "scope": scope,
                    "readEventIds": activity["foreground"] as? Bool == true && activity["chatId"] as? String == "chat"
                        ? readEventIds : [],
                ]
            }
            if url.path.hasSuffix("/settings") || url.path.hasSuffix("/activity") {
                body["badgeCount"] = badgeCount
                body["badgeRevision"] = badgeRevision
                body["scope"] = scope
            }
            return (
                try JSONSerialization.data(withJSONObject: body),
                HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: nil)!
            )
        }
    }
    func bind(_ user: String = "alice") {
        controller.bind(
            AppConfig(
                edgeURL: URL(string: "http://127.0.0.1:1")!, mode: .dev,
                userId: user, orgId: "org", deviceId: "phone", deviceName: "Test", devBearer: "\(user)@org"))
    }
}

@MainActor
final class NotificationControllerTests: XCTestCase {
    private func wait(
        file: StaticString = #filePath, line: UInt = #line, _ condition: @MainActor () -> Bool
    ) async throws {
        try await waitUntil("the notification operation to settle", file: file, line: line, condition)
    }
    private func payload(_ character: Character = "a") -> PushPayload {
        PushPayload(
            eventId: UUID().uuidString, scope: String(repeating: String(character), count: 64),
            chatId: "chat", projectId: "project", kind: "completed")
    }

    func testRegistrationRequiresConsentAndRevalidationIsIdempotent() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        f.bind()
        try await wait { f.controller.available }
        XCTAssertTrue(f.registrations.isEmpty)
        await f.controller.enable()
        try await wait { f.controller.registered }
        let epoch = try XCTUnwrap(f.registrations.first?["epoch"] as? Int)
        await f.controller.refresh()
        XCTAssertTrue(f.controller.registered)
        XCTAssertTrue(f.registrations.allSatisfy { $0["epoch"] as? Int == epoch })
        XCTAssertEqual(f.leases.count, 1, "Foreground refresh must not invalidate pending recipients")
    }

    func testLogoutRevokesWithoutRefreshingOrSendingAccountAuthorization() async throws {
        let f = NotificationFixture()
        f.bind()
        try await wait { f.controller.available }
        await f.controller.enable()
        try await wait { f.controller.registered }
        f.controller.disconnect()
        try await wait { !f.revocations.isEmpty }
        XCTAssertNil(f.revocations[0].value(forHTTPHeaderField: "Authorization"))
        XCTAssertNil(f.controller.scope)
        f.bind("bob")
        defer { f.controller.disconnect() }
        try await wait { f.controller.scope == String(repeating: "b", count: 64) }
        f.controller.receive(payload("a"), tapped: true)
        XCTAssertNil(f.controller.pendingNavigation)
    }

    func testColdStartTapWaitsForTheMatchingAuthenticatedWorkspace() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        let push = payload()
        f.controller.receive(push, tapped: true)
        XCTAssertNil(f.controller.pendingNavigation)
        f.bind()
        try await wait { f.controller.pendingNavigation != nil }
        XCTAssertEqual(f.controller.pendingNavigation, push)
    }

    func testForegroundSameChatIsQuietAndOtherPagesReceiveOnlyOneInAppNotice() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        f.bind()
        try await wait { f.controller.scope != nil }
        f.controller.viewing("chat")
        let viewed = payload()
        f.controller.receive(viewed, tapped: false)
        XCTAssertNil(f.controller.banner)
        f.controller.viewing(nil)
        f.controller.receive(viewed, tapped: false)
        XCTAssertNil(f.controller.banner, "Already viewed events must not reappear")
        let other = payload()
        f.controller.receive(other, tapped: false)
        XCTAssertEqual(f.controller.banner, other)
        f.controller.banner = nil
        f.controller.receive(other, tapped: false)
        XCTAssertNil(f.controller.banner)
    }

    func testReadReceiptStaysSilentAfterLeavingAndDoesNotHideAFutureEvent() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        f.bind()
        try await wait { f.controller.scope != nil }
        let read = payload()
        f.readEventIds = [read.eventId]
        // No transcript data is supplied: entering alone is the chosen policy.
        f.controller.viewing("chat")
        try await wait { f.activities.contains { $0["chatId"] as? String == "chat" } }
        // Give the activity response a turn to apply its concrete event IDs.
        await Task.yield()
        f.controller.viewing(nil)
        f.controller.receive(read, tapped: false)
        XCTAssertNil(f.controller.banner)
        let future = payload()
        f.controller.receive(future, tapped: false)
        XCTAssertEqual(f.controller.banner, future)
    }

    func testQuickNavigationCapturesDistinctActivityStatesWithIncreasingSequences() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        f.bind()
        try await wait { f.controller.available && !f.activities.isEmpty }
        let baseline = f.activities.count
        f.controller.viewing("chat")
        f.controller.viewing(nil)
        try await wait { f.activities.count >= baseline + 2 }
        // Each report captures its sequence synchronously, but asynchronous
        // authentication/transport may deliver them in either order. Assert
        // navigation order via the wire sequence, not task scheduling order.
        let reports = f.activities.dropFirst(baseline).sorted {
            ($0["sequence"] as? Int ?? 0) < ($1["sequence"] as? Int ?? 0)
        }
        XCTAssertEqual(reports.count, 2)
        XCTAssertEqual(reports.first?["chatId"] as? String, "chat")
        XCTAssertTrue(reports.last?["chatId"] is NSNull)
        XCTAssertLessThan(
            try XCTUnwrap(reports.first?["sequence"] as? Int),
            try XCTUnwrap(reports.last?["sequence"] as? Int))
    }

    func testReadReceiptFromOldAccountCannotSilenceTheNewAccount() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        f.bind()
        try await wait { f.controller.scope != nil }
        let oldPerform = f.controller.perform
        let event = payload("b")
        var release: CheckedContinuation<Void, Never>?
        f.controller.perform = { request in
            if request.url?.path.hasSuffix("/activity") == true,
                let data = request.httpBody,
                let body = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                body["chatId"] as? String == "chat"
            {
                await withCheckedContinuation { release = $0 }
                return (
                    try JSONSerialization.data(withJSONObject: [
                        "scope": String(repeating: "b", count: 64), "readEventIds": [event.eventId],
                    ]), HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!
                )
            }
            return try await oldPerform(request)
        }
        f.controller.viewing("chat")
        try await wait { release != nil }
        f.bind("bob")
        try await wait { f.controller.scope == String(repeating: "b", count: 64) }
        XCTAssertNil(f.controller.currentChat)
        release?.resume()
        await Task.yield()
        f.controller.receive(event, tapped: false)
        XCTAssertEqual(f.controller.banner, event)
    }

    func testActivitySequenceSurvivesControllerRecreation() async throws {
        let first = NotificationFixture()
        first.bind()
        try await wait { !first.activities.isEmpty }
        let sequence = try XCTUnwrap(first.activities.last?["sequence"] as? Int)
        let storage = first.storage
        first.controller.disconnect()
        let second = NotificationFixture()
        defer { second.controller.disconnect() }
        second.storage = storage
        second.bind()
        try await wait { !second.activities.isEmpty }
        XCTAssertGreaterThan(try XCTUnwrap(second.activities.first?["sequence"] as? Int), sequence)
        XCTAssertEqual(first.activities.first?["clientId"] as? String, second.activities.first?["clientId"] as? String)
    }

    func testAuthoritativeBadgeDoesNotClearOnHomeAndUpdatesOnReadAndLogout() async throws {
        let f = NotificationFixture()
        f.badgeCount = 3
        f.badgeRevision = 4
        f.bind()
        try await wait { f.appliedBadges.last == 3 }
        f.controller.viewing(nil)
        await Task.yield()
        XCTAssertEqual(f.controller.badgeCount, 3)
        f.badgeCount = 2
        f.badgeRevision = 5
        f.controller.viewing("chat")
        try await wait { f.appliedBadges.last == 2 }
        f.controller.disconnect()
        try await wait { f.appliedBadges.last == 0 }
    }

    func testBadgeSnapshotsAreScopedAbsoluteAndMonotonic() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        f.bind()
        try await wait { f.controller.scope != nil }
        let scope = String(repeating: "a", count: 64)
        f.controller.receiveBadge(NotificationBadge(scope: scope, badgeCount: 2, badgeRevision: 10))
        f.controller.receiveBadge(NotificationBadge(scope: scope, badgeCount: 2, badgeRevision: 10))
        try await wait { f.appliedBadges.last == 2 }
        XCTAssertEqual(f.controller.badgeCount, 2, "Retries do not increment")
        f.controller.receiveBadge(NotificationBadge(scope: scope, badgeCount: 0, badgeRevision: 11))
        f.controller.receiveBadge(NotificationBadge(scope: scope, badgeCount: 3, badgeRevision: 9))
        f.controller.receiveBadge(
            NotificationBadge(scope: String(repeating: "b", count: 64), badgeCount: 8, badgeRevision: 50))
        try await wait { f.appliedBadges.last == 0 }
        XCTAssertEqual(f.controller.badgeCount, 0)
    }

    func testBadgesSwitchedOffInIOSSettingsAreSurfaced() async throws {
        let f = NotificationFixture()
        f.permission = .authorized
        f.badgesOn = false
        f.bind()
        try await wait { f.controller.permission == "Allowed" }
        XCTAssertFalse(f.controller.badgesAllowed, "Alerts allowed with Badges off must not look healthy")
        f.badgesOn = true
        await f.controller.refresh()
        XCTAssertTrue(f.controller.badgesAllowed, "Turning Badges back on is picked up on refresh")
    }

    func testLateSystemBadgeWriteCannotWinAfterLogout() async throws {
        let f = NotificationFixture()
        f.bind()
        try await wait { f.controller.scope != nil }
        var release: CheckedContinuation<Void, Never>?
        f.controller.setBadge = { [weak f] count in
            if count == 7 { await withCheckedContinuation { release = $0 } }
            f?.appliedBadges.append(count)
        }
        f.controller.receiveBadge(
            NotificationBadge(scope: String(repeating: "a", count: 64), badgeCount: 7, badgeRevision: 10))
        try await wait { release != nil }
        f.controller.disconnect()
        release?.resume()
        try await wait { f.appliedBadges.last == 0 && f.appliedBadges.contains(7) }
    }

    func testSkipDuplicateRegisterOnForegroundAndDuplicateTokenCallbacks() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        f.bind()
        try await wait { f.controller.available }

        // First enable registers exactly once (no double POST from registerWithOS + registerToken).
        await f.controller.enable()
        try await wait { f.controller.registered }
        await Task.yield()
        XCTAssertEqual(f.registrations.count, 1)

        // Foreground refresh, forced Settings open (no error), and duplicate APNs callback all skip register.
        await f.controller.refresh(force: false)
        await f.controller.refresh(force: true)
        f.controller.receivedToken(Data(repeating: 7, count: 32))
        await Task.yield()
        XCTAssertEqual(f.registrations.count, 1)

        // Token rotation still retires and registers the new token.
        f.osToken = Data(repeating: 9, count: 32)
        f.controller.receivedToken(f.osToken)
        try await wait { f.registrations.count == 2 }
        XCTAssertEqual(f.registrations.last?["token"] as? String, String(repeating: "09", count: 32))

        // Explicit retry after an error re-registers.
        f.controller.registrationFailed()
        XCTAssertNotNil(f.controller.error)
        await f.controller.refresh(force: true)
        try await wait { f.registrations.count == 3 }
        XCTAssertNil(f.controller.error)
    }

    func testRegisterReplyInlineBadgeUpdatesSystemBadge() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        f.badgeCount = 0
        f.badgeRevision = 1
        f.bind()
        try await wait { f.controller.available }

        f.includeRegisterBadge = true
        f.badgeCount = 4
        f.badgeRevision = 5
        await f.controller.enable()
        try await wait { f.appliedBadges.last == 4 }
        XCTAssertEqual(f.controller.badgeCount, 4)
    }

    func testShortForegroundThrottlesSettingsRefreshWhileForceAndExpiryRefresh() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        f.bind()
        try await wait { f.settingsReads == 1 && !f.activities.isEmpty }
        let baselineActivities = f.activities.count

        // Short background/foreground switch (< 5 min): skips GET /settings, keeps activity transitions.
        f.clock = f.clock + .seconds(15)
        f.controller.setForeground(false)
        try await wait { f.activities.count == baselineActivities + 1 }
        f.clock = f.clock + .seconds(15)
        f.controller.setForeground(true, afterSuspension: false)
        try await wait { f.activities.count == baselineActivities + 2 }
        await f.controller.refresh(force: false)
        XCTAssertEqual(f.settingsReads, 1, "short foreground switch must skip GET /notifications/settings")

        // Settings open passes force: true and refreshes immediately.
        await f.controller.refresh(force: true)
        XCTAssertEqual(f.settingsReads, 2)

        // Post-suspension foreground passes afterSuspension: true -> force: true.
        f.controller.setForeground(false)
        f.controller.setForeground(true, afterSuspension: true)
        try await wait { f.settingsReads == 3 }

        // After >= 5 minutes, unforced refresh reads /settings again.
        f.clock = f.clock + NotificationController.settingsRefreshMinInterval
        await f.controller.refresh(force: false)
        XCTAssertEqual(f.settingsReads, 4)
    }

    func testActivityTransitionsUseWebSocketNotifyFirstAndFallBackToHTTP() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        let scope = String(repeating: "a", count: 64)
        var wsCalls: [(path: String, body: [String: Any])] = []
        var wsMode: String = "ok"
        let readEvent = payload()

        f.controller.notifyOverSocket = { path, data in
            let obj = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
            wsCalls.append((path, obj))
            switch wsMode {
            case "ok":
                let reply: [String: Any] = [
                    "ok": true, "available": true, "scope": scope,
                    "readEventIds": [readEvent.eventId], "badgeCount": 2, "badgeRevision": 12,
                ]
                return (200, try JSONSerialization.data(withJSONObject: reply))
            case "errorStatus":
                return (500, Data(#"{"error":"unavailable"}"#.utf8))
            default:
                throw RegistryNotifyError.disconnected
            }
        }

        f.bind()
        try await wait { f.controller.available && wsCalls.count == 1 }
        XCTAssertEqual(wsCalls[0].path, "activity")
        XCTAssertTrue(f.activities.isEmpty, "WS notify succeeded so HTTP /activity must not be called")
        try await wait { f.appliedBadges.last == 2 }

        // Transition to a chat uses WS notify and applies readEventIds + badge.
        f.controller.viewing("chat")
        try await wait { wsCalls.count == 2 }
        XCTAssertEqual(wsCalls[1].body["chatId"] as? String, "chat")
        XCTAssertTrue(f.activities.isEmpty)
        await Task.yield()
        f.controller.receive(readEvent, tapped: false)
        XCTAssertNil(f.controller.banner, "WS readEventIds must suppress already-read banner")

        // WS throws -> seamless HTTP fallback.
        wsMode = "throw"
        f.badgeCount = 1
        f.badgeRevision = 13
        f.controller.viewing(nil)
        try await wait { f.activities.count == 1 && f.appliedBadges.last == 1 }
        XCTAssertEqual(wsCalls.count, 3)
        XCTAssertTrue(f.activities[0]["chatId"] is NSNull)

        // WS returns non-2xx -> seamless HTTP fallback.
        wsMode = "errorStatus"
        f.badgeCount = 0
        f.badgeRevision = 14
        f.controller.viewing("chat")
        try await wait { f.activities.count == 2 && f.appliedBadges.last == 0 }
        XCTAssertEqual(wsCalls.count, 4)
        XCTAssertEqual(f.activities[1]["chatId"] as? String, "chat")
    }

    func testForegroundGatingHonorsRemindersStandingRoutinesMutedWorkspacesAndSubagents() async throws {
        let f = NotificationFixture()
        defer { f.controller.disconnect() }
        let scope = String(repeating: "a", count: 64)
        f.controller.resolveStandingRoutine = { botId, routineId in
            guard botId == "bot-1" else { return nil }
            return routineId == "routine-standing"
        }
        f.preferences = NotificationPreferences(
            completed: true, failed: true, input: true, subagents: false, standingRoutines: false,
            mutedProjects: [])
        f.bind()
        try await wait { f.controller.scope == scope }

        // Standing routine completion is suppressed while standingRoutines is false.
        let standingPush = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-bot", projectId: "bot-1",
            kind: "completed", workspaceId: "bot-1", item: .routine("routine-standing"),
            eventKind: .routineCompleted, sourceKind: .routine)
        f.controller.receive(standingPush, tapped: false)
        XCTAssertNil(f.controller.banner)

        // Topic-scoped routine completion is permitted under completed=true.
        let topicRoutinePush = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-bot", projectId: "bot-1",
            kind: "completed", workspaceId: "bot-1", item: .routine("routine-topic"),
            eventKind: .routineCompleted, sourceKind: .routine)
        f.controller.receive(topicRoutinePush, tapped: false)
        XCTAssertEqual(f.controller.banner, topicRoutinePush)
        f.controller.banner = nil

        // Turning standingRoutines on via updateSettings persists and permits standing routines.
        var nextPrefs = f.controller.settings
        nextPrefs.standingRoutines = true
        nextPrefs.completed = false
        await f.controller.updateSettings(nextPrefs)
        XCTAssertTrue(f.preferences.standingRoutines)
        let standingPush2 = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-bot", projectId: "bot-1",
            kind: "completed", workspaceId: "bot-1", item: .routine("routine-standing"),
            eventKind: .routineCompleted, sourceKind: .routine)
        f.controller.receive(standingPush2, tapped: false)
        XCTAssertEqual(f.controller.banner, standingPush2)
        f.controller.banner = nil

        // One-time reminder notifies even with completed=false and standingRoutines=false,
        // until its workspace is muted.
        nextPrefs.standingRoutines = false
        await f.controller.updateSettings(nextPrefs)
        let reminderPush = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-bot", projectId: "bot-1",
            kind: "completed", workspaceId: "bot-1", item: .routine("routine-once"),
            eventKind: .reminder, sourceKind: .routine)
        f.controller.receive(reminderPush, tapped: false)
        XCTAssertEqual(f.controller.banner, reminderPush)
        f.controller.banner = nil

        nextPrefs.mutedProjects = ["bot-1"]
        await f.controller.updateSettings(nextPrefs)
        let mutedReminder = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-bot", projectId: "bot-1",
            kind: "completed", workspaceId: "bot-1", item: .routine("routine-once"),
            eventKind: .reminder, sourceKind: .routine)
        f.controller.receive(mutedReminder, tapped: false)
        XCTAssertNil(f.controller.banner)

        // Subagent failure stays off while subagents=false, but subagent permission still shows.
        nextPrefs.mutedProjects = []
        nextPrefs.subagents = false
        await f.controller.updateSettings(nextPrefs)
        let subFail = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-sub", projectId: "space-1",
            kind: "failed", eventKind: .subagentFailed, sourceKind: .subagent)
        f.controller.receive(subFail, tapped: false)
        XCTAssertNil(f.controller.banner)

        let subAsk = PushPayload(
            eventId: UUID().uuidString, scope: scope, chatId: "chat-sub", projectId: "space-1",
            kind: "input", eventKind: .permissionCommand, sourceKind: .subagent)
        f.controller.receive(subAsk, tapped: false)
        XCTAssertEqual(f.controller.banner, subAsk)
    }
}
