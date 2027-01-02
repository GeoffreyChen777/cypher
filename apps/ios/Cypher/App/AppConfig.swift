// Session-wide connection config: edge base URL, identity, token minting for
// room sockets (WS auth rides the URL query — sockets can't set headers), and
// the durable-nudge POST. Thread-safe (rooms call in from their actors).

import Foundation

final class AppConfig: @unchecked Sendable {
    enum Mode: String {
        case workos
        case dev
    }

    let edgeURL: URL
    let mode: Mode
    let userId: String
    let orgId: String
    let deviceId: String
    let deviceName: String
    private let previewRequested: Bool

    var streamPreviewEnabled: Bool {
        #if CYPHER_DEVELOPMENT
            return mode == .dev
                && (edgeURL == DevelopmentProfile.edge
                    || ["localhost", "127.0.0.1", "::1"].contains(edgeURL.host ?? ""))
                && (previewRequested || ProcessInfo.processInfo.arguments.contains("-dev-stream-preview"))
        #else
            return false
        #endif
    }

    private let lock = NSLock()
    private var trustStore: DeviceTrustStore?
    private var keyring: E2EKeyring?
    private var userHandler: (@Sendable (AuthUser) -> Void)?
    private var tokens: AuthTokens?
    private var devBearer: String?
    private var invalidated = false
    private let refreshGate = RefreshGate()

    /// Injectable for tests: how a fresh AuthClient is built. The production
    /// default rides URLSession.shared; tests substitute a recording client
    /// to count /auth/refresh calls deterministically.
    var makeClient: (URL) -> AuthClient = { AuthClient(baseURL: $0) }

    init(
        edgeURL: URL, mode: Mode, userId: String, orgId: String,
        deviceId: String, deviceName: String,
        tokens: AuthTokens? = nil, devBearer: String? = nil, developmentPreview: Bool = false
    ) {
        self.edgeURL = edgeURL
        self.mode = mode
        self.userId = userId
        self.orgId = orgId
        self.deviceId = deviceId
        self.deviceName = deviceName
        self.tokens = tokens
        self.devBearer = devBearer
        self.previewRequested = developmentPreview
    }

    /// Device trust (DeviceTrustStore): set once by AppModel.connect; nil
    /// in demo mode and tests, where relay clients speak plaintext.
    var trust: DeviceTrustStore? {
        get {
            lock.lock()
            defer { lock.unlock() }
            return trustStore
        }
        set {
            lock.lock()
            defer { lock.unlock() }
            trustStore = newValue
        }
    }

    /// The end-to-end key ring (E2EKeyring): set with `trust` by
    /// AppModel.connect; nil in demo mode and tests.
    var e2e: E2EKeyring? {
        get {
            lock.lock()
            defer { lock.unlock() }
            return keyring
        }
        set {
            lock.lock()
            defer { lock.unlock() }
            keyring = newValue
        }
    }

    /// Told the user each token refresh returns (name, email, picture), so
    /// the account's profile follows WorkOS without signing in again.
    var onUser: (@Sendable (AuthUser) -> Void)? {
        get {
            lock.lock()
            defer { lock.unlock() }
            return userHandler
        }
        set {
            lock.lock()
            defer { lock.unlock() }
            userHandler = newValue
        }
    }

    /// Current bearer, refreshing the WorkOS access token when needed.
    /// Single-flight: concurrent callers sharing one expired token await the
    /// same in-flight `/auth/refresh` (a refresh token is single-use — the
    /// race this removes would rotate it N times and invalidate it on the
    /// second), and rotated tokens persist exactly once. A failed refresh
    /// never yields the known-expired bearer: transient failures return nil
    /// (refresh token preserved), permanent rejection clears every
    /// credential.
    func currentToken() async -> String? {
        switch mode {
        case .dev:
            #if CYPHER_DEVELOPMENT
                guard
                    edgeURL == DevelopmentProfile.edge
                        || ["localhost", "127.0.0.1", "::1"].contains(edgeURL.host ?? "")
                else { return nil }
            #endif
            #if !CYPHER_DEVELOPMENT
                // Local test/demo support remains, but public distribution
                // builds cannot authenticate with a cloud development token.
                guard ["localhost", "127.0.0.1", "::1"].contains(edgeURL.host ?? "") else { return nil }
            #endif
            return readDevBearer()
        case .workos:
            #if CYPHER_DEVELOPMENT
                // A Dev bundle must not consume a real user's WorkOS session.
                // Pure AuthClient unit tests exercise refresh independently.
                if edgeURL.host == "edge.letscypher.app" { return nil }
            #endif
            // Fast path: a still-fresh token needs no refresh.
            if let current = readTokens(), !Self.isExpired(jwt: current.accessToken) {
                return current.accessToken
            }
            let refreshed = await refreshGate.refresh { [self] in
                await performRefresh()
            }
            guard refreshed != nil else { return nil }
            return readTokens()?.accessToken
        }
    }

