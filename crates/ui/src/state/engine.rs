//! The engine handle: connect to a running engine daemon or embed one.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use cypher_engine::rpc::AuthRpc;
use cypher_engine::{DesktopHostConfig, Engine, EngineConfig, EngineRuntime, InstanceLock};
use cypher_proto::{EngineInfo, HarnessId};
use cypher_rpc::{RpcClient, RpcError, RpcReply, RpcService, memory_client, methods};

/// Everything needed to reach (or start) an engine.
#[derive(Debug, Clone)]
pub struct EngineBootConfig {
    /// Data directory for the embedded engine (`~/.cypher`).
    pub data_dir: PathBuf,
    /// Private Unix IPC socket to probe / serve.
    pub ipc_socket: PathBuf,
    /// Edge base URL for the embedded engine.
    pub edge_url: String,
    /// Bearer for edge room joins; `None` runs offline.
    pub edge_token: Option<String>,
    /// Workspace org override for explicit dev-mode runs.
    pub org_id: Option<String>,
    /// WorkOS client id for production authentication.
    pub workos_client_id: Option<String>,
    /// Harness for doc-command runs on chats without a per-chat config.
    pub default_harness: HarnessId,
}

/// How this UI reached its engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineMode {
    /// Engine embedded in this process (in-memory RPC transport).
    InProcess,
    /// Connected to a separate daemon over localhost WebSocket.
    Remote { url: String },
}

/// One of the two ways to own an engine connection. Both end at an [`RpcClient`]
/// speaking the identical protocol — the trait only differs in provenance and
/// teardown.
#[async_trait]
pub(super) trait EngineBackend: Send + Sync {
    fn client(&self) -> &RpcClient;
    fn mode(&self) -> EngineMode;
    /// Graceful teardown (drains runs / flushes docs for the in-process engine).
    async fn shutdown(&self);
}

/// Embedded engine: owns the [`EngineCore`] and an in-memory RPC loop.
struct InProcessEngine {
    runtime: Arc<tokio::sync::Mutex<Option<EngineRuntime>>>,
    boot_task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    refresh_task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Listener task, taken and joined during shutdown before releasing ownership.
    ipc_task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    client: RpcClient,
}

#[async_trait]
impl EngineBackend for InProcessEngine {
    fn client(&self) -> &RpcClient {
        &self.client
    }
    fn mode(&self) -> EngineMode {
        EngineMode::InProcess
    }
    async fn shutdown(&self) {
        async fn stop(slot: &tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>) {
            if let Some(task) = slot.lock().await.take() {
                task.abort();
                let _ = task.await;
            }
        }
        stop(&self.boot_task).await;
        // Stop accepting first: a viewport must not connect midway through the
        // drain and queue work against stores that are closing.
        stop(&self.ipc_task).await;
        stop(&self.refresh_task).await;
        if let Some(runtime) = self.runtime.lock().await.take() {
            runtime.shutdown().await;
        }
    }
}

#[derive(Clone)]
pub(super) enum DeferredEngineState {
    Waiting,
    Ready,
    Failed(String),
}

/// Serves engine identity and AuthRpc immediately, then holds data calls only
/// while a captured synced profile still needs organization onboarding.
/// Existing subscriptions attach to the assembled service without reconnecting.
struct DeferredEngineRpc {
    auth: AuthRpc,
    engine_info: EngineInfo,
    state: tokio::sync::watch::Receiver<DeferredEngineState>,
    service: Arc<tokio::sync::OnceCell<Arc<dyn RpcService>>>,
}

#[async_trait]
impl RpcService for DeferredEngineRpc {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError> {
        if method == methods::ENGINE_INFO {
            return RpcReply::value(&self.engine_info);
        }
        if method == methods::ENGINE_READY {
            let mut state = self.state.clone();
            return match wait_for_deferred_engine(&mut state).await {
                Ok(()) => RpcReply::value(&serde_json::json!({ "ready": true })),
                Err(message) => Err(RpcError::Failed(message)),
            };
        }
        if AuthRpc::handles(method) {
            return self.auth.handle(method, params).await;
        }

