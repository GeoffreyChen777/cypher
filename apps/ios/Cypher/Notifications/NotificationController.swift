// Push notifications: permission, APNs registration with the edge, synced
// notification preferences, badge count, in-app banners and tap navigation.

import Foundation
import Observation
import UIKit
import UserNotifications

@MainActor @Observable
final class NotificationController {
    private(set) var settings = NotificationPreferences()
    private(set) var available = false
    private(set) var scope: String?
    private(set) var permission = "Not requested"
    private(set) var busy = false
    private(set) var registered = false
    private(set) var badgeCount = 0
    private var badgeRevision = -1
    /// iOS's own Badges switch for Cypher. Permission granted before the app
    /// asked for `.badge` (or the switch turned off in Settings) leaves alerts
    /// working while `setBadgeCount` silently draws nothing — so surface it.
    private(set) var badgesAllowed = true
    var error: String?
    var banner: PushPayload?
    var pendingNavigation: PushPayload? {
        // A new tap supersedes a board page an earlier one still waits on.
        didSet { if pendingNavigation != nil { pendingBoard = nil } }
    }
    /// The board page a workspace notice's tap opens once the workspace's
    /// screen is up (see `NotificationBoardRequest`).
    var pendingBoard: NotificationBoardRequest?
    var navigationError: String?
    private(set) var currentChat: String?
    static let settingsRefreshMinInterval: Duration = .seconds(5 * 60)