    /// One refresh attempt under the gate. Re-checks freshness (the refresh
    /// we queued behind may have done the work), rotates via `/auth/refresh`,
    /// persists once, and classifies failures: a permanent 401 clears every
    /// credential; transient failures (429/5xx/transport) preserve the
    /// refresh token and yield nil for this attempt.
    private func performRefresh() async -> AuthTokens? {
        // Re-check under the gate: the refresh we queued behind may already
        // have rotated the tokens.
        if let current = readTokens(), !Self.isExpired(jwt: current.accessToken) {
            return current
        }
        guard let current = readTokens() else { return nil }
        let client = makeClient(edgeURL)
        do {
            let (refreshed, user) = try await client.refreshSession(
                refreshToken: current.refreshToken,
                organizationId: orgId)
            guard persist(refreshed) else { return nil }
            if let user { onUser?(user) }
            return refreshed
        } catch let error as AuthError {
            if error.isPermanent {
                // The session is dead (revoked/deleted) and can never
                // recover: drop in-memory + keychain credentials so neither
                // this process nor a relaunch keeps dialing with them.
                roomLog.error("auth: refresh permanently rejected; clearing session")
                clearTokens()
            } else {
                // Transient (429/5xx/transport): keep the refresh token for a
                // later attempt; this attempt simply has no bearer.
                roomLog.error("auth: refresh failed transiently (\(error.localizedDescription))")
            }
            return nil
        } catch {
            roomLog.error("auth: refresh failed: \(error.localizedDescription)")
            return nil
        }
    }

    private func readTokens() -> AuthTokens? {
        lock.lock()
        defer { lock.unlock() }
        return invalidated ? nil : tokens
    }
    private func readDevBearer() -> String? {
        lock.lock()
        defer { lock.unlock() }
        return invalidated ? nil : devBearer
    }

    /// In-flight notification/sync refreshes from an old account must not
    /// repopulate Keychain after logout or overwrite a newly signed-in account.
    func invalidate() {
        lock.lock()
        defer { lock.unlock() }
        invalidated = true
        tokens = nil
        devBearer = nil
    }

