// App session root: sign-in state machine, workspace connection, and the
// per-chat session store cache. Also hosts demo mode — an offline in-memory
// dataset so the UI can be exercised without an edge deployment.

import Foundation
import Network
import Observation
import SwiftUI
import os

@MainActor
@Observable
final class AppModel {
    static let defaultPersonalOrganizationName = "Personal"

    enum Phase {
        case signedOut
        case pickingOrg(AuthTokens, [AuthOrg])
        case ready
    }

    var phase: Phase = .signedOut
    /// `restore()` has run: until then `phase` is only the initial value, not
    /// a decision (the boot splash waits on it).
    private(set) var restored = false
    var workspace: WorkspaceStore?
    var demo: DemoDataset?
    let notifications = NotificationController()
    var sessionStores: [String: SessionStore] = [:]
    /// Chats with a warm in-memory session store, most recently opened first.
    /// Up to `liveSessionLimit` stay hydrated in memory; live `ChatRoom`
    /// sockets are held only while on screen, within the idle grace window, or
    /// while unpushed local updates remain.
    @ObservationIgnored var recentSessionIds: [String] = []
    /// Session screens up per chat (`sessionOnScreen`): never trimmed and kept
    /// connected while non-empty.
    @ObservationIgnored var onScreenSessions: [String: Int] = [:]
    /// Maximum number of hydrated session stores kept warm in memory. Room
    /// sockets are decoupled from this cache so foreground returns and network
    /// hops never redial off-screen warm stores.
    static let liveSessionLimit = 8
    /// Grace period after the last screen showing a chat leaves before
    /// disconnecting its `ChatRoom` WebSocket while preserving its hydrated
    /// in-memory snapshot.
    static let idleDisconnectGraceNs: UInt64 = 45_000_000_000
    @ObservationIgnored var idleDisconnectGraceNs: UInt64 = AppModel.idleDisconnectGraceNs
    /// Injectable clock and socket transport for room clients and idle timers.
    @ObservationIgnored var roomClock: any RoomClock = SystemRoomClock()
    @ObservationIgnored var roomTransport: any WebSocketTransport = URLSessionWebSocketTransport(
        maximumMessageSize: URLSessionWebSocketTransport.roomMaximumMessageSize)
    /// Pending idle-disconnect grace timers for warm off-screen stores.
    @ObservationIgnored var idleDisconnectTasks: [String: (id: UUID, task: Task<Void, Never>)] = [:]
    /// Off-screen stores whose idle grace elapsed while unpushed updates were
    /// still in flight; disconnected as soon as the outbox drains.
    @ObservationIgnored var awaitingOutboxDrain: Set<String> = []
    /// Timings for waiting on a cold `@session` reference backfill.
    static let referenceSettleNs: UInt64 = 400_000_000
    static let referenceTimeoutNs: UInt64 = 8_000_000_000
    static let referencePollIntervalNs: UInt64 = 100_000_000
    var config: AppConfig?
    /// The signed-in account's name, email and picture (AccountProfile):
    /// the toolbar's avatar. nil before sign-in, and in development mode.
    var profile: AccountProfile? = AccountProfile.load()
    @ObservationIgnored var pathMonitor: NWPathMonitor?
    @ObservationIgnored var lastPathKey: String?
    @ObservationIgnored let backgroundKeepAlive: BackgroundKeepAlive

    init(backgroundKeepAlive: BackgroundKeepAlive? = nil) {
        self.backgroundKeepAlive = backgroundKeepAlive ?? BackgroundKeepAlive()
        notifications.resolveStandingRoutine = { [weak self] botId, routineId in
            self?.data?.botRecords.routines
                .first { $0.id == routineId && $0.botId == botId }
                .map { $0.scope == .workspace }
        }
    }

    // Persisted connection settings.
    @ObservationIgnored @AppStorage("edgeURL") var edgeURLString = "https://edge.letscypher.app"
    @ObservationIgnored @AppStorage("authMode") var authModeRaw = AppConfig.Mode.workos.rawValue
    @ObservationIgnored @AppStorage("userId") var storedUserId = ""
    @ObservationIgnored @AppStorage("orgId") var storedOrgId = ""
    @ObservationIgnored @AppStorage("deviceId") var storedDeviceId = ""

    var deviceId: String {
        if storedDeviceId.isEmpty {
            storedDeviceId = "ios-" + UUID().uuidString.lowercased().prefix(8)
        }
        return storedDeviceId
    }

