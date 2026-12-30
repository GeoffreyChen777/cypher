// AppModel sign-in flows: WorkOS and development connect, org selection,
// sign-out.

import Foundation
import SwiftUI

extension AppModel {
    // MARK: Sign-in flows

    #if CYPHER_DEVELOPMENT
        /// Connect to the development Edge. A loopback Edge needs no secret; a
        /// remote one needs its 64-hex secret, which is kept in the Keychain.
        @discardableResult
        func connectDevelopment(secret: String?) -> Bool {
            guard let bearer = DevelopmentProfile.bearer(secret: secret) else { return false }
            if let secret, DevelopmentProfile.validToken(secret) {
                Keychain.save(secret, key: "developmentToken", thisDeviceOnly: true)
            }
            edgeURLString = DevelopmentProfile.edge.absoluteString
            authModeRaw = AppConfig.Mode.dev.rawValue
            storedUserId = DevelopmentProfile.user
            storedOrgId = DevelopmentProfile.org
            startPathMonitor()
            connect(
                url: DevelopmentProfile.edge, mode: .dev, userId: DevelopmentProfile.user,
                orgId: DevelopmentProfile.org, tokens: nil, devBearer: bearer)
            return true
        }
    #endif

    /// WorkOS paste-code exchange. Multiple organizations use the picker,
    /// exactly one is selected automatically, and a first personal
    /// organization is provisioned automatically when none exists.
    func signIn(edgeURL: URL, code: String, codeVerifier: String) async throws {
        let client = AuthClient(baseURL: edgeURL)
        let (user, tokens) = try await client.exchange(code: code, codeVerifier: codeVerifier)
        try await finishSignIn(edgeURL: edgeURL, user: user, tokens: tokens)
    }

    func verifyEmail(edgeURL: URL, pendingAuthenticationToken: String, code: String) async throws {
        let client = AuthClient(baseURL: edgeURL)
        let (user, tokens) = try await client.verifyEmail(
            pendingAuthenticationToken: pendingAuthenticationToken,
            code: code
        )
        try await finishSignIn(edgeURL: edgeURL, user: user, tokens: tokens)
    }

    private func finishSignIn(edgeURL: URL, user: AuthUser, tokens: AuthTokens) async throws {
        let client = AuthClient(baseURL: edgeURL)
        edgeURLString = edgeURL.absoluteString
        authModeRaw = AppConfig.Mode.workos.rawValue
        storedUserId = user.id
        updateProfile(user)
        let orgs = try await client.orgs(accessToken: tokens.accessToken)
        switch OrgSelection.route(for: orgs) {
        case .autoSelect(let only):
            try await selectOrg(only, tokens: tokens)
        case .pick:
            phase = .pickingOrg(tokens, orgs)
        case .autoCreate:
            try await createOrg(name: Self.defaultPersonalOrganizationName, tokens: tokens)
        }
    }

    /// Provision the hidden personal organization, then re-scope into it via
    /// the same refresh/select path as a picked organization.
    private func createOrg(name: String, tokens: AuthTokens) async throws {
        guard let url = URL(string: edgeURLString) else { return }
        let client = AuthClient(baseURL: url)
        let org = try await client.createOrg(name: name, accessToken: tokens.accessToken)
        try await selectOrg(org, tokens: tokens)
    }

    func selectOrg(_ org: AuthOrg, tokens: AuthTokens) async throws {
        guard let url = URL(string: edgeURLString) else { return }
        // Re-scope the access token to the org (adds the org_id claim).
        let client = AuthClient(baseURL: url)
        let (scoped, user) = try await client.refreshSession(
            refreshToken: tokens.refreshToken,
            organizationId: org.organizationId)
        if let user { updateProfile(user) }
        Keychain.save(scoped.accessToken, key: "accessToken")
        Keychain.save(scoped.refreshToken, key: "refreshToken")
        storedOrgId = org.organizationId
        connect(
            url: url, mode: .workos, userId: storedUserId, orgId: org.organizationId,
            tokens: scoped, devBearer: nil)
    }

