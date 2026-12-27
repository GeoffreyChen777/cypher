//! [`EngineCore`]: opens the profile's stores and wires sessions, the doc
//! host, the workspace host and the other services into one engine.

use std::path::Path;
use std::sync::{Arc, Mutex};

use cypher_proto::{HarnessId, WorkspaceScope};
use cypher_sync::DocsStore;

use crate::device_identity::{load_or_create_device_id, local_device_name};
use crate::host::workspace_host::WorkspaceHostConfig;
use crate::rpc::EngineRpc;
use crate::session::side_chats::SideChats;
use crate::session::titles::TitleGenerator;
use crate::util::{env_or, lock};
use crate::{
    Auth, AuthConfig, CheckoutDiffSync, DEFAULT_ORG_ID, DEFAULT_USER_ID, DocHost, DocHostConfig,
    EdgeConfig, EngineError, EngineProfile, HarnessRegistry, InstanceLock, Repos, RunJournal,
    SessionForks, SessionsEngine, SpacesSync, Terminals, Uploads, WorkspaceHost, mcp,
};
use crate::{git, host, pi, session};

/// The assembled engine core — also constructible without the IPC server for tests
/// and the in-process (headed) mode.
pub struct EngineCore {
    pub sessions: SessionsEngine,
    pub doc_host: DocHost,
    pub workspace: WorkspaceHost,
    pub registry: Arc<HarnessRegistry>,
    pub repos: Repos,
    pub terminals: Terminals,
    pub diff_sync: CheckoutDiffSync,
    pub spaces_sync: SpacesSync,
    pub uploads: Uploads,
    pub title_settings: session::title_settings::TitleSettingsStore,
    /// This device's GitHub sign-in (device-scoped).
    pub github: git::github::Github,
    mcp_logins: Arc<mcp::login::Logins>,
    provider_logins: Arc<pi::providers::Logins>,
    /// Temporary Side Chats: engine-hosted chats opened from a
    /// settled selection. Owned HERE (not by [`EngineRpc`]) so every RPC
    /// service built from this core shares one manager and shutdown reaps
    /// unpromoted chats.
    pub side_chats: SideChats,
    /// Session Fork (v1): clone a settled transcript prefix into a NEW
    /// durable root Pi chat on the source chat's host device.
    pub session_forks: SessionForks,
    /// Agent bots hosted here: creation and the bot tool surface.
    pub bots: crate::bots::Bots,
    pub memory: crate::memory::Memory,
    /// Session migration: moves chats to another project, on this device or
    /// another one.
    pub migrations: session::migrations::ChatMigrations,
    /// Context recovery: restarts a failed round with supplementary context.
    /// Owned HERE — the sessions engine's round-end listener only holds a
    /// weak handle to it.
    pub context_recovery: session::context_recovery::ContextRecoveryService,
    /// Computer Use v1 controller: device-local settings, single-session desktop lock,
    /// per-session approvals, HUD/Esc wiring, and scratch-only screenshots.
    /// Defaults to headless (ineligible) until configured for a local desktop host.
    pub desktop: crate::computer_use::DesktopController,
    pub device_id: String,
    /// Local→synced profile import (account-scoped runtimes only).
    pub local_import: Option<host::local_import::LocalImporter>,
    workspace_scope: WorkspaceScope,
    /// Auth service (attached by [`crate::Engine::assemble_runtime`]; a lazy
    /// dev-mode instance otherwise).
    auth: Mutex<Option<Auth>>,
    /// Peer link cache for `targetDeviceId` routing (attached when edge+auth are ready).
    links: Mutex<Option<Arc<cypher_rpc::LinkCache>>>,
    /// Device trust (attached with the edge): keys, the group's chain, pairing.
    trust: Mutex<Option<crate::device_trust::DeviceTrust>>,
    /// End-to-end encryption (attached with device trust).
    e2e: Mutex<Option<crate::e2e::E2e>>,
    /// Seals again what shipped clients wrote over sealed fields (§6.2).
    e2e_reseal: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Release checker (attached by [`Engine::assemble_runtime`]) — the
    /// UpdateStatus stream + ApplyUpdate.
    updater: Mutex<Option<cypher_update::Updater>>,
    /// Downloaded, Cypher-owned Pi runtime + six-hour runtime update checker.
    pi_runtime: Mutex<Option<pi::runtime::PiRuntimeManager>>,
    /// The updater's token-change wake forwarder — owned so shutdown can end it.
    updater_wake: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Reloads Pi discovery + parked sessions after a background Runtime
    /// install (see [`Self::set_pi_runtime`]) — owned so shutdown can end it.
    pi_runtime_reload: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Removes a deleted chat's permission files and Quick-chat rules on this
    /// host when its row's tombstone arrives ([`pi::forget`]).
    pi_forget: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Exclusive data-dir lock — held for the engine's lifetime (single-instance).
    _instance_lock: InstanceLock,
}