    var deviceName: String {
        UIDevice.current.name
    }

    /// Deep-link target applied by HomeView on first appearance (set by launch
    /// args in demo mode; simulator-driven screenshots use it).
    var launchRoute: Route?
    /// Session windows opened since launch ("Open in New Window"); a demo
    /// rig closes any other, restored from an earlier run.
    @ObservationIgnored var openedSessionWindows: Set<String> = []
    /// Screenshot rig: "newsession" / "newspace" presents that sheet on arrival.
    var launchSheet: String?
    /// Screenshot rig: auto-send a canned prompt from the new-session canvas.
    var launchAutosend = false
    /// Screenshot rig: the session composer takes keyboard focus after ~1.5s,
    /// to drive the keyboard-up transcript states headless.
    var launchFocusComposer = false
    /// Screenshot rig: `-demo-viewport WxH` constrains the demo shell to a
    /// target logical size (e.g. `1376x1032` for iPad 13" landscape or
    /// `883x669` / `669x951` for unfolded Duo) when headless simulators cannot
    /// rotate or unfold via `simctl`.
    var launchViewport: CGSize?
    /// Animation rig: `-demo-panel-script <t:action,...>` schedules tablet-shell
    /// panel toggles and transcript reveals for headless video verification.
    @ObservationIgnored var launchPanelScript: String?

    /// Fork retries reuse their request id (the host dedupes on it); a
    /// definite answer retires it (shell.rs fork_request_ids).
    @ObservationIgnored var forkRequestIds: [String: String] = [:]
    /// Drafts waiting for a session's composer (a fork's or a restart's
    /// edited prompt).
    @ObservationIgnored var pendingDrafts: [String: String] = [:]
    /// Per-topic composer drafts preserved when switching between open topics.
    @ObservationIgnored var topicDrafts: [String: String] = [:]
    /// Per-topic unpinned scroll anchor entry id preserved across open topic switches.
    @ObservationIgnored var topicScrollAnchors: [String: String] = [:]
    /// Currently focused open topic chat id per workspace (local immediate
    /// selection synchronized with `FocusWorkspaceTopic` / `Bot.chatId`).
    var focusedTopicChatByBot: [String: String] = [:]
    /// Currently active workspace id whose open topics are preloaded and
    /// prioritized by `trimSessionStores()`. Non-observable so updating it
    /// never invalidates views.
    @ObservationIgnored var activeWorkspaceId: String?
    /// Host-scoped Pi model catalog cache shared across topics/sessions on the
    /// same host so switching topics never refetches models or flashes status.
    @ObservationIgnored private var piCatalogCache: [String: RemotePiCatalog] = [:]
    /// `(deviceId, harness)`-scoped slash command catalog cache shared across
    /// topics/sessions on the same host and runtime.
    @ObservationIgnored private var commandCatalogCache: [String: RemoteCommandCatalog] = [:]
    /// Non-blocking soft-cap notice returned by `OpenWorkspaceTopic`, by botId.
    var topicSoftCapNoticeByBot: [String: String] = [:]
    /// Optimistically archived topics keyed by `chatId`. Kept from tap until
    /// either the RPC fails (immediate rollback) or `botRecords.segments`
    /// converges to non-`.open` (preventing flash-back).
    var archivingTopics: [String: OptimisticTopicArchive] = [:]
    /// Returned drafts already put into a composer (`takeReturnedDraft`), by
    /// chat id and notice time.
    @ObservationIgnored var returnedDrafts: Set<String> = []
    /// Bumped when a draft lands for a composer that is already open (a
    /// restart hands its prompt back to the session on screen).
    var draftOffers = 0
    /// Model picks that move a chat between Antigravity and another runtime,
    /// by chat id, until their send (HarnessCatalog.crossesRuntime): the
    /// row keeps naming the runtime the chat runs on, so its host hands off.
    var pendingRuntimePicks: [String: ChatConfig] = [:]
    /// What the phone says about a host's Antigravity when its models
    /// couldn't load (read-only: "Sign in on the desktop"), by device id.
    var antigravityNotes: [String: String] = [:]
    /// A host's `AgyStatus.permissionControl` when it offers Antigravity
    /// models (HarnessCatalog.antigravityControlNote), by device id.
    var antigravityControl: [String: String] = [:]