    private var foreground = true
    private var generation = UUID()
    private var config: AppConfig?
    private var saved = PushRegistrationState()
    private var loaded = false
    private var registering = false
    private var seenEvents = Set<String>()
    private var deferredTap: PushPayload?
    private var settingsRevision = 0
    private var lastSettingsRefreshAt: ContinuousClock.Instant?
    private var activityClientId = ""
    @ObservationIgnored private var heartbeat: Task<Void, Never>?
    @ObservationIgnored private var revokeTask: Task<Void, Never>?
    @ObservationIgnored private var badgeTask: Task<Void, Never>?
    // Injectable boundaries keep permission/network/keychain behavior testable
    // without registering a real token or modifying system settings.
    @ObservationIgnored var readRegistration: () -> String? = { Keychain.load(key: NotificationController.storageKey) }
    @ObservationIgnored var writeRegistration: (String) -> Bool = {
        Keychain.save($0, key: NotificationController.storageKey, thisDeviceOnly: true)
        return Keychain.load(key: NotificationController.storageKey) == $0
    }
    @ObservationIgnored var perform: (URLRequest) async throws -> (Data, URLResponse) = {
        try await URLSession.shared.data(for: $0)
    }
    /// Optional RegistryRoom WebSocket transport for `activity` transitions
    /// (N2, docs/design/do-cost.md). Falls back to HTTP when nil, unavailable,
    /// throwing, or returning a non-2xx status.
    @ObservationIgnored var notifyOverSocket: ((String, Data) async throws -> (Int, Data))?
    @ObservationIgnored var authorization: () async -> UNAuthorizationStatus = {
        await UNUserNotificationCenter.current().notificationSettings().authorizationStatus
    }
    @ObservationIgnored var badgeAuthorization: () async -> Bool = {
        await UNUserNotificationCenter.current().notificationSettings().badgeSetting != .disabled
    }
    @ObservationIgnored var requestPermission: () async throws -> Bool = {
        try await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge])
    }
    @ObservationIgnored var registerWithOS: () -> Void = { UIApplication.shared.registerForRemoteNotifications() }
    @ObservationIgnored var clearDelivered: () -> Void = {
        UNUserNotificationCenter.current().removeAllDeliveredNotifications()
    }
    @ObservationIgnored var setBadge: (Int) async -> Void = { count in
        try? await UNUserNotificationCenter.current().setBadgeCount(count)
    }
    @ObservationIgnored var monotonicNow: () -> ContinuousClock.Instant = { ContinuousClock.now }
    @ObservationIgnored var apnsEnvironment: () -> String? = {
        Bundle.main.object(forInfoDictionaryKey: "CypherAPNSEnvironment") as? String
    }
    /// Optional resolver for whether a synced workspace routine (`botId`,
    /// `routineId`) is a standing workspace routine (`topicChatId == nil`),
    /// used by foreground `permits(_:standingRoutine:)` gating.
    @ObservationIgnored var resolveStandingRoutine: ((String, String) -> Bool?)?
    private static let storageKey = "push-registration-v1"

    private func load() {
        guard !loaded else { return }
        loaded = true
        if let raw = readRegistration(),
            let state = try? JSONDecoder().decode(PushRegistrationState.self, from: Data(raw.utf8))
        {
            saved = state
        }
    }
    @discardableResult private func persist() -> Bool {
        guard let data = try? JSONEncoder().encode(saved),
            let text = String(data: data, encoding: .utf8)
        else { return false }
        let ok = writeRegistration(text)
        if !ok { error = "Couldn't save the notification registration securely." }
        return ok
    }
    private func account(_ config: AppConfig) -> String {
        "\(config.edgeURL.absoluteString)|\(config.orgId)|\(config.userId)"
    }

    func bind(_ config: AppConfig) {
        load()
        generation = UUID()
        resetBadge()
        busy = false
        activityClientId = UUID().uuidString.lowercased()
        banner = nil
        pendingNavigation = nil
        pendingBoard = nil
        currentChat = nil
        if saved.binding?.account != account(config) {
            saved.retire()
            persist()
        }
        self.config = config
        activityClientId = saved.installationId
        scope = saved.binding?.scope
        registered = false  // permission + server lease are revalidated below
        available = false
        settings = NotificationPreferences()
        seenEvents = []
        lastSettingsRefreshAt = nil
        pendingActivity = nil
        completeDeferredTap()
        heartbeat?.cancel()
        heartbeat = Task { [weak self] in
            await self?.refresh(force: true)
            var elapsed = 0
            while !Task.isCancelled {
                // Transitions report themselves (`setForeground`, `viewing`),
                // so this loop only has to hold the leases the Worker reads.
                // `active()` — the gate on notification suppression — requires
                // foreground, and `iosViewingChat` requires a matching chatId,
                // so a repeat sent while backgrounded, or while off a chat,
                // refreshes nothing any consumer reads and costs one billable
                // Durable Object request each.
                //
                // On a chat: 15s holds the Worker's 45s activity lease with a
                // 3x margin against a lost report. Off a chat: only the badge
                // carried in the reply still matters, and 60s is ample for it.
                if let self, self.foreground {
                    if self.currentChat != nil || elapsed % 60 == 0 {
                        self.reportActivity()
                    }
                }
                try? await Task.sleep(for: .seconds(15))
                elapsed += 15
            }
        }
        drainRevocations()
    }

    func disconnect() {
        load()
        generation = UUID()
        resetBadge()
        busy = false
        heartbeat?.cancel()
        heartbeat = nil
        config = nil
        saved.retire()
        persist()
        registered = false
        available = false
        scope = nil
        banner = nil
        pendingNavigation = nil
        pendingBoard = nil
        deferredTap = nil
        currentChat = nil
        lastSettingsRefreshAt = nil
        pendingActivity = nil
        clearDelivered()
        drainRevocations()
    }

    func setForeground(_ active: Bool, afterSuspension: Bool = false) {
        foreground = active
        if active {
            Task { await refresh(force: afterSuspension) }
            drainRevocations()
        }
        reportActivity()
    }
    func viewing(_ chatId: String?) {
        currentChat = chatId
        reportActivity()
    }
    private func request(_ config: AppConfig, action: String, method: String = "GET", body: Data? = nil) async throws
        -> Data
    {
        guard self.config === config, !Task.isCancelled else { throw RelayError.notConnected }
        guard let token = await config.currentToken() else { throw RelayError.notConnected }
        guard self.config === config, !Task.isCancelled else { throw RelayError.notConnected }
        var req = URLRequest(url: config.edgeURL.appending(path: "registry/\(config.orgId)/notifications/\(action)"))
        req.httpMethod = method
        req.httpBody = body
        req.timeoutInterval = 15
        req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        let (data, response) = try await perform(req)
        guard let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode),
            data.count < 32_768
        else { throw RelayError.notConnected }
        return data
    }
    func refresh(force: Bool = false) async {
        guard let config, !busy else { return }
        let ticket = generation
        let now = monotonicNow()
        let hadError = error != nil
        let withinThrottle =
            !force && available && !hadError
            && lastSettingsRefreshAt.map { now - $0 < Self.settingsRefreshMinInterval } == true
        var revision = settingsRevision
        if !withinThrottle {
            settingsRevision += 1
            revision = settingsRevision
            struct Reply: Decodable {
                let available: Bool
                let scope: String
                let settings: NotificationPreferences
                var badgeCount: Int?
                var badgeRevision: Int?
            }
            do {
                let reply = try JSONDecoder().decode(Reply.self, from: await request(config, action: "settings"))
                guard ticket == generation, revision == settingsRevision else { return }
                available = reply.available
                scope = reply.scope
                lastSettingsRefreshAt = monotonicNow()
                if let count = reply.badgeCount, let badgeRev = reply.badgeRevision {
                    receiveBadge(NotificationBadge(scope: reply.scope, badgeCount: count, badgeRevision: badgeRev))
                }
                completeDeferredTap()
                settings = reply.settings
                reportActivity()
                error = available ? nil : "Push notifications aren't configured on this server yet."
            } catch {
                guard ticket == generation, revision == settingsRevision else { return }
                available = false
                lastSettingsRefreshAt = nil
                self.error = "Notifications are unavailable. Check the server connection and retry."
                return
            }
        }
        let status = await authorization()
        let badges = await badgeAuthorization()
        guard ticket == generation, revision == settingsRevision else { return }
        updatePermission(status)
        badgesAllowed = badges
        if status == .denied, saved.binding != nil {
            saved.retire()
            registered = false
            persist()
            drainRevocations()
        }
        if available && [.authorized, .provisional, .ephemeral].contains(status) {
            await ensureRegistered(force: force && hadError)
        }
    }
    private func updatePermission(_ status: UNAuthorizationStatus) {
        switch status {
        case .authorized, .provisional, .ephemeral: permission = "Allowed"
        case .denied: permission = "Disabled in iOS Settings"
        default: permission = "Not requested"
        }
    }
    func enable() async {
        guard config != nil, available, !busy else { return }
        busy = true
        let ticket = generation
        defer { if ticket == generation { busy = false } }
        do {
            let granted = try await requestPermission()
            guard ticket == generation else { return }
            permission = granted ? "Allowed" : "Disabled in iOS Settings"
            let badges = await badgeAuthorization()
            guard ticket == generation else { return }
            badgesAllowed = badges
            if granted {
                await ensureRegistered(force: error != nil)
            }
        } catch { if ticket == generation { self.error = "Couldn't request notification permission." } }
    }
    func updateSettings(_ next: NotificationPreferences) async {
        guard let config, available, !busy else { return }
        busy = true
        settingsRevision += 1
        let ticket = generation
        defer { if ticket == generation { busy = false } }
        do {
            let reply = try await request(config, action: "settings", method: "PUT", body: JSONEncoder().encode(next))
            guard ticket == generation else { return }
            if let badge = try? JSONDecoder().decode(NotificationBadge.self, from: reply) { receiveBadge(badge) }
            settings = next
            lastSettingsRefreshAt = monotonicNow()
            error = nil
            if permission == "Allowed" {
                await ensureRegistered()
            }
        } catch { if ticket == generation { self.error = "Couldn't save notification settings. Please retry." } }
    }
    func receivedToken(_ data: Data) {
        load()
        let token = data.map { String(format: "%02x", $0) }.joined()
        guard (16...128).contains(data.count) else {
            error = "Unexpected APNs registration response."
            return
        }
        if saved.token != token {
            saved.retire()
            registered = false
            saved.token = token
            guard persist() else { return }
        }
        drainRevocations()
        if let config, let environment = apnsEnvironment(),
            isCurrentRegistration(account: account(config), token: token, environment: environment)
        {
            return
        }
        Task { await registerToken() }
    }
    func registrationFailed() { error = "APNs registration failed. Check Push signing and the network." }

    private func isCurrentRegistration(account: String, token: String, environment: String) -> Bool {
        guard registered, let binding = saved.binding else { return false }
        return binding.account == account && binding.token == token && binding.environment == environment
    }

    private func ensureRegistered(force: Bool = false) async {
        guard let config, available else { return }
        let currentAccount = account(config)
        if !force, let token = saved.token, let environment = apnsEnvironment(),
            isCurrentRegistration(account: currentAccount, token: token, environment: environment)
        {
            return
        }
        if saved.token == nil {
            registerWithOS()
            // On real iOS `registerWithOS()` delivers asynchronously via
            // `receivedToken(_:)`. If a test stub delivered synchronously,
            // finish registering before returning; the Task queued by
            // `receivedToken(_:)` will see `registering`/`registered` and skip.
            if saved.token != nil && !registering && !registered {
                await registerToken(force: force)
            }
            return
        }
        await registerToken(force: force)
        if registered {
            // Ask iOS once after binding in case APNs rotated the token; an
            // unchanged token callback is skipped by `isCurrentRegistration`.
            registerWithOS()
        }
    }

    private func registerToken(force: Bool = false) async {
        guard available, !registering, let config, let token = saved.token else { return }
        guard let environment = apnsEnvironment(),
            ["development", "production"].contains(environment)
        else {
            error = "The build has no valid APNs environment."
            return
        }
        let currentAccount = account(config)
        if !force && isCurrentRegistration(account: currentAccount, token: token, environment: environment) {
            return
        }
        let ticket = generation
        registering = true
        defer {
            registering = false
            if self.config != nil && (ticket != generation || saved.token != token) {
                Task { await registerToken() }
            }
        }
        if let binding = saved.binding, binding.account == currentAccount,
            (binding.token != nil && binding.token != token)
                || (binding.environment != nil && binding.environment != environment)
        {
            saved.retire()
            registered = false
            persist()
            drainRevocations()
        }
        let existing = saved.binding?.account == currentAccount ? saved.binding : nil
        let epoch = existing?.epoch ?? saved.nextEpoch()
        guard persist() else { return }
        struct Reply: Decodable {
            let scope: String
            let bindingId: String
            let lease: String
            var badgeCount: Int?
            var badgeRevision: Int?
        }
        do {
            let body = try JSONSerialization.data(withJSONObject: [
                "token": token, "environment": environment, "installationId": saved.installationId, "epoch": epoch,
            ])
            let reply = try JSONDecoder().decode(
                Reply.self, from: await request(config, action: "register", method: "POST", body: body))
            let binding = PushBinding(
                account: currentAccount, baseURL: config.edgeURL,
                scope: reply.scope, bindingId: reply.bindingId, lease: reply.lease, epoch: epoch,
                token: token, environment: environment)
            guard ticket == generation, saved.token == token else {
                saved.epoch = max(saved.epoch, epoch)
                let revokeEpoch = saved.nextEpoch()
                saved.revocations.append(PushRevocation(binding: binding, epoch: revokeEpoch))
                persist()
                drainRevocations()
                return
            }
            saved.binding = binding
            guard persist() else { return }
            scope = reply.scope
            registered = true
            error = nil
            if let count = reply.badgeCount, let badgeRev = reply.badgeRevision {
                receiveBadge(NotificationBadge(scope: reply.scope, badgeCount: count, badgeRevision: badgeRev))
            }
        } catch {
            if ticket == generation {
                registered = false
                // Revalidation failure can mean a server-invalidated lease.
                // Next retry uses a newer epoch; don't busy-loop registration.
                if existing != nil {
                    saved.retire()
                    persist()
                    drainRevocations()
                }
                self.error = "Couldn't register this device for notifications. Retry when connected."
            }
        }
    }
    private func drainRevocations() {
        guard revokeTask == nil, !saved.revocations.isEmpty else { return }
        revokeTask = Task { [weak self] in
            guard let self else { return }
            defer { revokeTask = nil }
            for revoke in saved.revocations {
                do {
                    var req = URLRequest(url: revoke.binding.baseURL.appending(path: "notifications/revoke"))
                    req.httpMethod = "POST"
                    req.timeoutInterval = 10
                    req.setValue("application/json", forHTTPHeaderField: "Content-Type")
                    req.httpBody = try JSONSerialization.data(withJSONObject: [
                        "scope": revoke.binding.scope, "bindingId": revoke.binding.bindingId,
                        "lease": revoke.binding.lease, "epoch": revoke.epoch,
                    ])
                    // No expired account token is refreshed after logout.
                    let (_, response) = try await perform(req)
                    if let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode) {
                        saved.revocations.removeAll { $0.id == revoke.id }
                        persist()
                    }
                } catch {
                    // Retried on the next foreground/connect.
                }
            }
        }
    }
    /// The latest activity report, waiting for the next presence beat.
    ///
    /// Staleness is correct, not a leak: when reporting stops (backgrounded, or
    /// off a chat) the sequence stops advancing, the edge treats the repeat as
    /// a duplicate, and the target lease lapses on its own.
    private(set) var pendingActivity: ActivityReport?

    private func reportActivity() {
        guard let config, available else { return }
        let ticket = generation
        // Capture navigation/foreground state synchronously. Two quick
        // navigation actions must not both report the later page when their
        // asynchronous tasks eventually start.
        let sequence = max(saved.activitySequence ?? 0, Int(nowMs())) + 1
        saved.activitySequence = sequence
        guard persist() else { return }
        let report = ActivityReport(
            clientId: activityClientId, sequence: sequence,
            foreground: foreground, interactionAgeMs: 0,
            chatId: currentChat)
        // A refresh of the same state rides the presence beat this room is
        // already sending every 15s, where inbound messages bill 20:1. A
        // transition needs the reply carrying readEventIds and the badge:
        // send it over the registry socket when available (N2, 1/20 cost) and
        // fall back seamlessly to HTTP when disconnected or on older Workers.
        let transition = report.isTransition(from: pendingActivity)
        pendingActivity = report
        guard transition else { return }
        guard let data = try? JSONEncoder().encode(report), ticket == generation else { return }
        Task {
            // Old servers omit this additive response; ordinary activity
            // reporting remains compatible during a rolling upgrade.
            struct Reply: Decodable {
                var scope: String?
                var readEventIds: [String]?
                var badgeCount: Int?
                var badgeRevision: Int?
            }
            var responseData: Data?
            if let notifyOverSocket,
                let (status, wsData) = try? await notifyOverSocket("activity", data),
                (200..<300).contains(status), wsData.count < 32_768
            {
                responseData = wsData
            }
            if responseData == nil {
                guard ticket == generation, self.config === config else { return }
                responseData = try? await request(config, action: "activity", method: "POST", body: data)
            }
            guard let response = responseData,
                ticket == generation, self.config === config,
                let reply = try? JSONDecoder().decode(Reply.self, from: response),
                let responseScope = reply.scope, responseScope == scope
            else { return }
            if let count = reply.badgeCount, let revision = reply.badgeRevision {
                receiveBadge(NotificationBadge(scope: responseScope, badgeCount: count, badgeRevision: revision))
            }
            let ids = Array((reply.readEventIds ?? []).filter { UUID(uuidString: $0) != nil }.prefix(256))
            if seenEvents.count + ids.count > 512 { seenEvents = [] }
            seenEvents.formUnion(ids)
            if let banner, ids.contains(banner.eventId) { self.banner = nil }
        }
    }
    func receiveBadge(_ badge: NotificationBadge) {
        guard config != nil, badge.scope == scope, badge.valid, badge.badgeRevision > badgeRevision else { return }
        badgeRevision = badge.badgeRevision
        badgeCount = badge.badgeCount
        applySystemBadge()
    }
    private func resetBadge() {
        badgeRevision = -1
        badgeCount = 0
        applySystemBadge()
    }
    private func applySystemBadge() {
        let ticket = generation
        let count = badgeCount
        let previous = badgeTask
        // Serialize OS writes too: a delayed old-account setBadgeCount must
        // finish before logout's zero or the next account's count is applied.
        badgeTask = Task {
            await previous?.value
            guard ticket == generation, count == badgeCount else { return }
            await setBadge(count)
        }
    }
    func receive(_ payload: PushPayload, tapped: Bool) {
        if tapped && (config == nil || scope == nil) {
            deferredTap = payload
            return
        }
        guard config != nil, payload.scope == scope else { return }
        if tapped {
            pendingNavigation = payload
            return
        }
        let standingRoutine: Bool?
        if let botId = payload.workspaceId, case .routine(let routineId) = payload.item {
            standingRoutine = resolveStandingRoutine?(botId, routineId)
        } else {
            standingRoutine = nil
        }
        guard foreground, settings.permits(payload, standingRoutine: standingRoutine),
            seenEvents.insert(payload.eventId).inserted
        else { return }
        if seenEvents.count > 512 { seenEvents = [payload.eventId] }
        guard currentChat != payload.chatId else { return }
        banner = payload
        Task {
            try? await Task.sleep(for: .seconds(6))
            if banner?.id == payload.id { banner = nil }
        }
    }
    private func completeDeferredTap() {
        guard config != nil, let scope, let pending = deferredTap else { return }
        deferredTap = nil
        if pending.scope == scope { pendingNavigation = pending }
    }
}