impl EngineCore {
    /// Open stores under `data_dir`, wire sessions ⇄ doc host ⇄ workspace host, and
    /// recover stale journals from a previous crash. Identity comes from
    /// `$CYPHER_ORG_ID` / `$CYPHER_USER_ID` (dev defaults `dev-org` /
    /// `dev-user`); use [`Self::assemble_with_identity`] to pass one explicitly.
    pub fn assemble(
        data_dir: &Path,
        registry: Arc<HarnessRegistry>,
        default_harness: HarnessId,
        edge: Option<EdgeConfig>,
    ) -> Result<Self, EngineError> {
        let org_id = env_or("ORG_ID", DEFAULT_ORG_ID);
        let user_id = env_or("USER_ID", DEFAULT_USER_ID);
        let profile = EngineProfile::development(data_dir, &org_id, &user_id);
        Self::assemble_with_profile(profile, registry, default_harness, edge)
    }

    /// Assemble a development engine configured with an explicit [`crate::DesktopHostConfig`]
    /// (for headed local desktop wiring or tests injecting `MockDesktopBackend`).
    pub fn assemble_with_desktop(
        data_dir: &Path,
        registry: Arc<HarnessRegistry>,
        default_harness: HarnessId,
        edge: Option<EdgeConfig>,
        desktop: crate::computer_use::DesktopHostConfig,
    ) -> Result<Self, EngineError> {
        let core = Self::assemble(data_dir, registry, default_harness, edge)?;
        core.configure_desktop(desktop);
        Ok(core)
    }

    /// Test seam: assemble a synced profile for an explicit org/user identity.
    pub fn assemble_with_identity(
        data_dir: &Path,
        registry: Arc<HarnessRegistry>,
        default_harness: HarnessId,
        edge: Option<EdgeConfig>,
        org_id: &str,
        user_id: &str,
    ) -> Result<Self, EngineError> {
        let profile = EngineProfile::synced(data_dir, org_id, user_id);
        Self::assemble_with_profile(profile, registry, default_harness, edge)
    }

    /// Assemble the engine against one resolved, immutable workspace profile.
    pub fn assemble_with_profile(
        profile: EngineProfile,
        registry: Arc<HarnessRegistry>,
        default_harness: HarnessId,
        edge: Option<EdgeConfig>,
    ) -> Result<Self, EngineError> {
        let data_dir = profile.device_root();
        std::fs::create_dir_all(data_dir)?;
        // Single-instance guard: two engines on one data dir would race the
        // SQLite snapshots + journals. Taken before any store opens or the IPC
        // socket binds; held (and kernel-released on crash) for the engine's life.
        let lock = InstanceLock::acquire(data_dir)?;
        Self::assemble_with_profile_locked(profile, registry, default_harness, edge, lock)
    }