    /// Shared device-scoped model catalog so switching between topics or
    /// sessions on the same host reuses the loaded list without flashing or
    /// re-issuing `ListChatModels`.
    func piCatalog(for deviceId: String) -> RemotePiCatalog {
        if let cached = piCatalogCache[deviceId] { return cached }
        let catalog = RemotePiCatalog()
        piCatalogCache[deviceId] = catalog
        return catalog
    }

    /// Shared `(deviceId, harness)`-scoped slash command catalog so switching
    /// between topics on the same host and harness reuses the loaded list.
    func commandCatalog(for deviceId: String, harness: String) -> RemoteCommandCatalog {
        let key = "\(deviceId)\u{1}\(harness)"
        if let cached = commandCatalogCache[key] { return cached }
        let catalog = RemoteCommandCatalog()
        commandCatalogCache[key] = catalog
        return catalog
    }

    /// Drops host-scoped model and command catalog caches (on sign-out,
    /// reconnect, or switching into demo mode).
    func resetCatalogCaches() {
        piCatalogCache.removeAll()
        commandCatalogCache.removeAll()
    }

    func restore() {
        // Every window's root asks; the first restores (iPad windows share
        // this model).
        guard !restored else { return }
        defer { restored = true }
        if demo != nil { return }
        DocDisk.prune(keep: 80)
        let args = ProcessInfo.processInfo.arguments
        #if CYPHER_DEVELOPMENT
            if ProcessInfo.processInfo.environment["XCTestConfigurationFilePath"] != nil { return }
            // A separate bundle owns preferences, document cache and Keychain.
            // Ignore production saved state and legacy credential launch arguments.
            if !args.contains("-demo") {
                if let token = ProcessInfo.processInfo.environment["CYPHER_DEV_ACCESS_TOKEN"],
                    DevelopmentProfile.validToken(token)
                {
                    Keychain.save(token, key: "developmentToken", thisDeviceOnly: true)
                }
                if connectDevelopment(secret: Keychain.load(key: "developmentToken")) {
                    if args.contains("-dev-interop") { Task { await DevelopmentInterop.run(model: self) } }
                    if args.contains("-dev-trust-interop") {
                        Task { await DevelopmentTrustInterop.run(model: self) }
                    }
                }
                return
            }
        #endif
        // Hard cutover: both prior production edge URLs (the old mvp-lab
        // default and the interim workers.dev default) are migrated to the
        // new canonical endpoint. Only the exact old production values
        // migrate; custom/self-hosted URLs are preserved.
        if edgeURLString == "https://cypher-edge.mvp-lab.ai"
            || edgeURLString == "https://cypher-edge.geoffreychen777.workers.dev"
        {
            edgeURLString = "https://edge.letscypher.app"
        }
        // Debug-rig config overrides (cfprefsd caching defeats external
        // defaults writes; the app applying them itself always sticks).
        func override(_ flag: String, _ apply: (String) -> Void) {
            if let ix = args.firstIndex(of: flag), ix + 1 < args.count {
                apply(args[ix + 1])
            }
        }
        override("-setedge") { edgeURLString = $0 }
        override("-setmode") { authModeRaw = $0 }
        override("-setuser") { storedUserId = $0 }
        override("-setorg") { storedOrgId = $0 }
        // Simulator rig: seed WorkOS tokens straight into the keychain (the
        // ASWebAuthenticationSession flow can't be driven headlessly).
        override("-setaccess") { Keychain.save($0, key: "accessToken") }
        override("-setrefresh") { Keychain.save($0, key: "refreshToken") }
        if args.contains("-demo") {
            applyDemoLaunchArguments(args)
            return
        }
        startPathMonitor()
        guard let url = URL(string: edgeURLString), !storedUserId.isEmpty, !storedOrgId.isEmpty else {
            return
        }
        let mode = AppConfig.Mode(rawValue: authModeRaw) ?? .workos
        switch mode {
        case .dev:
            connect(
                url: url, mode: .dev, userId: storedUserId, orgId: storedOrgId,
                tokens: nil, devBearer: devBearer(userId: storedUserId, orgId: storedOrgId))
        case .workos:
            guard let access = Keychain.load(key: "accessToken"),
                let refresh = Keychain.load(key: "refreshToken")
            else { return }
            connect(
                url: url, mode: .workos, userId: storedUserId, orgId: storedOrgId,
                tokens: AuthTokens(accessToken: access, refreshToken: refresh), devBearer: nil)
        }
    }
}