    private func persist(_ new: AuthTokens) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard !invalidated else { return false }
        tokens = new
        Keychain.save(new.accessToken, key: "accessToken")
        Keychain.save(new.refreshToken, key: "refreshToken")
        return true
    }

    /// Permanent rejection: wipe in-memory and stored credentials.
    private func clearTokens() {
        lock.lock()
        defer { lock.unlock() }
        guard !invalidated else { return }
        tokens = nil
        Keychain.delete(key: "accessToken")
        Keychain.delete(key: "refreshToken")
    }

    private var wsBase: URL {
        var components = URLComponents(url: edgeURL, resolvingAgainstBaseURL: false)!
        components.scheme = components.scheme == "http" ? "ws" : "wss"
        return components.url!
    }

    /// The workspace registry room (docs/design/registry-sync.md) — the row-table
    /// replacement for the old ws Loro workspace doc.
    func registrySocketURL() async -> URL? {
        guard let token = await currentToken() else { return nil }
        var url = wsBase.appending(path: "registry/\(orgId)/ws")
        url.append(queryItems: [
            URLQueryItem(name: "token", value: token),
            URLQueryItem(name: "device", value: deviceId),
        ])
        return url
    }

    /// The chat2 log-relay room (docs/design/chat2-sync.md B) — replaces the s2
    /// session rooms, which mobile no longer dials at all. `device` rides the
    /// URL so the DO can attribute sockets and honor excludeOwn backfills.
    ///
    /// `room` is `chat2`, or `e2e1` for an encrypted chat: the same protocol
    /// under another route (docs/design/e2e-chats.md §5.1).
    func chat2SocketURL(chatId: String, room: String = "chat2") async -> URL? {
        guard let token = await currentToken() else { return nil }
        var url = wsBase.appending(path: "\(room)/\(chatId)/ws")
        url.append(queryItems: [
            URLQueryItem(name: "token", value: token),
            URLQueryItem(name: "device", value: deviceId),
        ])
        return url
    }

    /// GET /chat2/{chatId}/checkpoint — the Range-resumable doc snapshot
    /// (auth via bearer header; the caller adds Range on resume).
    func chat2CheckpointRequest(chatId: String, room: String = "chat2") async -> URLRequest? {
        guard let token = await currentToken() else { return nil }
        var request = URLRequest(url: edgeURL.appending(path: "\(room)/\(chatId)/checkpoint"))
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        return request
    }

    /// GET /chat2/{chatId}/rows?after= — the HTTPS pull twin of the Chat2
    /// backfill. Authentication stays in the Bearer header; unlike the
    /// WebSocket URL, the token never enters the query string.
    func chat2RowsRequest(chatId: String, after: UInt64, room: String = "chat2") async -> URLRequest? {
        guard let token = await currentToken() else { return nil }
        var url = edgeURL.appending(path: "\(room)/\(chatId)/rows")
        url.append(queryItems: [
            URLQueryItem(name: "after", value: String(after)),
            URLQueryItem(name: "device", value: deviceId),
        ])
        var request = URLRequest(url: url)
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        return request
    }

    /// POST /chat2/{chatId}/rows?batchId= — raw update push with server-side
    /// batch dedupe, used when the WebSocket upgrade is unavailable.
    func chat2PushRequest(chatId: String, batchId: String, room: String = "chat2") async -> URLRequest? {
        guard let token = await currentToken() else { return nil }
        var url = edgeURL.appending(path: "\(room)/\(chatId)/rows")
        url.append(queryItems: [
            URLQueryItem(name: "batchId", value: batchId),
            URLQueryItem(name: "device", value: deviceId),
        ])
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue("application/octet-stream", forHTTPHeaderField: "Content-Type")
        return request
    }

    /// GET /registry/{orgId}/rows — paginated or legacy pull and optional HTTP presence beat.
    func registryRowsRequest(_ query: RegistryPullQuery) async -> URLRequest? {
        guard let token = await currentToken() else { return nil }
        var url = edgeURL.appending(path: "registry/\(orgId)/rows")
        var items = [URLQueryItem(name: "device", value: deviceId)]
        if query.beat {
            items.append(URLQueryItem(name: "beat", value: "1"))
        }
        if let since = query.since {
            items.append(URLQueryItem(name: "since", value: String(since)))
        }
        if query.paged {
            items.append(URLQueryItem(name: "paged", value: "1"))
        }
        if let afterKind = query.afterKind {
            items.append(URLQueryItem(name: "afterKind", value: afterKind))
        }
        if let afterId = query.afterId {
            items.append(URLQueryItem(name: "afterId", value: afterId))
        }
        if let maxBytes = query.maxBytes {
            items.append(URLQueryItem(name: "maxBytes", value: String(maxBytes)))
        }
        if let maxRows = query.maxRows {
            items.append(URLQueryItem(name: "maxRows", value: String(maxRows)))
        }
        url.append(queryItems: items)
        var request = URLRequest(url: url)
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        return request
    }

    /// GET /registry/{orgId}/rows?since= — unpaged delta pull and HTTP presence beat.
    func registryRowsRequest(since: UInt64?) async -> URLRequest? {
        await registryRowsRequest(
            RegistryPullQuery(since: since, paged: false, maxBytes: nil, beat: true))
    }

    /// POST /registry/{orgId}/push — JSON op batch push with LWW-safe retries.
    func registryPushRequest() async -> URLRequest? {
        guard let token = await currentToken() else { return nil }
        var url = edgeURL.appending(path: "registry/\(orgId)/push")
        url.append(queryItems: [URLQueryItem(name: "device", value: deviceId)])
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        return request
    }

    /// Decode the JWT payload's `exp` (60s early-refresh margin). Unparseable
    /// tokens read as non-expired — the server is the arbiter.
    private static func isExpired(jwt: String) -> Bool {
        let segments = jwt.split(separator: ".")
        guard segments.count == 3 else { return false }
        var base64 = String(segments[1]).replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")
        while base64.count % 4 != 0 { base64 += "=" }
        guard let data = Data(base64Encoded: base64),
            let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
            let exp = obj["exp"] as? TimeInterval
        else { return false }
        return Date().timeIntervalSince1970 > exp - 60
    }

    /// POST /device/{deviceId}/nudge {chatId} — wake a cold host to drain the
    /// command queue.
    func nudge(deviceId: String, chatId: String) async {
        guard let token = await currentToken() else { return }
        var request = URLRequest(url: edgeURL.appending(path: "device/\(deviceId)/nudge"))
        request.httpMethod = "POST"
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try? JSONSerialization.data(withJSONObject: ["chatId": chatId])
        _ = try? await URLSession.shared.data(for: request)
    }
}

/// Single-flight refresh gate. Concurrent `currentToken` calls that all see
/// one expired token share exactly one in-flight `/auth/refresh` and await
/// its result — a refresh token is single-use, so the lock/read/unlock race
/// this replaces would rotate it once per caller and invalidate it on the
/// second. Rotated tokens therefore persist exactly once per refresh.
private actor RefreshGate {
    private var inFlight: Task<AuthTokens?, Never>?

    func refresh(_ run: @escaping @Sendable () async -> AuthTokens?) async -> AuthTokens? {
        if let inFlight {
            return await inFlight.value
        }
        let task = Task { await run() }
        inFlight = task
        defer { inFlight = nil }
        return await task.value
    }
}