    /// Assemble against a pre-acquired [`InstanceLock`]. The headed app takes
    /// the lock before binding the IPC socket so the listener owner and the
    /// data-dir owner cannot diverge when several viewports bootstrap at once.
    pub fn assemble_with_profile_locked(
        profile: EngineProfile,
        registry: Arc<HarnessRegistry>,
        default_harness: HarnessId,
        edge: Option<EdgeConfig>,
        lock: InstanceLock,
    ) -> Result<Self, EngineError> {
        let data_dir = profile.device_root();
        std::fs::create_dir_all(data_dir)?;
        let legacy_uploads_root = profile.claim_legacy_uploads_root()?;
        let device_id = load_or_create_device_id(data_dir)?;
        // This device's harness enablement (Settings → Agents) rides the
        // engine data dir — per-device, like the CLI installs it gates.
        registry.load_prefs(data_dir);
        let store = Arc::new(DocsStore::open(profile.store_root())?);
        let store_for_import = store.clone();
        let journal = Arc::new(RunJournal::open(profile.store_root().join("journals"))?);
        let sessions = SessionsEngine::new(device_id.clone(), journal.clone(), registry.clone());
        {
            let native = session::native::NativeStore::new(data_dir.join("native-runtime"));
            native.set_summarizer(Arc::new(session::native::RecoveryModelSummarizer {
                registry: registry.clone(),
                settings: session::context_recovery::ContextRecoverySettingsStore::new(data_dir),
            }));
            sessions.set_native_store(Arc::new(native));
        }
        let doc_host = DocHost::new(
            store.clone(),
            DocHostConfig {
                device_id: device_id.clone(),
                default_harness,
                edge: edge.clone(),
            },
        );
        let bots_edge = edge.clone();
        let workspace = WorkspaceHost::open(
            store,
            WorkspaceHostConfig {
                device_id: device_id.clone(),
                device_name: local_device_name(&device_id),
                platform: std::env::consts::OS.to_string(),
                org_id: profile.org_id().to_string(),
                user_id: profile.user_id().to_string(),
                edge,
                allow_device_rejoin: crate::auth::consume_sync_rejoin(data_dir),
            },
        )?;
        let side_chats = SideChats::new(sessions.clone(), doc_host.clone(), workspace.clone());
        let session_forks = SessionForks::new(
            sessions.clone(),
            doc_host.clone(),
            workspace.clone(),
            registry.clone(),
            profile.store_root().join("agent-sessions"),
        );
        doc_host.set_workspace(workspace.clone());
        doc_host.set_sessions(sessions.clone());
        sessions.set_doc_host(doc_host.clone());
        match sessions.recover_stale() {
            Ok(0) => {}
            Ok(recovered) => tracing::info!(recovered, "stale sessions recovered on boot"),
            Err(err) => tracing::error!(error = %err, "stale-session recovery failed"),
        }
        // The previous engine died with subagents in flight: terminalize this
        // device's durable Running projections (remote rows untouched — their
        // owners may still be live). Pure projection fix; never a status flip.
        if let Err(err) = sessions.recover_orphaned_subagents() {
            tracing::error!(error = %err, "orphaned-subagent recovery failed");
        }
        // Goals (docs/design/commands.md §3.7, §3.9): the host's limits, then
        // every hosted chat's goal picks up where the last engine left it.
        sessions.set_goal_settings_dir(data_dir, None);
        match sessions.recover_goals() {
            0 => {}
            goals => tracing::info!(goals, "goals recovered on boot"),
        }
        let repos = Repos::new(data_dir, &device_id);
        let bots = crate::bots::Bots::new(
            workspace.clone(),
            doc_host.clone(),
            repos.clone(),
            profile.store_root().join("bots"),
        );
        // A routine or task run stopped for asking settles as failed.
        sessions.add_unattended_listener(bots.unattended_listener());
        let memory = crate::memory::Memory::new(
            workspace.clone(),
            doc_host.clone(),
            bots.clone(),
            profile.store_root().join("memory"),
        );
        sessions.set_memory(memory.clone());
        // A workspace chat in topics: `/topic`, its digest, close passes.
        sessions.set_topics(bots.topics_link());
        // The bot network needs the Edge: a signed-in (or dev-bearer)
        // profile. Without one its tools and RPCs say so.
        if let Some(edge) = bots_edge {
            bots.attach_network(Arc::new(crate::bots::HttpBotEdge::new(edge)));
        }
        // Worktree materialization for Run commands carrying a WorktreeSpec
        // happens on the HOST at drain time (see `DocHost::materialize_worktree`).
        doc_host.set_repos(repos.clone());
        let terminals = Terminals::new();
        let uploads = Uploads::from_root_with_fallback(
            profile.uploads_root(),
            legacy_uploads_root.as_deref(),
        );
        // A recorded local→synced import grants this account the local
        // profile's uploads root read-only — transcripts imported earlier
        // embed absolute paths under it (same shape as the legacy adoption).
        if profile.scope() != WorkspaceScope::Local
            && let Some(root) = host::local_import::marker_grants_read_root(
                data_dir,
                profile.org_id(),
                profile.user_id(),
            )
        {
            uploads.add_read_only_root(&root);
        }
        let local_import = (profile.scope() == WorkspaceScope::Synced).then(|| {
            host::local_import::LocalImporter::new(
                data_dir,
                &device_id,
                profile.org_id(),
                profile.user_id(),
                store_for_import.clone(),
                profile.store_root().join("journals"),
                workspace.clone(),
                uploads.clone(),
            )
        });
        let migrations = session::migrations::ChatMigrations::new(
            sessions.clone(),
            doc_host.clone(),
            workspace.clone(),
            journal,
            uploads.clone(),
            profile.store_root(),
        );
        let title_settings = session::title_settings::TitleSettingsStore::new(data_dir);
        let context_recovery = session::context_recovery::ContextRecoveryService::new(
            sessions.clone(),
            doc_host.clone(),
            workspace.clone(),
            session_forks.clone(),
            registry.clone(),
            session::context_recovery::ContextRecoverySettingsStore::new(data_dir),
        );
        let recovery = context_recovery.downgrade();
        let github = git::github::Github::new(git::github::GithubConfig::detect(), data_dir);
        sessions.set_titles(
            TitleGenerator::new(workspace.clone(), registry.clone(), repos.clone())
                .with_settings(title_settings.clone()),
        );
        let diff_sync = CheckoutDiffSync::start(repos.clone(), workspace.clone(), &device_id);
        // Turn starts snapshot the checkout tree — the "Latest turn" diff base
        // and the start of each round; a settled round records the files it
        // changed on its last answer.
        let turn_diff = diff_sync.clone();
        let turn_docs = doc_host.clone();
        let turn_bots = bots.clone();
        sessions.set_turn_listener(Arc::new(move |chat_id, event| match event {
            session::engine::TurnEvent::Start { cwd, opens_round } => {
                turn_diff.note_turn_start(chat_id, cwd, opens_round);
            }
            session::engine::TurnEvent::End => {
                // Release any direct-work checkout write leases held by this
                // topic now that its turn has finished.
                turn_bots.release_write_leases(chat_id);
                // Read the round's last answer NOW: the next round's prompt
                // may land before its diff does.
                let target = turn_docs.open(chat_id).ok().and_then(|handle| {
                    let entry_id = handle.doc().last_assistant_entry_id()?;
                    Some((handle, entry_id))
                });
                // A round that failed with a trigger phrase restarts with
                // supplementary context, in the background.
                recovery.on_round_end(chat_id);
                let Some((handle, entry_id)) = target else {
                    turn_diff.drop_round(chat_id);
                    return;
                };
                let docs = turn_docs.clone();
                let chat = chat_id.to_string();
                turn_diff.note_turn_end(chat_id, move |changes| {
                    match handle.doc().set_turn_changes(&entry_id, &changes) {
                        Ok(true) => docs.flush_chat_sync(&chat),
                        Ok(false) => {}
                        Err(err) => tracing::warn!(chat = %chat, error = %err,
                            "recording round changes failed"),
                    }
                });
            }
        }));
        let spaces_sync = SpacesSync::start(repos.clone(), workspace.clone(), &device_id);
        let desktop = crate::computer_use::DesktopController::new(
            data_dir,
            crate::computer_use::DesktopHostConfig::headless(),
        );
        desktop.attach_runtime(sessions.clone(), workspace.clone());
        bots.start_indexer();
        bots.start_hosts();
        // A level changed while a run is live reaches its process at once.
        sessions.start_live_levels();
        memory.start();
        Ok(Self {
            sessions,
            doc_host,
            workspace,
            registry,
            repos,
            terminals,
            diff_sync,
            spaces_sync,
            uploads,
            title_settings,
            github,
            mcp_logins: Arc::new(Default::default()),
            provider_logins: Arc::new(Default::default()),
            side_chats,
            session_forks,
            bots,
            memory,
            migrations,
            context_recovery,
            desktop,
            device_id,
            local_import,
            workspace_scope: profile.scope(),
            auth: Mutex::new(None),
            links: Mutex::new(None),
            trust: Mutex::new(None),
            e2e: Mutex::new(None),
            e2e_reseal: Mutex::new(None),
            updater: Mutex::new(None),
            pi_runtime: Mutex::new(None),
            updater_wake: Mutex::new(None),
            pi_runtime_reload: Mutex::new(None),
            pi_forget: Mutex::new(None),
            _instance_lock: lock,
        })
    }