    func enterDemoMode() {
        resetCatalogCaches()
        activeWorkspaceId = nil
        demo = DemoDataset.standard()
        demo?.markEncryptedForDemo()
        // The demo's account, not saved: an initial, never a network picture.
        profile = AccountProfile(email: "demo@letscypher.app", name: "Demo", avatarURL: nil)
        // Home opens the demo on Sessions: a list an earlier run chose
        // doesn't carry over (`-homeMode` still picks one, from the
        // argument domain).
        UserDefaults.standard.removeObject(forKey: HomeMode.storageKey)
        UserDefaults.standard.removeObject(forKey: HomeMode.lastWorkspaceStorageKey)
        phase = .ready
    }

    /// The account's profile from WorkOS (sign-in, or a token refresh):
    /// shown and saved, for the signed-in user only.
    func updateProfile(_ user: AuthUser) {
        guard demo == nil, user.id == storedUserId else { return }
        let profile = AccountProfile(user)
        guard profile != self.profile else { return }
        self.profile = profile
        profile.save()
    }

    func signOut() {
        backgroundKeepAlive.reset()
        config?.trust?.stop()
        // A device that signs out deletes its key ring (§3.8).
        config?.e2e?.forget()
        config?.invalidate()
        notifications.notifyOverSocket = nil
        notifications.disconnect()
        workspace?.stop()
        workspace = nil
        cancelAllIdleDisconnects()
        sessionStores.values.forEach { $0.stop() }
        sessionStores.removeAll()
        recentSessionIds.removeAll()
        activeWorkspaceId = nil
        resetCatalogCaches()
        config = nil
        demo = nil
        Keychain.delete(key: "accessToken")
        Keychain.delete(key: "refreshToken")
        #if CYPHER_DEVELOPMENT
            Keychain.delete(key: "developmentToken")
        #endif
        DocDisk.wipeAll()  // local doc state belongs to the signed-in identity
        profile = nil
        AccountProfile.clear()
        storedUserId = ""
        storedOrgId = ""
        phase = .signedOut
    }

    func devBearer(userId: String, orgId: String) -> String {
        orgId.isEmpty ? userId : "\(userId)@\(orgId)"
    }

    func connect(
        url: URL, mode: AppConfig.Mode, userId: String, orgId: String,
        tokens: AuthTokens?, devBearer: String?
    ) {
        self.config?.trust?.stop()
        self.config?.e2e?.stop()
        self.config?.invalidate()
        activeWorkspaceId = nil
        resetCatalogCaches()
        let config = AppConfig(
            edgeURL: url, mode: mode, userId: userId, orgId: orgId,
            deviceId: deviceId, deviceName: deviceName,
            tokens: tokens, devBearer: devBearer)
        self.config = config
        // A refresh carries the user: keep the avatar current. Only while
        // this is still the connection (a stale one's refresh says nothing).
        config.onUser = { [weak self, weak config] user in
            Task { @MainActor in
                guard let self, let config, self.config === config else { return }
                self.updateProfile(user)
            }
        }
        let trustEdge = HTTPTrustEdge(edgeURL: url, token: { [weak config] in await config?.currentToken() })
        let trust = DeviceTrustStore(
            deviceId: deviceId, deviceName: deviceName, userId: userId, edge: trustEdge)
        config.trust = trust
        // The end-to-end key ring rides the trust group (docs/design/
        // e2e-chats.md §3.5): set before the workspace, whose replica seals
        // and unseals with it.
        let keyring = E2EKeyring(userId: userId, source: trust, edge: trustEdge)
        config.e2e = keyring
        trust.onChainChange = { [weak keyring] in keyring?.chainChanged() }
        trust.onE2EHead = { [weak keyring] head in keyring?.chainHead(head) }
        keyring.onKeysChanged = { [weak self] in
            self?.workspace?.keysChanged()
            self?.reconsiderRooms()
        }
        trust.start()
        keyring.start()
        let store = WorkspaceStore(
            config: config,
            pendingActivity: { [notifications] in notifications.pendingActivity },
            transport: roomTransport, clock: roomClock)
        store.onProject = { [weak self] in self?.reconsiderRooms() }
        workspace = store
        notifications.notifyOverSocket = { [weak self, weak config] path, body in
            guard let self, let config, self.config === config, let store = self.workspace else {
                throw RegistryNotifyError.unavailable
            }
            return try await store.notify(path: path, body: body)
        }
        if !DevelopmentProfile.enabled { notifications.bind(config) }
        store.start()
        phase = .ready
    }
}