        let mut state = self.state.clone();
        loop {
            let current = { state.borrow().clone() };
            match current {
                DeferredEngineState::Waiting => {}
                DeferredEngineState::Ready => {
                    let service = self.service.get().ok_or_else(|| {
                        RpcError::Failed(
                            "embedded engine became ready without an RPC service".into(),
                        )
                    })?;
                    return service.handle(method, params).await;
                }
                DeferredEngineState::Failed(message) => return Err(RpcError::Failed(message)),
            }
            state.changed().await.map_err(|_| RpcError::Closed)?;
        }
    }
}

pub(super) async fn wait_for_deferred_engine(
    state: &mut tokio::sync::watch::Receiver<DeferredEngineState>,
) -> Result<(), String> {
    loop {
        let current = { state.borrow().clone() };
        match current {
            DeferredEngineState::Waiting => {}
            DeferredEngineState::Ready => return Ok(()),
            DeferredEngineState::Failed(message) => return Err(message),
        }
        state
            .changed()
            .await
            .map_err(|_| "embedded engine assembly ended without a result".to_string())?;
    }
}

/// External same-user daemon over a private Unix socket.
struct RemoteEngine {
    client: Arc<RpcClient>,
    url: String,
    lifecycle_task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

#[async_trait]
impl EngineBackend for RemoteEngine {
    fn client(&self) -> &RpcClient {
        &self.client
    }
    fn mode(&self) -> EngineMode {
        EngineMode::Remote {
            url: self.url.clone(),
        }
    }
    async fn shutdown(&self) {
        // The daemon outlives this viewport; only stop our readiness probe.
        if let Some(task) = self.lifecycle_task.lock().await.take() {
            task.abort();
        }
    }
}

/// A test engine answering from `service` over the in-memory transport.
#[cfg(test)]
struct ServiceEngine(RpcClient);

#[cfg(test)]
#[async_trait]
impl EngineBackend for ServiceEngine {
    fn client(&self) -> &RpcClient {
        &self.0
    }
    fn mode(&self) -> EngineMode {
        EngineMode::InProcess
    }
    async fn shutdown(&self) {}
}

#[cfg(test)]
impl EngineHandle {
    /// An engine handle whose calls `service` answers. Call inside a tokio
    /// runtime: the transport spawns its server task there.
    pub(crate) fn for_service(service: Arc<dyn RpcService>) -> Self {
        Self {
            inner: Arc::new(ServiceEngine(memory_client(service))),
            engine_info: EngineInfo {
                device_id: "dev".into(),
                workspace_scope: cypher_proto::WorkspaceScope::Local,
            },
            deferred_state: None,
        }
    }
}

/// Cheaply clonable handle to whichever backend won the probe.
#[derive(Clone)]
pub struct EngineHandle {
    pub(super) inner: Arc<dyn EngineBackend>,
    pub(super) engine_info: EngineInfo,
    pub(super) deferred_state: Option<tokio::sync::watch::Receiver<DeferredEngineState>>,
}

impl EngineHandle {
    /// Probe the IPC socket and connect (daemon listening) or embed (nothing there).
    /// Must run on the tokio runtime (`Tokio::spawn`): both transports spawn
    /// tokio tasks.
    pub async fn bootstrap(config: EngineBootConfig) -> anyhow::Result<EngineHandle> {
        Self::bootstrap_with_handshake_timeout(config, cypher_rpc::LOCAL_HANDSHAKE_TIMEOUT).await
    }