    pub fn workspace_scope(&self) -> WorkspaceScope {
        self.workspace_scope
    }

    /// Configure Computer Use v1 host eligibility, platform backend, and excluded host PID.
    /// Headless runtimes keep the default `DesktopHostConfig::headless()` (`local_desktop_mode = false`).
    pub fn configure_desktop(&self, config: crate::computer_use::DesktopHostConfig) {
        self.desktop.configure(config);
    }

    /// Attach the auth service (before building the RPC service / relays).
    pub fn set_auth(&self, auth: Auth) {
        let workspace = self.workspace.clone();
        let expected_user = workspace.user_id().to_string();
        let expected_org = workspace.org_id().to_string();
        workspace.set_notification_event_hook(host::notification_events::hook(
            auth.clone(),
            workspace.clone(),
            expected_user,
            expected_org,
        ));
        let profile = auth.clone();
        self.bots.set_owner(Arc::new(move || {
            profile.state().user().map(|user| crate::bots::Owner {
                name: user.name.clone().unwrap_or_else(|| user.email.clone()),
                avatar_url: user.avatar_url.clone(),
            })
        }));
        *lock(&self.auth) = Some(auth);
    }

    /// The attached auth service, or a lazily-created dev-mode one (in-process embeds
    /// that never wired WorkOS still answer AuthStatus honestly).
    pub fn auth(&self) -> Auth {
        let mut slot = lock(&self.auth);
        slot.get_or_insert_with(|| {
            let dev_user = cypher_env::var("EDGE_TOKEN")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "dev-user".into());
            let mut config = AuthConfig::new("http://localhost:27640", std::env::temp_dir());
            config.dev_user_id = dev_user;
            Auth::new(config)
        })
        .clone()
    }

    /// Attach the peer link cache — enables `targetDeviceId` routing.
    pub fn set_links(&self, links: Arc<cypher_rpc::LinkCache>) {
        self.bots.set_links(links.clone());
        *lock(&self.links) = Some(links);
    }

    pub fn links(&self) -> Option<Arc<cypher_rpc::LinkCache>> {
        lock(&self.links).clone()
    }

    pub fn set_trust(&self, trust: crate::device_trust::DeviceTrust) {
        self.doc_host.set_command_trust(Arc::new(trust.clone()));
        // Runs launch from signed records under "Only paired devices".
        self.workspace.set_launch_hook(self.doc_host.launch_hook());
        // Chain heads pushed over the registry socket (T1) pace the chain sync.
        let signals = trust.clone();
        self.workspace
            .set_trust_hook(Arc::new(move |signal| signals.registry_signal(signal)));
        // If E2E was already attached, wire chain-piggybacked e2eHead hints too.
        if let Some(e2e) = self.e2e() {
            let ring = e2e.keyring;
            trust.set_e2e_head_hook(Arc::new(move |head| {
                ring.registry_signal(crate::e2e::RegistryE2e::ChainHead(head));
            }));
        }
        *lock(&self.trust) = Some(trust);
    }

    pub fn trust(&self) -> Option<crate::device_trust::DeviceTrust> {
        lock(&self.trust).clone()
    }

    /// Attach end-to-end encryption (docs/design/e2e-chats.md): the registry
    /// replica seals and unseals through the key ring, encrypted chats dial
    /// their `e2e1` rooms, a rotation re-keys the rows this device hosts.
    /// Call before chats open.
    pub fn set_e2e(&self, e2e: crate::e2e::E2e) {
        let keyring = e2e.keyring.clone();
        self.workspace
            .set_sealer(Arc::new(crate::e2e::RegistrySealer::new(keyring.clone())));
        let workspace = self.workspace.clone();
        keyring.set_clients_hook(Arc::new(move || workspace.registry_clients()));
        let workspace = self.workspace.clone();
        let ring = keyring.clone();
        keyring.set_rotated_hook(Arc::new(move |_version| {
            crate::e2e::rekey_hosted_rows(&workspace, &ring);
        }));
        self.doc_host.set_e2e(e2e.clone());
        // Conversions (§9): the host turns requested chats, workspaces and
        // memory stores into encrypted ones, resuming any it had started.
        if let Some(converter) = crate::e2e::Converter::new(&self.doc_host, &self.workspace, &e2e) {
            converter.start();
            self.doc_host.set_converter(converter);
        }
        // E2E heads pushed over the registry socket (T2) pace the key sync.
        let ring = keyring.clone();
        self.workspace
            .set_e2e_hook(Arc::new(move |signal| ring.registry_signal(signal)));
        // Every `GET /trust/chain` also piggybacks `e2eHead` for free.
        if let Some(trust) = self.trust() {
            let ring = keyring.clone();
            trust.set_e2e_head_hook(Arc::new(move |head| {
                ring.registry_signal(crate::e2e::RegistryE2e::ChainHead(head));
            }));
        }
        // Boot recovery ran before the sealer: what it wrote to encrypted
        // rows without a key was held (`set_sealer` wrote it where a key
        // opens), and rows it couldn't read were left; finish those now.
        self.sessions.recover_orphaned_subagents_held();
        // The registry replica flags shipped clients' plain writes over
        // sealed fields as it reads them; seal them again after each change.
        // A key that opens late (a key sync, a row's key arriving with the
        // registry) writes what was held for it.
        let workspace = self.workspace.clone();
        let sessions = self.sessions.clone();
        let mut chats = self.workspace.watch_chats();
        let mut keys = keyring.watch();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = chats.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                    changed = keys.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                }
                workspace.reseal_due();
                workspace.write_held();
                sessions.recover_orphaned_subagents_held();
            }
        });
        if let Some(previous) = lock(&self.e2e_reseal).replace(task) {
            previous.abort();
        }
        *lock(&self.e2e) = Some(e2e);
    }

    pub fn e2e(&self) -> Option<crate::e2e::E2e> {
        lock(&self.e2e).clone()
    }

    /// Attach the release checker (before building the RPC service).
    pub fn set_updater_wake(&self, handle: tokio::task::JoinHandle<()>) {
        *lock(&self.updater_wake) = Some(handle);
    }

    pub fn set_updater(&self, updater: cypher_update::Updater) {
        *lock(&self.updater) = Some(updater);
    }

    pub fn updater(&self) -> Option<cypher_update::Updater> {
        lock(&self.updater).clone()
    }

    /// Attach the Runtime manager. Every Runtime activation it performs —
    /// the six-hourly background install included — must reload Pi
    /// discovery and recycle parked children, exactly like the Settings →
    /// Install RPC path does, or the harness keeps serving the previous
    /// bundle's model catalog (minus any newly bundled provider) until the
    /// engine restarts.
    pub fn set_pi_runtime(&self, runtime: pi::runtime::PiRuntimeManager) {
        let registry = self.registry.clone();
        let sessions = self.sessions.clone();
        let reload = runtime.spawn_reload_on_install(move || {
            let registry = registry.clone();
            let sessions = sessions.clone();
            async move {
                tracing::info!("pi runtime replaced; reloading pi discovery and parked sessions");
                registry.invalidate_discovery(HarnessId::Pi);
                sessions
                    .recycle_idle_sessions(crate::session::engine::Recycle::AllRuntimes)
                    .await;
                // A Runtime with the goal tools arrived: §3.9's carry-over, once.
                let carry = sessions.clone();
                if let Ok(carried @ 1..) =
                    tokio::task::spawn_blocking(move || carry.carry_over_pi_goals()).await
                {
                    tracing::info!(carried, "pi-goal goals carried over as paused");
                }
            }
        });
        if let Some(previous) = lock(&self.pi_runtime_reload).replace(reload) {
            previous.abort();
        }
        // The engine runs `/goal` while the active Runtime carries the goal
        // tools (commands.md §3.9); an older one keeps pi-goal on Pi.
        self.sessions.seed_goal_settings(&runtime.paths().agent_dir);
        let current = runtime.paths().current.clone();
        self.sessions.set_goal_availability(Arc::new(move || {
            current.join("extensions").join("cypher-goal.ts").is_file()
        }));
        // §3.9: the chats an older Runtime's pi-goal left a goal in, once.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let sessions = self.sessions.clone();
            handle.spawn_blocking(move || match sessions.carry_over_pi_goals() {
                0 => {}
                carried => tracing::info!(carried, "pi-goal goals carried over as paused"),
            });
        }
        // A deleted chat's permission traces go on its host, whichever
        // device deleted it: the one place every deletion reaches here is
        // the row's tombstone (pi/forget.rs).
        if let Some(task) = pi::forget::spawn(self.workspace.clone(), runtime.paths().clone())
            && let Some(previous) = lock(&self.pi_forget).replace(task)
        {
            previous.abort();
        }
        *lock(&self.pi_runtime) = Some(runtime);
    }

    pub fn pi_runtime(&self) -> Option<pi::runtime::PiRuntimeManager> {
        lock(&self.pi_runtime).clone()
    }

    /// Start hosting our device room: serve the full RPC surface to relay clients and
    /// warm-open chat docs on nudges (§7 cold-chat command delivery). The token source
    /// re-reads auth on every (re)dial, so token refreshes take effect at reconnect.
    pub fn start_host_relay(&self, edge_url: &str) -> cypher_rpc::HostRelay {
        let auth = self.auth();
        let bots = self.bots.clone();
        let joined = self.bots.clone();
        let mut config =
            cypher_rpc::HostRelayConfig::new(edge_url, self.device_id.clone(), Arc::new(auth))
                .with_bots_nudge(Arc::new(move |room: String| bots.bots_nudged(room)))
                // A nudge lost while the socket was away is found on the join.
                .with_on_join(Arc::new(move || joined.host_relay_joined()));
        if let Some(trust) = self.trust() {
            config = config.with_trust(Arc::new(trust));
        }
        let doc_host = self.doc_host.clone();
        let on_nudge: cypher_rpc::NudgeHandler = Arc::new(move |chat_id: String| {
            // Opening the doc joins its room + syncs; drain fires on the change
            // subscription — the command executes with no standing per-chat socket.
            match doc_host.open(&chat_id) {
                Ok(_) => tracing::info!(chat = %chat_id, "nudge: chat doc opened"),
                Err(err) => {
                    tracing::warn!(chat = %chat_id, error = %err, "nudge: open failed")
                }
            }
        });
        // Device-trust methods answer only for this device's own viewports;
        // encrypted chats' content crosses only Noise sessions.
        let workspace = self.workspace.clone();
        let e2e = self.e2e();
        let guard: crate::rpc::relay::ContentGuard = Arc::new(move |_method, params| {
            let (chats, bots) = crate::rpc::relay::named_rows(params);
            if chats.is_empty() && bots.is_empty() {
                return e2e.as_ref().is_some_and(|e2e| e2e.keyring.holds_key());
            }
            chats.iter().any(|chat| workspace.chat_encrypted(chat))
                || bots.iter().any(|bot| {
                    workspace
                        .row_e2e("bots", bot)
                        .is_some_and(|e2e| e2e.state == cypher_e2e::RowState::On)
                })
        });
        let service = Arc::new(
            crate::rpc::RelayRpc::new(self.rpc_service(), self.device_id.clone())
                .with_content_guard(guard),
        );
        cypher_rpc::HostRelay::spawn(config, service, on_nudge)
    }

    /// The restricted service behind the agent socket (`rpc::AgentRpc`).
    pub fn agent_rpc_service(&self) -> Arc<crate::rpc::AgentRpc> {
        Arc::new(crate::rpc::AgentRpc::new(self.rpc_service()))
    }

    pub fn rpc_service(&self) -> Arc<EngineRpc> {
        let mut rpc = EngineRpc::new(
            self.sessions.clone(),
            self.doc_host.clone(),
            self.workspace.clone(),
            self.registry.clone(),
            self.repos.clone(),
            self.terminals.clone(),
            self.diff_sync.clone(),
            self.uploads.clone(),
            self.side_chats.clone(),
            self.session_forks.clone(),
            self.workspace_scope,
        )
        .with_auth(self.auth())
        .with_mcp_logins(self.mcp_logins.clone())
        .with_provider_logins(self.provider_logins.clone())
        .with_title_settings(self.title_settings.clone())
        .with_context_recovery(self.context_recovery.clone())
        .with_migrations(self.migrations.clone())
        .with_github(self.github.clone())
        .with_bots(self.bots.clone())
        .with_memory(self.memory.clone())
        .with_desktop(self.desktop.clone());
        if let Some(links) = self.links() {
            rpc = rpc.with_links(links);
        }
        if let Some(trust) = self.trust() {
            rpc = rpc.with_trust(trust);
        }
        if let Some(e2e) = self.e2e() {
            rpc = rpc.with_e2e(e2e);
        }
        if let Some(updater) = self.updater() {
            rpc = rpc.with_updater(updater);
        }
        if let Some(runtime) = self.pi_runtime() {
            rpc = rpc.with_pi_runtime(runtime);
        }
        if let Some(importer) = self.local_import.clone() {
            rpc = rpc.with_local_import(importer);
        }
        Arc::new(rpc)
    }

    /// Revoke every account-scoped transport before any slower graceful
    /// draining. Connected sockets remain authorized by their handshake, so
    /// clearing credentials alone is not a security boundary.
    pub fn disconnect_edge(&self) {
        self.mcp_logins.cancel_all();
        self.provider_logins.cancel_all();
        if let Some(links) = self.links() {
            links.disconnect_all();
        }
        self.doc_host.disconnect_edge();
        self.workspace.disconnect_edge();
    }

    /// Graceful teardown: settle live runs (streaming entries stamped `aborted`),
    /// kill live PTYs, stamp our workspace `lastSeenAt`, and flush every open doc
    /// snapshot.
    pub async fn shutdown(&self) {
        self.mcp_logins.cancel_all();
        self.provider_logins.cancel_all();
        // Reap temporary Side Chats FIRST: interrupt their live runs and drop
        // every ephemeral doc (host-memory only — dispose leaves no durable
        // remnants; a promoted chat is untouched) BEFORE the general session
        // teardown settles/flushes the remaining normal chats.
        if let Some(trust) = self.trust() {
            trust.shutdown();
        }
        if let Some(converter) = self.doc_host.converter() {
            converter.shutdown();
        }
        if let Some(e2e) = self.e2e() {
            e2e.keyring.shutdown();
        }
        if let Some(task) = lock(&self.e2e_reseal).take() {
            task.abort();
        }
        self.side_chats.shutdown().await;
        self.desktop.shutdown();
        self.sessions.shutdown().await;
        // Store the settled runs NOW, not only at the end: the desktop app
        // gives its quit hook a fraction of a second, and a run's `Done`
        // is already in its journal — a doc still holding the streaming
        // entry would leave boot recovery a closed journal over a run that
        // never settled (its question unanswerable, its Stop a no-op).
        self.doc_host.flush_all();
        self.terminals.shutdown();
        // Cancel + await every worker that can reach Edge before flushing: a
        // replaced synced runtime must not keep polling releases or draining
        // the attachment outbox under the old identity after Local boots.
        let wake = lock(&self.updater_wake).take();
        if let Some(wake) = wake {
            wake.abort();
            let _ = wake.await;
        }
        let updater = lock(&self.updater).take();
        if let Some(updater) = updater {
            updater.shutdown().await;
        }
        let reload = lock(&self.pi_runtime_reload).take();
        if let Some(reload) = reload {
            reload.abort();
            let _ = reload.await;
        }
        let forget = lock(&self.pi_forget).take();
        if let Some(forget) = forget {
            forget.abort();
            let _ = forget.await;
        }
        let pi_runtime = lock(&self.pi_runtime).take();
        if let Some(runtime) = pi_runtime {
            runtime.shutdown().await;
        }
        self.diff_sync.shutdown().await;
        self.spaces_sync.shutdown().await;
        self.bots.shutdown().await;
        self.memory.shutdown().await;
        self.doc_host.shutdown_workers().await;
        self.doc_host.flush_all();
        self.workspace.shutdown();
        // Break the sessions ⇄ doc-host retain cycle so the replaced graph can
        // actually be freed once the last handle drops.
        self.sessions.clear_doc_host();
    }
}