    pub(super) async fn bootstrap_with_handshake_timeout(
        config: EngineBootConfig,
        handshake_timeout: std::time::Duration,
    ) -> anyhow::Result<EngineHandle> {
        anyhow::ensure!(
            config.ipc_socket == cypher_env::ipc_socket(&config.data_dir)?,
            "Engine IPC socket does not match the selected data directory"
        );
        // Invariant: at most one bootstrap per data directory (identified by
        // its canonical IPC socket) runs probe+embed at a time. The winner
        // binds the deferred IPC listener before releasing the gate, so a
        // concurrent viewport's probe finds it and attaches as Remote instead
        // of racing it for the data dir. Keying per socket also prevents
        // independent data dirs (for example parallel unit tests) from queuing
        // behind each other.
        let gate = bootstrap_gate_for(&config.ipc_socket);
        let _gate = gate.lock().await;

        if let Some(handle) =
            Self::attach_to_daemon(&config.ipc_socket, &config.data_dir, handshake_timeout).await?
        {
            return Ok(handle);
        }

        tracing::info!(data_dir = %config.data_dir.display(), "no daemon on Unix socket; embedding engine");
        let engine_config = EngineConfig {
            data_dir: config.data_dir,
            edge_url: config.edge_url,
            edge_token: config.edge_token,
            ipc_socket: config.ipc_socket,
            default_harness: config.default_harness,
            org_id: config.org_id,
            workos_client_id: config.workos_client_id,
        };

        // Own the data dir before opening anything under it or binding IPC —
        // the lock, not the socket bind, is the ownership decision. A failed
        // acquire means an out-of-process engine holds the dir but was not
        // serving IPC at probe time (a daemon mid-start): wait for its
        // listener, re-trying the lock in case it dies instead.
        std::fs::create_dir_all(&engine_config.data_dir)?;
        let lock_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let lock = loop {
            match InstanceLock::acquire(&engine_config.data_dir) {
                Ok(lock) => break lock,
                Err(err) => {
                    if std::time::Instant::now() >= lock_deadline {
                        return Err(err.into());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    if let Some(handle) = Self::attach_to_daemon(
                        &engine_config.ipc_socket,
                        &engine_config.data_dir,
                        handshake_timeout,
                    )
                    .await?
                    {
                        return Ok(handle);
                    }
                }
            }
        };

        let auth = Engine::build_auth(&engine_config).await;
        let workspace_scope = Engine::initial_workspace_scope(&auth);
        let initial_profile = Engine::resolve_profile(&engine_config, &auth, workspace_scope)?;
        let profile_is_resolved = initial_profile.is_some();
        let engine_info = Engine::engine_info(&engine_config, workspace_scope)?;
        let refresh_task = auth.spawn_refresh_loop();
        let (state_tx, mut state_rx) = tokio::sync::watch::channel(DeferredEngineState::Waiting);
        let assembled_service = Arc::new(tokio::sync::OnceCell::new());
        let service: Arc<dyn RpcService> = Arc::new(DeferredEngineRpc {
            auth: AuthRpc::new(auth.clone()),
            engine_info: engine_info.clone(),
            state: state_rx.clone(),
            service: assembled_service.clone(),
        });
        let client = memory_client(service.clone());

        // Serve the same service on the IPC socket so a terminal viewport can
        // attach to this window's engine with no setup. Deliberately the
        // *deferred* service, not the assembled one: a viewport that connects
        // during cloud onboarding gets EngineInfo and AuthRpc immediately, and
        // its data subscriptions wait exactly as this window's do.
        //
        // Fail closed: an embedded engine must own its private IPC endpoint.
        let ipc_task = Some(cypher_engine::serve_ipc(&engine_config.ipc_socket, service).await?);
        let runtime = Arc::new(tokio::sync::Mutex::new(None));
        let runtime_for_boot = runtime.clone();
        let service_for_boot = assembled_service.clone();
        // The instance lock rides into the boot task and is consumed by
        // assembly — held through sign-in onboarding too, because this process
        // owns the data dir from the moment it decided to embed.
        let boot_task = tokio::spawn(async move {
            let profile = match initial_profile {
                Some(profile) => profile,
                None => {
                    let mut auth_state = auth.watch_state();
                    while !auth_state.borrow().is_signed_in() {
                        if auth_state.changed().await.is_err() {
                            state_tx.send_replace(DeferredEngineState::Failed(
                                "authentication state closed before workspace onboarding".into(),
                            ));
                            return;
                        }
                    }
                    match Engine::resolve_profile(&engine_config, &auth, workspace_scope) {
                        Ok(Some(profile)) => profile,
                        Ok(None) => {
                            state_tx.send_replace(DeferredEngineState::Failed(
                                "workspace onboarding completed without an organization".into(),
                            ));
                            return;
                        }
                        Err(err) => {
                            state_tx.send_replace(DeferredEngineState::Failed(err.to_string()));
                            return;
                        }
                    }
                }
            };

            match Engine::assemble_runtime_with_desktop(
                &engine_config,
                auth,
                profile,
                Some(lock),
                DesktopHostConfig::local_desktop(),
            )
            .await
            {
                Ok(engine_runtime) => {
                    let service: Arc<dyn RpcService> = engine_runtime.core().rpc_service();
                    *runtime_for_boot.lock().await = Some(engine_runtime);
                    if service_for_boot.set(service).is_err() {
                        state_tx.send_replace(DeferredEngineState::Failed(
                            "embedded engine RPC service was assembled more than once".into(),
                        ));
                        return;
                    }
                    state_tx.send_replace(DeferredEngineState::Ready);
                }
                Err(err) => {
                    tracing::error!(error = %err, "embedded engine assembly failed");
                    state_tx.send_replace(DeferredEngineState::Failed(format!("{err:#}")));
                }
            }
        });
        let handle = EngineHandle {
            inner: Arc::new(InProcessEngine {
                runtime,
                boot_task: tokio::sync::Mutex::new(Some(boot_task)),
                refresh_task: tokio::sync::Mutex::new(Some(refresh_task)),
                ipc_task: tokio::sync::Mutex::new(ipc_task),
                client,
            }),
            engine_info,
            deferred_state: Some(state_rx.clone()),
        };
        // Local, development, and already-resolved synced profiles need no
        // authentication UI while assembling. Keep the viewport Connecting
        // until their stores and journals are actually open, and surface a
        // boot failure through the existing bootstrap error path.
        if profile_is_resolved && let Err(message) = wait_for_deferred_engine(&mut state_rx).await {
            handle.shutdown().await;
            return Err(anyhow::anyhow!(message));
        }
        Ok(handle)
    }

    /// Embed only if no listener is present. A failed handshake or missing
    /// identity is an error, never permission to start a second engine.
    async fn attach_to_daemon(
        ipc_socket: &std::path::Path,
        data_dir: &std::path::Path,
        handshake_timeout: std::time::Duration,
    ) -> anyhow::Result<Option<EngineHandle>> {
        let url = format!("unix:{}", ipc_socket.display());
        if !cypher_rpc::probe_local(ipc_socket).await? {
            return Ok(None);
        }
        tracing::info!(%url, "engine daemon detected; connecting");
        match cypher_rpc::connect_local_with_timeout(ipc_socket, handshake_timeout).await {
            Ok(client) => match query_engine_info(&client).await {
                Ok(engine_info) => {
                    let expected = std::fs::read_to_string(data_dir.join("device-id"))?;
                    anyhow::ensure!(
                        !expected.trim().is_empty() && expected.trim() == engine_info.device_id,
                        "IPC engine identity does not match the selected data directory"
                    );
                    // The daemon outlives this window and may restart under
                    // it (an update, a crash): the next request then dials
                    // the same socket again, and the watches, which
                    // resubscribe when their streams end, pick up from the
                    // new engine. Without this they retried on the closed
                    // connection for the rest of the window's life.
                    let client = client.with_redial(redial(
                        tokio::runtime::Handle::current(),
                        ipc_socket.to_path_buf(),
                        engine_info.device_id.clone(),
                    ));
                    let client = Arc::new(client);
                    let (state_tx, state_rx) =
                        tokio::sync::watch::channel(DeferredEngineState::Waiting);
                    let lifecycle_client = client.clone();
                    let lifecycle_task = tokio::spawn(async move {
                        let state = match lifecycle_client
                            .call(methods::ENGINE_READY, serde_json::json!({}))
                            .await
                        {
                            Ok(_) => DeferredEngineState::Ready,
                            Err(err) => DeferredEngineState::Failed(err.to_string()),
                        };
                        state_tx.send_replace(state);
                    });
                    Ok(Some(EngineHandle {
                        inner: Arc::new(RemoteEngine {
                            client,
                            url,
                            lifecycle_task: tokio::sync::Mutex::new(Some(lifecycle_task)),
                        }),
                        engine_info,
                        deferred_state: Some(state_rx),
                    }))
                }
                Err(err) => {
                    tracing::warn!(
                        %url,
                        error = %err,
                        "listener did not provide engine identity; refusing to attach"
                    );
                    Err(anyhow::anyhow!("IPC engine identity unavailable: {err}"))
                }
            },
            // An unresponsive endpoint is not an empty slot. Do not embed.
            Err(err) => {
                tracing::warn!(%url, error = %err, "IPC handshake failed; refusing to attach");
                Err(anyhow::anyhow!("IPC handshake failed: {err}"))
            }
        }
    }

    pub fn client(&self) -> &RpcClient {
        self.inner.client()
    }

    pub fn mode(&self) -> EngineMode {
        self.inner.mode()
    }

    pub fn engine_info(&self) -> &EngineInfo {
        &self.engine_info
    }

    pub(super) fn deferred_state(
        &self,
    ) -> Option<tokio::sync::watch::Receiver<DeferredEngineState>> {
        self.deferred_state.clone()
    }

    pub async fn shutdown(&self) {
        self.inner.shutdown().await;
    }
}

/// Per-IPC-socket bootstrap mutex. The next lookup prunes idle entries.
fn bootstrap_gate_for(ipc_socket: &std::path::Path) -> Arc<tokio::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock, Weak};

    static GATES: OnceLock<Mutex<HashMap<PathBuf, Weak<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let mut map = GATES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = map.get(ipc_socket).and_then(Weak::upgrade) {
        return existing;
    }
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    map.insert(ipc_socket.to_path_buf(), Arc::downgrade(&gate));
    gate
}

/// Query the current protocol first, with a conservative fallback for daemons
/// from before `EngineInfo` existed. Old daemons are always treated as synced.
/// How long a restarted engine gets to finish assembling before a redial
/// gives up (the next request tries again).
const REDIAL_READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Dials the daemon's socket again: the same engine (by device id), ready
/// to serve data calls. The dial runs on `runtime`: a request that finds the
/// connection closed comes from the window's own executor, which has no
/// Tokio reactor for the socket.
fn redial(
    runtime: tokio::runtime::Handle,
    ipc_socket: PathBuf,
    device_id: String,
) -> cypher_rpc::Redial {
    Arc::new(move || {
        let (ipc_socket, device_id) = (ipc_socket.clone(), device_id.clone());
        let dial = runtime.spawn(async move {
            let client = cypher_rpc::connect_local(&ipc_socket).await?;
            let info = query_engine_info(&client).await?;
            if info.device_id != device_id {
                return Err(RpcError::Transport(
                    "another engine answers on the IPC socket now".into(),
                ));
            }
            tokio::time::timeout(
                REDIAL_READY_TIMEOUT,
                client.call(methods::ENGINE_READY, serde_json::json!({})),
            )
            .await
            .map_err(|_| RpcError::Transport("the engine is still starting".into()))??;
            tracing::info!(socket = %ipc_socket.display(), "engine daemon reconnected");
            Ok(client)
        });
        Box::pin(async move {
            dial.await
                .map_err(|err| RpcError::Transport(format!("redial did not finish: {err}")))?
        })
    })
}

pub(super) async fn query_engine_info(client: &RpcClient) -> Result<EngineInfo, RpcError> {
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.call_as(methods::ENGINE_INFO, serde_json::json!({})),
    )
    .await
    .map_err(|_| RpcError::Transport("Engine identity check timed out".into()))?
}

#[tokio::test]
async fn bootstrap_gates_isolate_sockets_and_survive_a_cancelled_waiter() {
    use futures::FutureExt;

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("first");
    let gate = bootstrap_gate_for(&socket);
    let held = gate.lock().await;
    let other = bootstrap_gate_for(&dir.path().join("second"));
    assert!(
        other.try_lock().is_ok(),
        "an unrelated socket must not wait"
    );

    // Poll once while held, then cancel by dropping the pending lock future.
    assert!(bootstrap_gate_for(&socket).lock().now_or_never().is_none());
    let next = bootstrap_gate_for(&socket);
    assert!(Arc::ptr_eq(&gate, &next));
    drop(held);
    assert!(next.try_lock().is_ok(), "cancelled waiter kept the gate");
}
