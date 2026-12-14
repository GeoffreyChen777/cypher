//! Cypher-owned Pi runtime: on-demand download, verification, atomic
//! activation, and a device-global config boundary independent of `~/.pi`.
//!
//! Runtime archives are platform-specific and contain:
//! - `bin/node` + `bin/pi` (and optionally `bin/npm`);
//! - `pi/` (the Pi package root);
//! - `npm/` (the curated extension package project);
//! - `defaults/settings.json`;
//! - `runtime.json`.
//!
//! They are installed under `<data_dir>/pi-runtime/versions/<version>` and
//! activated through `<data_dir>/pi-runtime/current`. Mutable Pi configuration
//! lives separately under `<data_dir>/pi-runtime/agent`; its `npm` entry points
//! at the active runtime's curated package tree.
//!
//! Only the active bundle is kept. The engine enables cleanup at boot, which
//! removes every other version and abandoned install stages; each later
//! activation removes versions again, sparing any this process has run (a Pi
//! child resolves `current` to its versioned directory when it starts and
//! keeps loading files from there).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::watch;

use crate::pi::packages::{PiPackageUpdate, PiUpdateStatus};
use crate::util::lock;

const INITIAL_CHECK_DELAY: Duration = Duration::from_secs(20);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const CHECK_RETRY: Duration = Duration::from_secs(30 * 60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiRuntimePaths {
    pub root: PathBuf,
    pub current: PathBuf,
    pub executable: PathBuf,
    pub npm_executable: PathBuf,
    pub package_dir: PathBuf,
    pub agent_dir: PathBuf,
}

impl PiRuntimePaths {
    /// Where the files every Pi and Claude driver loads by path (the app's
    /// extensions, the engine client) are kept: under the data directory,
    /// never the OS temp folder, which macOS empties of files untouched for
    /// three days under a live engine (cypher_harness `pi/support.rs`).
    pub fn support_dir(&self) -> PathBuf {
        self.root.join("support")
    }

    pub fn for_data_dir(data_dir: &Path) -> Self {
        let root = data_dir.join("pi-runtime");
        let current = cypher_env::var("PI_RUNTIME_DIR")
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("current"));
        Self {
            executable: current.join("bin").join("pi"),
            npm_executable: current.join("bin").join("npm"),
            package_dir: current.join("pi"),
            agent_dir: root.join("agent"),
            root,
            current,
        }
    }

    pub fn installed(&self) -> bool {
        self.executable.is_file()
            && self.package_dir.join("package.json").is_file()
            && self.current.join("runtime.json").is_file()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiRuntimeStatus {
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default)]
    pub installing: bool,
    #[serde(default)]
    pub downloaded_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiRuntimeManifest {
    pub version: String,
    pub pi_version: String,
    #[serde(default)]
    pub plugins: BTreeMap<String, String>,
    #[serde(default)]
    pub files: BTreeMap<String, PiRuntimeFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_cypher_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiRuntimeFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledRuntime {
    pub version: String,
    pub pi_version: String,
    #[serde(default)]
    pub plugins: BTreeMap<String, String>,
}

/// The Runtime bundle currently activated for `data_dir`, if any.
pub fn installed_runtime(data_dir: &Path) -> Option<InstalledRuntime> {
    read_installed(&PiRuntimePaths::for_data_dir(data_dir))
}

/// The newest published Runtime for this Cypher edge (honours
/// `CYPHER_PI_RUNTIME_BASE_URL`). Read-only: nothing is installed.
pub async fn latest_manifest(edge_url: &str) -> Result<PiRuntimeManifest, String> {
    fetch_manifest_from(&runtime_base_url(edge_url)).await
}

fn runtime_base_url(edge_url: &str) -> String {
    cypher_env::var("PI_RUNTIME_BASE_URL")
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| public_runtime_base_url(edge_url))
        .trim_end_matches('/')
        .to_string()
}

async fn fetch_manifest_from(base_url: &str) -> Result<PiRuntimeManifest, String> {
    let url = format!("{base_url}/manifest.json");
    let response = reqwest::Client::new()
        .get(&url)
        .send()
        .await
        .map_err(|err| format!("Could not fetch Pi Runtime manifest: {err}"))?
        .error_for_status()
        .map_err(|err| format!("Could not fetch Pi Runtime manifest: {err}"))?;
    let manifest = response
        .json::<PiRuntimeManifest>()
        .await
        .map_err(|err| format!("Invalid Pi Runtime manifest: {err}"))?;
    if manifest.version.trim().is_empty() || manifest.pi_version.trim().is_empty() {
        return Err("Pi Runtime manifest is missing its version.".into());
    }
    Ok(manifest)
}

struct Inner {
    edge_url: String,
    paths: PiRuntimePaths,
    runtime_tx: watch::Sender<PiRuntimeStatus>,
    updates_tx: watch::Sender<PiUpdateStatus>,
    operation: tokio::sync::Mutex<()>,
    shutdown_tx: watch::Sender<bool>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Set by [`PiRuntimeManager::enable_cleanup`]; activations prune only then.
    cleanup: AtomicBool,
}

/// Versioned runtime directories this process has run or activated. The
/// engine runtime is rebuilt on profile switches, so this outlives any one
/// manager: children of a replaced runtime may still be loading from theirs.
static USED_VERSIONS: LazyLock<Mutex<BTreeSet<PathBuf>>> = LazyLock::new(Default::default);

fn mark_used(directory: PathBuf) {
    lock(&USED_VERSIONS).insert(directory);
}

#[derive(Clone)]
pub struct PiRuntimeManager {
    inner: Arc<Inner>,
}

impl PiRuntimeManager {
    pub fn spawn(edge_url: String, data_dir: &Path) -> Self {
        let paths = PiRuntimePaths::for_data_dir(data_dir);
        let initialization_error = if paths.installed() {
            initialize_agent(&paths, &paths.current)
                .and_then(|_| prune_stale_managed_packages(&paths, &paths.current))
                .and_then(|_| reconcile_bundled_packages(&paths, &paths.current))
                .err()
        } else {
            None
        };
        // An unreadable mcp.json stays as it is; Settings → MCP reports it.
        if paths.installed()
            && let Err(err) = crate::mcp::adopt_builtin(&paths)
        {
            tracing::warn!(error = %err, "could not move MCP servers to Pi's built-in MCP");
        }
        if let Some(active) = active_version_dir(&paths) {
            mark_used(active);
        }
        let installed = read_installed(&paths);
        let (runtime_tx, _) = watch::channel(PiRuntimeStatus {
            installed: paths.installed(),
            version: installed.as_ref().map(|runtime| runtime.version.clone()),
            installing: false,
            downloaded_bytes: 0,
            total_bytes: None,
            error: initialization_error.clone(),
        });
        let (updates_tx, _) = watch::channel(update_status(
            installed.as_ref(),
            None,
            initialization_error,
            false,
        ));
        let (shutdown_tx, shutdown) = watch::channel(false);
        let manager = Self {
            inner: Arc::new(Inner {
                edge_url,
                paths,
                runtime_tx,
                updates_tx,
                operation: tokio::sync::Mutex::new(()),
                shutdown_tx,
                task: Mutex::new(None),
                cleanup: AtomicBool::new(false),
            }),
        };
        let worker = manager.clone();
        let task = tokio::spawn(async move { worker.check_loop(shutdown).await });
        *lock(&manager.inner.task) = Some(task);
        manager
    }

    pub fn paths(&self) -> &PiRuntimePaths {
        &self.inner.paths
    }

    pub fn status(&self) -> PiRuntimeStatus {
        self.inner.runtime_tx.borrow().clone()
    }

    pub fn watch_runtime(&self) -> watch::Receiver<PiRuntimeStatus> {
        self.inner.runtime_tx.subscribe()
    }

    pub fn watch_updates(&self) -> watch::Receiver<PiUpdateStatus> {
        self.inner.updates_tx.subscribe()
    }

    /// Run `reload` after every Runtime activation this manager performs,
    /// including the six-hourly background install. Settings → Install goes
    /// through the RPC handler, which already reloads Pi discovery; the
    /// background path used to activate a new bundle (and enable its new
    /// packages in `settings.json`) while the harness kept serving the model
    /// catalog and parked children of the previous version until the engine
    /// restarted — on a long-running Linux host that hid a newly bundled
    /// provider's models even though Providers reported it connected.
    pub fn spawn_reload_on_install<F, Fut>(&self, reload: F) -> tokio::task::JoinHandle<()>
    where
        F: FnMut() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        spawn_reload_on_install(self.watch_runtime(), reload)
    }

    pub fn update_status(&self) -> PiUpdateStatus {
        self.inner.updates_tx.borrow().clone()
    }

    /// Delete old runtime versions and abandoned install stages now, and again
    /// after every activation. Only the engine calls this: it holds the
    /// data-dir instance lock, so no other process has Pi children running
    /// from this tree. CLI helpers that briefly spawn a manager leave it off.
    pub fn enable_cleanup(&self) {
        self.inner.cleanup.store(true, Ordering::SeqCst);
        let manager = self.clone();
        tokio::spawn(async move {
            // Serialized with installs: a freshly unpacked version is not
            // `current` until activation, and must not be swept before then.
            let _operation = manager.inner.operation.lock().await;
            let paths = manager.inner.paths.clone();
            let _ = crate::util::off_runtime(move || prune_runtime_dir(&paths)).await;
        });
    }

    pub async fn shutdown(&self) {
        let _ = self.inner.shutdown_tx.send(true);
        let task = lock(&self.inner.task).take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    async fn check_loop(&self, mut shutdown: watch::Receiver<bool>) {
        tokio::select! {
            _ = shutdown.wait_for(|stop| *stop) => {}
            _ = async {
                tokio::time::sleep(INITIAL_CHECK_DELAY).await;
                loop {
                    let ok = self.check_updates().await;
                    let soon = !ok || lacks_claude_driver(&self.inner.paths);
                    tokio::time::sleep(if soon { CHECK_RETRY } else { CHECK_INTERVAL }).await;
                }
            } => {}
        }
    }

    pub async fn check_updates(&self) -> bool {
        let operation = self.inner.operation.lock().await;
        match self.fetch_manifest().await {
            Ok(manifest) => {
                let installed = read_installed(&self.inner.paths);
                let should_apply = installed.as_ref().is_some_and(|current| {
                    cypher_update::version_newer(&manifest.version, &current.version)
                });
                self.inner.updates_tx.send_replace(update_status(
                    installed.as_ref(),
                    Some(&manifest),
                    None,
                    false,
                ));
                drop(operation);
                if should_apply {
                    self.install_latest().await.is_ok()
                } else {
                    true
                }
            }
            Err(err) => {
                self.inner
                    .updates_tx
                    .send_modify(|status| status.error = Some(err.clone()));
                false
            }
        }
    }

    /// Install the newest compatible runtime (on first-run or from the
    /// background update loop). Download and extraction occur in staging;
    /// `current` changes only after checksum verification and a successful
    /// `pi --version` probe.
    pub async fn install_latest(&self) -> Result<PiRuntimeStatus, String> {
        let _operation = self.inner.operation.lock().await;
        if cypher_env::var("PI_RUNTIME_DIR").is_some() {
            return Err("CYPHER_PI_RUNTIME_DIR is set; this runtime is managed externally.".into());
        }
        self.inner.runtime_tx.send_modify(|status| {
            status.installing = true;
            status.downloaded_bytes = 0;
            status.total_bytes = None;
            status.error = None;
        });
        self.inner
            .updates_tx
            .send_modify(|status| status.applying = true);

        let result = tokio::time::timeout(DOWNLOAD_TIMEOUT, self.install_inner())
            .await
            .map_err(|_| "Pi Runtime download timed out.".to_string())
            .and_then(|result| result);
        match result {
            Ok(installed) => {
                let status = PiRuntimeStatus {
                    installed: true,
                    version: Some(installed.version.clone()),
                    installing: false,
                    downloaded_bytes: 0,
                    total_bytes: None,
                    error: None,
                };
                self.inner.runtime_tx.send_replace(status.clone());
                self.inner.updates_tx.send_replace(update_status(
                    Some(&installed),
                    None,
                    None,
                    false,
                ));
                Ok(status)
            }
            Err(err) => {
                self.inner.runtime_tx.send_modify(|status| {
                    status.installing = false;
                    status.error = Some(err.clone());
                });
                self.inner.updates_tx.send_modify(|status| {
                    status.applying = false;
                    status.error = Some(err.clone());
                });
                Err(err)
            }
        }
    }

    async fn install_inner(&self) -> Result<InstalledRuntime, String> {
        let manifest = self.fetch_manifest().await?;
        if let Some(minimum) = manifest.minimum_cypher_version.as_deref()
            && cypher_update::version_newer(minimum, env!("CARGO_PKG_VERSION"))
        {
            return Err(format!(
                "Pi Runtime {} requires Cypher {minimum} or newer.",
                manifest.version
            ));
        }
        if sanitize_version(&manifest.version) != manifest.version
            || manifest.version == "."
            || manifest.version == ".."
        {
            return Err("Pi Runtime manifest contains an unsafe version.".into());
        }
        let platform = platform_key();
        let file = manifest
            .files
            .get(&platform)
            .ok_or_else(|| format!("Pi Runtime {} has no {platform} build.", manifest.version))?;
        if file.sha256.len() != 64 || !file.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("Pi Runtime manifest contains an invalid SHA-256.".into());
        }

        let versions = self.inner.paths.root.join("versions");
        std::fs::create_dir_all(&versions).map_err(|err| err.to_string())?;
        let destination = versions.join(&manifest.version);
        if validate_runtime_dir(&destination).is_err() {
            let stage = self.inner.paths.root.join(format!(
                ".stage-{}-{}",
                sanitize_version(&manifest.version),
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&stage);
            std::fs::create_dir_all(&stage).map_err(|err| err.to_string())?;
            let archive = stage.join("runtime.tar.gz");
            let install_result = async {
                self.download(&manifest, file, &archive).await?;
                // Hashing, `tar`, the `pi --version` probe and the directory
                // moves are all blocking: keep them off the runtime workers.
                let expected = manifest.clone();
                let sha256 = file.sha256.clone();
                let agent_dir = self.inner.paths.agent_dir.clone();
                let (archive, stage, destination) =
                    (archive.clone(), stage.clone(), destination.clone());
                crate::util::off_runtime(move || {
                    verify_sha256(&archive, &sha256)?;
                    validate_archive_paths(&archive)?;
                    let unpacked = stage.join("unpacked");
                    std::fs::create_dir_all(&unpacked).map_err(|err| err.to_string())?;
                    extract_archive(&archive, &unpacked)?;
                    validate_runtime_dir(&unpacked)?;
                    let installed = read_installed_dir(&unpacked)?;
                    if installed.version != expected.version
                        || installed.pi_version != expected.pi_version
                        || installed.plugins != expected.plugins
                    {
                        return Err("Pi Runtime metadata does not match its manifest.".into());
                    }
                    probe_runtime(&unpacked, &agent_dir)?;
                    // A process killed during an older install can leave a
                    // same-version directory behind with only part of the
                    // archive extracted. Do not let that tombstone block every
                    // future retry: the staged directory has already passed all
                    // validation, so replace the invalid destination atomically
                    // under the install mutex.
                    if destination.exists() && validate_runtime_dir(&destination).is_err() {
                        std::fs::remove_dir_all(&destination).map_err(|err| {
                            format!("Could not remove incomplete Pi Runtime: {err}")
                        })?;
                    }
                    match std::fs::rename(&unpacked, &destination) {
                        Ok(()) => {}
                        Err(err) if destination.is_dir() => {
                            validate_runtime_dir(&destination)?;
                            tracing::debug!(error = %err, "Pi Runtime install lost an equivalent race");
                        }
                        Err(err) => return Err(err.to_string()),
                    }
                    Ok::<_, String>(())
                })
                .await?
            }
            .await;
            let stage_cleanup = stage.clone();
            let _ = crate::util::off_runtime(move || std::fs::remove_dir_all(stage_cleanup)).await;
            install_result?;
        }

        let paths = self.inner.paths.clone();
        let cleanup = self.inner.cleanup.load(Ordering::SeqCst);
        crate::util::off_runtime(move || {
            initialize_agent(&paths, &destination)?;
            // The outgoing bundle may still back live children, even when a
            // CLI activated it behind this engine's back.
            if let Some(previous) = active_version_dir(&paths) {
                mark_used(previous);
            }
            activate(&paths, &destination)?;
            mark_used(destination.clone());
            if cleanup {
                prune_runtime_dir(&paths);
            }
            if let Err(err) = prune_stale_managed_packages(&paths, &destination) {
                tracing::warn!(error = %err, "could not prune retired Pi runtime packages");
            }
            if let Err(err) = reconcile_bundled_packages(&paths, &destination) {
                tracing::warn!(error = %err, "could not enable new Pi runtime packages");
            }
            // After the prune: a retired pi-mcp-adapter no longer replaces
            // Pi's built-in MCP.
            if let Err(err) = crate::mcp::adopt_builtin(&paths) {
                tracing::warn!(error = %err, "could not move MCP servers to Pi's built-in MCP");
            }
            read_installed(&paths)
                .ok_or_else(|| "Pi Runtime activation completed without valid metadata.".into())
        })
        .await?
    }

    async fn fetch_manifest(&self) -> Result<PiRuntimeManifest, String> {
        fetch_manifest_from(&self.base_url()).await
    }

    fn base_url(&self) -> String {
        runtime_base_url(&self.inner.edge_url)
    }

    async fn download(
        &self,
        manifest: &PiRuntimeManifest,
        file: &PiRuntimeFile,
        destination: &Path,
    ) -> Result<(), String> {
        let fallback = format!(
            "cypher-pi-runtime-{}-{}.tar.gz",
            manifest.version,
            platform_key()
        );
        let url = match file.url.as_deref() {
            Some(url) if url.starts_with("https://") || url.starts_with("http://") => {
                url.to_string()
            }
            Some(url) => format!("{}/{}", self.base_url(), url.trim_start_matches('/')),
            None => format!("{}/{}", self.base_url(), fallback),
        };
        let response = reqwest::Client::new()
            .get(&url)
            .send()
            .await
            .map_err(|err| format!("Could not download Pi Runtime: {err}"))?
            .error_for_status()
            .map_err(|err| format!("Could not download Pi Runtime: {err}"))?;
        let total = response.content_length().or(Some(file.size));
        self.inner.runtime_tx.send_modify(|status| {
            status.total_bytes = total;
            status.downloaded_bytes = 0;
        });
        let mut output = tokio::fs::File::create(destination)
            .await
            .map_err(|err| err.to_string())?;
        let mut stream = response.bytes_stream();
        let mut downloaded = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| format!("Pi Runtime download failed: {err}"))?;
            output
                .write_all(&chunk)
                .await
                .map_err(|err| err.to_string())?;
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            self.inner.runtime_tx.send_modify(|status| {
                status.downloaded_bytes = downloaded;
                status.total_bytes = total;
            });
        }
        output.flush().await.map_err(|err| err.to_string())?;
        if file.size > 0 && downloaded != file.size {
            return Err(format!(
                "Pi Runtime download size mismatch: expected {}, received {downloaded}.",
                file.size
            ));
        }
        Ok(())
    }
}

fn platform_key() -> String {
    let (os, arch) = cypher_update::platform_key();
    format!("{os}-{arch}")
}

fn sanitize_version(version: &str) -> String {
    version
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn public_runtime_base_url(edge_url: &str) -> String {
    format!("{}/releases/runtimes/pi", edge_url.trim_end_matches('/'))
}

fn read_installed(paths: &PiRuntimePaths) -> Option<InstalledRuntime> {
    read_installed_dir(&paths.current).ok()
}

fn read_installed_dir(directory: &Path) -> Result<InstalledRuntime, String> {
    let bytes = std::fs::read(directory.join("runtime.json")).map_err(|err| err.to_string())?;
    serde_json::from_slice(&bytes).map_err(|err| err.to_string())
}

fn update_status(
    installed: Option<&InstalledRuntime>,
    latest: Option<&PiRuntimeManifest>,
    error: Option<String>,
    applying: bool,
) -> PiUpdateStatus {
    let newer = installed.zip(latest).is_some_and(|(installed, latest)| {
        cypher_update::version_newer(&latest.version, &installed.version)
    });
    let package_updates = if newer {
        let installed = installed.expect("newer requires installed");
        let latest = latest.expect("newer requires latest");
        latest
            .plugins
            .iter()
            .filter_map(|(name, version)| {
                let current = installed.plugins.get(name)?;
                (current != version).then(|| PiPackageUpdate {
                    name: name.clone(),
                    current_version: current.clone(),
                    latest_version: version.clone(),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    PiUpdateStatus {
        pi_installed: installed.is_some(),
        current_pi_version: installed.map(|runtime| runtime.pi_version.clone()),
        latest_pi_version: latest.map(|runtime| runtime.pi_version.clone()),
        pi_update_available: newer
            && installed
                .zip(latest)
                .is_some_and(|(installed, latest)| installed.pi_version != latest.pi_version),
        package_updates,
        applying,
        checked_at: latest.map(|_| chrono::Utc::now().timestamp_millis()),
        error,
    }
}

fn verify_sha256(path: &Path, expected: &str) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|err| err.to_string())?;
    let actual = format!("{:x}", Sha256::digest(bytes));
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(format!(
            "Pi Runtime checksum mismatch: expected {expected}, got {actual}."
        ))
    }
}

fn validate_archive_paths(archive: &Path) -> Result<(), String> {
    let output = std::process::Command::new("tar")
        .args(["-tzf"])
        .arg(archive)
        .output()
        .map_err(|err| format!("Could not inspect Pi Runtime archive: {err}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let path = Path::new(line.trim_end_matches('/'));
        if path.is_absolute()
            || path
                .components()
                .any(|component| matches!(component, Component::ParentDir | Component::RootDir))
        {
            return Err(format!("Unsafe path in Pi Runtime archive: {line}"));
        }
    }
    Ok(())
}

fn extract_archive(archive: &Path, destination: &Path) -> Result<(), String> {
    let output = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(destination)
        .arg("--strip-components=1")
        .output()
        .map_err(|err| format!("Could not extract Pi Runtime: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

fn validate_runtime_dir(directory: &Path) -> Result<(), String> {
    for relative in [
        "bin/node",
        "bin/pi",
        "pi/package.json",
        "npm/package.json",
        "extensions/cypher-provider-auth.ts",
        "provider-service.mjs",
        "runtime.json",
    ] {
        if !directory.join(relative).is_file() {
            return Err(format!(
                "Pi Runtime is missing {}.",
                directory.join(relative).display()
            ));
        }
    }
    Ok(())
}

fn probe_runtime(directory: &Path, agent_dir: &Path) -> Result<(), String> {
    let output = std::process::Command::new(directory.join("bin/pi"))
        .arg("--version")
        .env("PI_CODING_AGENT_DIR", agent_dir)
        .env("PI_PACKAGE_DIR", directory.join("pi"))
        .output()
        .map_err(|err| format!("Could not start the downloaded Pi Runtime: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "Downloaded Pi Runtime failed its self-check: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Cypher's own extensions, shipped under the runtime's `extensions/`. Each is
/// registered once the active runtime carries it.
const CYPHER_EXTENSIONS: &[&str] = &[
    "cypher-provider-auth.ts",
    "cypher-translation.ts",
    "cypher-fast-mode.ts",
    "cypher-codemode.ts",
    "cypher-permissions.ts",
    "cypher-file-references.ts",
    // Subagents on the shared Cypher tool (docs/design/runtimes.md §15.15), in
    // place of the pi-agent-squad package of Runtimes up to 1.5.2.6.
    "cypher-subagents.ts",
    // The goal tools of the engine's `/goal` (docs/design/commands.md §3.4),
    // in place of the pi-goal package of Runtimes up to 1.5.2.6.
    "cypher-goal.ts",
    // `ask_user`, one Cypher definition for both runtimes (docs/design/commands.md
    // §4), in place of the pi-ask-user package of Runtimes up to 1.5.2.6.
    "cypher-ask-user.ts",
];

fn initialize_agent(paths: &PiRuntimePaths, runtime: &Path) -> Result<(), String> {
    std::fs::create_dir_all(&paths.agent_dir).map_err(|err| err.to_string())?;
    let settings = paths.agent_dir.join("settings.json");
    let cypher_extensions = CYPHER_EXTENSIONS
        .iter()
        .filter(|name| runtime.join("extensions").join(name).is_file())
        .map(|name| {
            paths
                .current
                .join("extensions")
                .join(name)
                .display()
                .to_string()
        })
        .collect::<Vec<_>>();
    if !settings.exists() {
        let description = read_installed_dir(runtime)?;
        let packages = description
            .plugins
            .keys()
            .filter(|name| !crate::pi::packages::enabled_on_sign_in(name))
            .map(|name| {
                let source = paths
                    .current
                    .join("npm/node_modules")
                    .join(name)
                    .display()
                    .to_string();
                Value::String(source)
            })
            .collect::<Vec<_>>();
        let bytes = serde_json::to_vec_pretty(&serde_json::json!({
            "packages": packages,
            "extensions": cypher_extensions
        }))
        .map_err(|err| err.to_string())?;
        std::fs::write(&settings, bytes).map_err(|err| err.to_string())?;
    } else {
        let bytes = std::fs::read(&settings).map_err(|err| err.to_string())?;
        let mut root = serde_json::from_slice::<Value>(&bytes).map_err(|err| err.to_string())?;
        let object = root
            .as_object_mut()
            .ok_or_else(|| "Pi settings must be a JSON object.".to_string())?;
        let extensions = object
            .entry("extensions")
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| "Pi settings extensions must be an array.".to_string())?;
        let mut added = false;
        for extension in cypher_extensions {
            added |= register_extension(extensions, extension);
        }
        // Only a real addition earns a rewrite: this runs on every engine
        // start, and rewriting settings.json each time would churn a file the
        // user also edits.
        if added {
            let bytes = serde_json::to_vec_pretty(&root).map_err(|err| err.to_string())?;
            let temporary = settings.with_extension("json.tmp");
            std::fs::write(&temporary, bytes).map_err(|err| err.to_string())?;
            std::fs::rename(temporary, &settings).map_err(|err| err.to_string())?;
        }
    }
    let npm = paths.agent_dir.join("npm");
    if !npm.exists() {
        std::fs::create_dir_all(&npm).map_err(|err| err.to_string())?;
        std::fs::write(
            npm.join("package.json"),
            b"{\n  \"name\": \"cypher-user-pi-packages\",\n  \"private\": true\n}\n",
        )
        .map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// Add one Cypher-curated extension to `extensions` unless it is already
/// registered, reporting whether it was added. An absolute entry is compared
/// through `canonicalize` as well, so an alias of the same file — the runtime
/// directory reached through its `current` symlink — is never listed twice.
fn register_extension(extensions: &mut Vec<Value>, path: String) -> bool {
    let registered = extensions.iter().any(|entry| {
        entry.as_str().is_some_and(|source| {
            source == path
                || (Path::new(source).is_absolute()
                    && matches!(
                        (std::fs::canonicalize(source), std::fs::canonicalize(&path)),
                        (Ok(existing), Ok(expected)) if existing == expected
                    ))
        })
    });
    if !registered {
        extensions.push(Value::String(path));
    }
    !registered
}

/// Bundled plugin names this agent directory has already been offered.
/// Lives beside `settings.json`; a name recorded here is never re-added,
/// so a package the user removed afterwards stays removed.
fn offered_packages_path(paths: &PiRuntimePaths) -> PathBuf {
    paths.agent_dir.join("bundled-packages.json")
}

fn read_offered_packages(paths: &PiRuntimePaths) -> BTreeSet<String> {
    std::fs::read(offered_packages_path(paths))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value.get("offered").cloned())
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// Add every bundled package the active Runtime ships that this agent
/// directory has never been offered. Runs at engine boot and after each
/// Runtime activation, so a bundle activated by an older engine (which knew
/// nothing about the new package) is repaired on the next start instead of
/// staying silently disabled. A host without the record is treated as never
/// offered anything: each currently bundled package missing from
/// `settings.json` is enabled once.
fn reconcile_bundled_packages(paths: &PiRuntimePaths, runtime: &Path) -> Result<(), String> {
    let settings = paths.agent_dir.join("settings.json");
    if !settings.exists() {
        return Ok(());
    }
    let bundled = read_installed_dir(runtime)?;
    let mut offered = read_offered_packages(paths);
    let bytes = std::fs::read(&settings).map_err(|err| err.to_string())?;
    let mut root = serde_json::from_slice::<Value>(&bytes).map_err(|err| err.to_string())?;
    let packages = root
        .as_object_mut()
        .ok_or_else(|| "Pi settings must be a JSON object.".to_string())?
        .entry("packages")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| "Pi settings packages must be an array.".to_string())?;
    let configured: Vec<String> = packages
        .iter()
        .filter_map(|entry| match entry {
            Value::String(source) => Some(source.clone()),
            Value::Object(object) => object
                .get("source")
                .and_then(Value::as_str)
                .map(str::to_string),
            _ => None,
        })
        .collect();
    let mut changed = false;
    let mut offered_changed = false;
    for name in bundled.plugins.keys() {
        if crate::pi::packages::enabled_on_sign_in(name) {
            continue;
        }
        if !offered.insert(name.clone()) {
            continue;
        }
        offered_changed = true;
        let source = paths.current.join("npm/node_modules").join(name);
        if configured.iter().any(|existing| {
            Path::new(existing)
                .file_name()
                .is_some_and(|file| file == name.as_str())
                || existing.ends_with(&format!("/{name}"))
        }) {
            continue;
        }
        if !source.join("package.json").is_file() {
            continue;
        }
        packages.push(Value::String(source.display().to_string()));
        changed = true;
    }
    if changed {
        let bytes = serde_json::to_vec_pretty(&root).map_err(|err| err.to_string())?;
        let temporary = settings.with_extension("json.tmp");
        std::fs::write(&temporary, bytes).map_err(|err| err.to_string())?;
        std::fs::rename(temporary, settings).map_err(|err| err.to_string())?;
    }
    if offered_changed {
        let record = offered_packages_path(paths);
        let bytes = serde_json::to_vec_pretty(&serde_json::json!({ "offered": offered }))
            .map_err(|err| err.to_string())?;
        let temporary = record.with_extension("json.tmp");
        std::fs::write(&temporary, bytes).map_err(|err| err.to_string())?;
        std::fs::rename(temporary, record).map_err(|err| err.to_string())?;
    }
    Ok(())
}

fn prune_stale_managed_packages(paths: &PiRuntimePaths, runtime: &Path) -> Result<(), String> {
    let settings = paths.agent_dir.join("settings.json");
    let bytes = std::fs::read(&settings).map_err(|err| err.to_string())?;
    let mut root = serde_json::from_slice::<Value>(&bytes).map_err(|err| err.to_string())?;
    let Some(packages) = root.get_mut("packages").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    // A runtime release may retire a curated package. Remove only stale
    // Cypher-managed local paths; user npm/git/local packages are untouched.
    let managed = paths.current.join("npm/node_modules");
    let next_packages = runtime.join("npm/node_modules");
    let before = packages.len();
    packages.retain(|entry| {
        let source = match entry {
            Value::String(source) => Some(source.as_str()),
            Value::Object(object) => object.get("source").and_then(Value::as_str),
            _ => None,
        };
        !source.is_some_and(|source| {
            Path::new(source)
                .strip_prefix(&managed)
                .is_ok_and(|relative| !next_packages.join(relative).join("package.json").is_file())
        })
    });
    if packages.len() == before {
        return Ok(());
    }
    let bytes = serde_json::to_vec_pretty(&root).map_err(|err| err.to_string())?;
    let temporary = settings.with_extension("json.tmp");
    std::fs::write(&temporary, bytes).map_err(|err| err.to_string())?;
    std::fs::rename(temporary, settings).map_err(|err| err.to_string())
}

/// An installed Runtime this desktop cannot run Claude chats on: it predates
/// the Claude runtime's driver (1.5.2.6 and older). Since phase 4b nothing
/// else runs them (docs/design/runtimes.md §15.14), so the update check runs
/// every [`CHECK_RETRY`] instead of every [`CHECK_INTERVAL`] until one with
/// the driver installs (the 4b desktop must be published before that Runtime,
/// whose `minimumCypherVersion` excludes the bridge's desktops).
fn lacks_claude_driver(paths: &PiRuntimePaths) -> bool {
    paths.installed()
        && !paths
            .current
            .join(cypher_harness::claude::DRIVER_ENTRY[0])
            .join(cypher_harness::claude::DRIVER_ENTRY[1])
            .is_file()
}

/// True when a status transition means a different Runtime bundle is now
/// `current`. Progress ticks and errors keep the version and are ignored.
fn runtime_replaced(previous: Option<&str>, next: Option<&str>) -> bool {
    next.is_some() && next != previous
}

fn spawn_reload_on_install<F, Fut>(
    mut status: watch::Receiver<PiRuntimeStatus>,
    mut reload: F,
) -> tokio::task::JoinHandle<()>
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send,
{
    tokio::spawn(async move {
        let mut version = status.borrow_and_update().version.clone();
        while status.changed().await.is_ok() {
            let next = status.borrow_and_update().version.clone();
            if runtime_replaced(version.as_deref(), next.as_deref()) {
                reload().await;
            }
            version = next;
        }
    })
}

/// The versioned directory `current` points at, when this manager owns the
/// `versions/` layout (`CYPHER_PI_RUNTIME_DIR` means someone else does).
fn active_version_dir(paths: &PiRuntimePaths) -> Option<PathBuf> {
    if paths.current != paths.root.join("current") {
        return None;
    }
    let target = std::fs::read_link(&paths.current).ok()?;
    let name = target.file_name()?;
    let versions = target.parent()?;
    (versions.file_name()? == "versions").then(|| paths.root.join("versions").join(name))
}

/// Remove every runtime version except the active one and those this process
/// has used, plus `.stage-<version>-<pid>` directories whose installer died.
/// Without a readable `current` nothing is known to be safe, so nothing goes.
fn prune_runtime_dir(paths: &PiRuntimePaths) {
    let Some(active) = active_version_dir(paths) else {
        return;
    };
    let used = lock(&USED_VERSIONS).clone();
    if let Ok(entries) = std::fs::read_dir(paths.root.join("versions")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path == active || used.contains(&path) {
                continue;
            }
            remove_runtime_path(&path, "old Pi runtime");
        }
    }
    if let Ok(entries) = std::fs::read_dir(&paths.root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name
                .to_str()
                .and_then(|name| name.strip_prefix(".stage-"))
                .and_then(|rest| rest.rsplit_once('-'))
                .and_then(|(_, pid)| pid.parse::<i32>().ok())
            else {
                continue;
            };
            if !process_alive(pid) {
                remove_runtime_path(&entry.path(), "abandoned Pi runtime install");
            }
        }
    }
}

fn remove_runtime_path(path: &Path, what: &str) {
    let removed = if path.is_dir() && !path.is_symlink() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match removed {
        Ok(()) => tracing::info!(path = %path.display(), "removed {what}"),
        Err(err) => tracing::warn!(path = %path.display(), error = %err, "could not remove {what}"),
    }
}

pub(crate) fn process_alive(pid: i32) -> bool {
    // Zero and negative pids address process groups, never one installer.
    if pid <= 0 {
        return false;
    }
    #[cfg(unix)]
    {
        // Signal 0 only probes; EPERM means the process exists as another user.
        // SAFETY: `kill` with signal 0 has no side effects.
        let probed = unsafe { libc::kill(pid, 0) };
        probed == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn activate(paths: &PiRuntimePaths, destination: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let temporary = paths.root.join(format!(".current-{}", std::process::id()));
        let _ = std::fs::remove_file(&temporary);
        std::os::unix::fs::symlink(destination, &temporary).map_err(|err| err.to_string())?;
        std::fs::rename(&temporary, &paths.current).map_err(|err| err.to_string())
    }
    #[cfg(not(unix))]
    {
        let _ = (paths, destination);
        Err("Pi Runtime activation is currently supported on Unix only.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_replaced_ignores_progress_and_errors() {
        assert!(!runtime_replaced(None, None));
        assert!(!runtime_replaced(Some("0.85.1.3"), Some("0.85.1.3")));
        assert!(!runtime_replaced(Some("0.85.1.3"), None));
        assert!(runtime_replaced(None, Some("0.85.1.5")));
        assert!(runtime_replaced(Some("0.85.1.3"), Some("0.85.1.5")));
    }

    #[tokio::test]
    async fn background_install_triggers_exactly_one_reload_per_activation() {
        let status = |version: Option<&str>, installing: bool| PiRuntimeStatus {
            installed: version.is_some(),
            version: version.map(str::to_string),
            installing,
            downloaded_bytes: if installing { 1024 } else { 0 },
            total_bytes: None,
            error: None,
        };
        let (tx, rx) = watch::channel(status(Some("0.85.1.3"), false));
        let reloads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = reloads.clone();
        let task = spawn_reload_on_install(rx, move || {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let settle = || async {
            for _ in 0..50 {
                tokio::task::yield_now().await;
            }
        };
        // Download progress and a failed attempt keep the old version.
        tx.send_replace(status(Some("0.85.1.3"), true));
        tx.send_modify(|s| s.error = Some("network".into()));
        settle().await;
        assert_eq!(reloads.load(std::sync::atomic::Ordering::SeqCst), 0);
        // Activation of a new bundle reloads once.
        tx.send_replace(status(Some("0.85.1.5"), false));
        settle().await;
        assert_eq!(reloads.load(std::sync::atomic::Ordering::SeqCst), 1);
        // A later status refresh of the same version is not a reload.
        tx.send_replace(status(Some("0.85.1.5"), false));
        settle().await;
        assert_eq!(reloads.load(std::sync::atomic::Ordering::SeqCst), 1);
        drop(tx);
        task.await.unwrap();
    }

    #[test]
    fn cleanup_keeps_only_the_active_and_used_runtimes() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PiRuntimePaths::for_data_dir(temp.path());
        let versions = paths.root.join("versions");
        for version in ["1", "2", "3", "4"] {
            std::fs::create_dir_all(versions.join(version).join("bin")).unwrap();
        }
        let left = || {
            let mut names: Vec<_> = std::fs::read_dir(&versions)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        // Before anything is active, nothing is known to be unused.
        prune_runtime_dir(&paths);
        assert_eq!(left(), ["1", "2", "3", "4"]);

        activate(&paths, &versions.join("4")).unwrap();
        mark_used(versions.join("2"));
        let abandoned = paths.root.join(".stage-5-2147483647");
        let installing = paths.root.join(format!(".stage-5-{}", std::process::id()));
        std::fs::create_dir_all(&abandoned).unwrap();
        std::fs::create_dir_all(&installing).unwrap();
        prune_runtime_dir(&paths);
        assert_eq!(
            left(),
            ["2", "4"],
            "only the active bundle and one a child may run from"
        );
        assert!(!abandoned.exists(), "a dead installer's stage is swept");
        assert!(
            installing.exists(),
            "a live installer's stage is left alone"
        );
        assert!(paths.current.join("bin").is_dir());
    }

    #[test]
    fn runtime_downloads_use_the_public_release_route() {
        for edge in [
            "https://edge.letscypher.app",
            "https://edge.letscypher.app/",
        ] {
            let base = public_runtime_base_url(edge);
            assert_eq!(
                format!("{base}/manifest.json"),
                "https://edge.letscypher.app/releases/runtimes/pi/manifest.json"
            );
            assert_eq!(
                format!("{base}/cypher-pi-runtime-0.85.1.1-macos-arm64.tar.gz"),
                "https://edge.letscypher.app/releases/runtimes/pi/cypher-pi-runtime-0.85.1.1-macos-arm64.tar.gz"
            );
        }
    }

    #[test]
    fn runtime_paths_are_device_scoped() {
        let paths = PiRuntimePaths::for_data_dir(Path::new("/tmp/cypher-test"));
        assert_eq!(
            paths.agent_dir,
            Path::new("/tmp/cypher-test/pi-runtime/agent")
        );
        assert!(paths.executable.ends_with("current/bin/pi"));
    }

    #[test]
    fn update_status_compares_whole_runtime() {
        let installed = InstalledRuntime {
            version: "1".into(),
            pi_version: "0.84.0".into(),
            plugins: BTreeMap::from([("plugin".into(), "1.0.0".into())]),
        };
        let latest = PiRuntimeManifest {
            version: "2".into(),
            pi_version: "0.85.0".into(),
            plugins: BTreeMap::from([("plugin".into(), "1.1.0".into())]),
            files: BTreeMap::new(),
            minimum_cypher_version: None,
        };
        let status = update_status(Some(&installed), Some(&latest), None, false);
        assert!(status.update_available());
        assert!(status.pi_update_available);
        assert_eq!(status.package_updates.len(), 1);
    }

    #[test]
    fn archive_paths_reject_parent_components() {
        let unsafe_path = Path::new("runtime/../../escape");
        assert!(
            unsafe_path
                .components()
                .any(|component| component == Component::ParentDir)
        );
    }

    #[test]
    fn agent_initialization_uses_bundled_paths_but_keeps_user_npm_mutable() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PiRuntimePaths::for_data_dir(temp.path());
        std::fs::create_dir_all(paths.current.join("extensions")).unwrap();
        std::fs::write(
            paths.current.join("extensions/cypher-provider-auth.ts"),
            "export default () => {};",
        )
        .unwrap();
        let package = paths.current.join("npm/node_modules/pi-web-search");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"pi-web-search","version":"1.4.0"}"#,
        )
        .unwrap();
        std::fs::write(
            paths.current.join("runtime.json"),
            serde_json::to_vec(&InstalledRuntime {
                version: "1".into(),
                pi_version: "0.85.0".into(),
                plugins: BTreeMap::from([("pi-web-search".into(), "1.4.0".into())]),
            })
            .unwrap(),
        )
        .unwrap();

        initialize_agent(&paths, &paths.current).unwrap();

        let settings: Value =
            serde_json::from_slice(&std::fs::read(paths.agent_dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            settings["packages"][0].as_str(),
            Some(package.to_str().unwrap())
        );
        let user_npm = paths.agent_dir.join("npm");
        assert!(user_npm.is_dir());
        assert!(!user_npm.is_symlink());
        assert!(user_npm.join("package.json").is_file());
        let before = std::fs::read(paths.agent_dir.join("settings.json")).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(temp.path(), &alias).unwrap();
        let alias_paths = PiRuntimePaths::for_data_dir(&alias);
        initialize_agent(&alias_paths, &alias_paths.current).unwrap();
        assert_eq!(
            std::fs::read(paths.agent_dir.join("settings.json")).unwrap(),
            before,
            "data-directory aliases must not duplicate provider extensions or rewrite settings"
        );
    }

    #[test]
    fn bundled_packages_are_offered_once_at_boot_and_after_install() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PiRuntimePaths::for_data_dir(temp.path());
        let search = paths.current.join("npm/node_modules/pi-web-search");
        let bridge = paths.current.join("npm/node_modules/pi-example-provider");
        std::fs::create_dir_all(&search).unwrap();
        std::fs::create_dir_all(&bridge).unwrap();
        std::fs::write(search.join("package.json"), r#"{"name":"pi-web-search"}"#).unwrap();
        std::fs::write(
            bridge.join("package.json"),
            r#"{"name":"pi-example-provider"}"#,
        )
        .unwrap();
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        // The bundle was activated by an engine that did not know about the
        // bridge: settings.json lists only the older package and no record
        // of offered packages exists.
        std::fs::write(
            paths.agent_dir.join("settings.json"),
            serde_json::to_vec(&serde_json::json!({
                "packages": [search.display().to_string()]
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            paths.current.join("runtime.json"),
            serde_json::to_vec(&InstalledRuntime {
                version: "2".into(),
                pi_version: "0.85.1".into(),
                plugins: BTreeMap::from([
                    ("pi-web-search".into(), "1.4.0".into()),
                    ("pi-example-provider".into(), "0.7.0".into()),
                ]),
            })
            .unwrap(),
        )
        .unwrap();

        let packages = |paths: &PiRuntimePaths| -> Vec<Value> {
            let settings: Value = serde_json::from_slice(
                &std::fs::read(paths.agent_dir.join("settings.json")).unwrap(),
            )
            .unwrap();
            settings["packages"].as_array().unwrap().clone()
        };

        // Boot-time repair enables the never-offered bridge.
        reconcile_bundled_packages(&paths, &paths.current).unwrap();
        let listed = packages(&paths);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1].as_str(), Some(bridge.to_str().unwrap()));
        assert_eq!(
            read_offered_packages(&paths),
            BTreeSet::from([
                "pi-web-search".to_string(),
                "pi-example-provider".to_string()
            ])
        );

        // The user removes the bridge afterwards: later boots respect that.
        std::fs::write(
            paths.agent_dir.join("settings.json"),
            serde_json::to_vec(&serde_json::json!({
                "packages": [search.display().to_string()]
            }))
            .unwrap(),
        )
        .unwrap();
        reconcile_bundled_packages(&paths, &paths.current).unwrap();
        assert_eq!(packages(&paths).len(), 1);

        // A newer bundle with one more package offers only that package.
        let codex = paths.current.join("npm/node_modules/pi-codex-tools");
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(codex.join("package.json"), r#"{"name":"pi-codex-tools"}"#).unwrap();
        std::fs::write(
            paths.current.join("runtime.json"),
            serde_json::to_vec(&InstalledRuntime {
                version: "3".into(),
                pi_version: "0.85.2".into(),
                plugins: BTreeMap::from([
                    ("pi-web-search".into(), "1.4.0".into()),
                    ("pi-example-provider".into(), "0.7.0".into()),
                    ("pi-codex-tools".into(), "0.4.1".into()),
                ]),
            })
            .unwrap(),
        )
        .unwrap();
        reconcile_bundled_packages(&paths, &paths.current).unwrap();
        let listed = packages(&paths);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1].as_str(), Some(codex.to_str().unwrap()));

        // Devin's package waits for a Devin sign-in instead.
        let devin = paths.current.join("npm/node_modules/@buyong/pi-devin");
        std::fs::create_dir_all(&devin).unwrap();
        std::fs::write(devin.join("package.json"), r#"{"name":"@buyong/pi-devin"}"#).unwrap();
        std::fs::write(
            paths.current.join("runtime.json"),
            serde_json::to_vec(&InstalledRuntime {
                version: "4".into(),
                pi_version: "0.85.2".into(),
                plugins: BTreeMap::from([
                    ("pi-web-search".into(), "1.4.0".into()),
                    ("pi-example-provider".into(), "0.7.0".into()),
                    ("pi-codex-tools".into(), "0.4.1".into()),
                    ("@buyong/pi-devin".into(), "0.1.16".into()),
                ]),
            })
            .unwrap(),
        )
        .unwrap();
        reconcile_bundled_packages(&paths, &paths.current).unwrap();
        assert_eq!(packages(&paths).len(), 2);
        assert!(!read_offered_packages(&paths).contains("@buyong/pi-devin"));
    }

    #[test]
    fn a_retired_package_gives_way_to_the_cypher_extension_replacing_it() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PiRuntimePaths::for_data_dir(temp.path());
        let managed = paths.current.join("npm/node_modules");
        for name in ["gpt-fast-pi", "pi-web-search"] {
            std::fs::create_dir_all(managed.join(name)).unwrap();
            std::fs::write(managed.join(name).join("package.json"), "{}").unwrap();
        }
        // The next runtime drops gpt-fast-pi and carries cypher-fast-mode.ts.
        let next = temp.path().join("next-runtime");
        std::fs::create_dir_all(next.join("npm/node_modules/pi-web-search")).unwrap();
        std::fs::write(
            next.join("npm/node_modules/pi-web-search/package.json"),
            "{}",
        )
        .unwrap();
        std::fs::create_dir_all(next.join("extensions")).unwrap();
        for name in ["cypher-provider-auth.ts", "cypher-fast-mode.ts"] {
            std::fs::write(
                next.join("extensions").join(name),
                "export default () => {};",
            )
            .unwrap();
        }
        let provider_auth = paths.current.join("extensions/cypher-provider-auth.ts");
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        std::fs::write(
            paths.agent_dir.join("settings.json"),
            serde_json::to_vec(&serde_json::json!({
                "packages": [
                    managed.join("gpt-fast-pi").display().to_string(),
                    managed.join("pi-web-search").display().to_string(),
                    "npm:some-user-package",
                ],
                "extensions": [provider_auth.display().to_string()],
            }))
            .unwrap(),
        )
        .unwrap();

        prune_stale_managed_packages(&paths, &next).unwrap();
        initialize_agent(&paths, &next).unwrap();

        let settings: Value =
            serde_json::from_slice(&std::fs::read(paths.agent_dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            settings["packages"],
            serde_json::json!([
                managed.join("pi-web-search").display().to_string(),
                "npm:some-user-package",
            ])
        );
        assert_eq!(
            settings["extensions"],
            serde_json::json!([
                provider_auth.display().to_string(),
                paths
                    .current
                    .join("extensions/cypher-fast-mode.ts")
                    .display()
                    .to_string(),
            ])
        );
    }

    /// D5 (docs/design/runtimes.md §15.15): a Runtime that carries
    /// `cypher-subagents.ts` instead of pi-agent-squad, activating over one
    /// with the squad, drops the squad from `settings.json` and registers the
    /// extension, so a Pi process never loads both (they register the same
    /// tools and commands).
    #[test]
    fn the_squad_gives_way_to_the_subagents_extension() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PiRuntimePaths::for_data_dir(temp.path());
        let managed = paths.current.join("npm/node_modules");
        for name in ["pi-agent-squad", "pi-ask-user"] {
            std::fs::create_dir_all(managed.join(name)).unwrap();
            std::fs::write(managed.join(name).join("package.json"), "{}").unwrap();
        }
        let next = temp.path().join("next-runtime");
        std::fs::create_dir_all(next.join("npm/node_modules/pi-ask-user")).unwrap();
        std::fs::write(next.join("npm/node_modules/pi-ask-user/package.json"), "{}").unwrap();
        std::fs::create_dir_all(next.join("extensions")).unwrap();
        std::fs::write(
            next.join("extensions/cypher-subagents.ts"),
            "export default () => {};",
        )
        .unwrap();
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        let packages =
            ["pi-agent-squad", "pi-ask-user"].map(|name| managed.join(name).display().to_string());
        std::fs::write(
            paths.agent_dir.join("settings.json"),
            serde_json::to_vec(&serde_json::json!({
                "packages": packages,
                "extensions": [],
            }))
            .unwrap(),
        )
        .unwrap();

        prune_stale_managed_packages(&paths, &next).unwrap();
        initialize_agent(&paths, &next).unwrap();

        let settings: Value =
            serde_json::from_slice(&std::fs::read(paths.agent_dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            settings["packages"],
            serde_json::json!([managed.join("pi-ask-user").display().to_string()])
        );
        assert_eq!(
            settings["extensions"],
            serde_json::json!([paths
                .current
                .join("extensions/cypher-subagents.ts")
                .display()
                .to_string()])
        );
    }

    /// `/goal` in the engine (docs/design/commands.md §3.9): a Runtime that
    /// carries `cypher-goal.ts` instead of pi-goal, activating over one with
    /// pi-goal, drops pi-goal from `settings.json` and registers the
    /// extension, so no Pi process has two sets of goal tools.
    #[test]
    fn pi_goal_gives_way_to_the_goal_extension() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PiRuntimePaths::for_data_dir(temp.path());
        let managed = paths.current.join("npm/node_modules/@narumitw/pi-goal");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(managed.join("package.json"), "{}").unwrap();
        let next = temp.path().join("next-runtime");
        std::fs::create_dir_all(next.join("extensions")).unwrap();
        std::fs::write(
            next.join("extensions/cypher-goal.ts"),
            "export default () => {};",
        )
        .unwrap();
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        std::fs::write(
            paths.agent_dir.join("settings.json"),
            serde_json::to_vec(&serde_json::json!({
                "packages": [managed.display().to_string(), "npm:someone-else"],
                "extensions": [],
            }))
            .unwrap(),
        )
        .unwrap();

        prune_stale_managed_packages(&paths, &next).unwrap();
        initialize_agent(&paths, &next).unwrap();

        let settings: Value =
            serde_json::from_slice(&std::fs::read(paths.agent_dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            settings["packages"],
            serde_json::json!(["npm:someone-else"])
        );
        assert_eq!(
            settings["extensions"],
            serde_json::json!([paths
                .current
                .join("extensions/cypher-goal.ts")
                .display()
                .to_string()])
        );
    }

    /// `ask_user` as one Cypher tool (docs/design/commands.md §4): a Runtime
    /// that carries `cypher-ask-user.ts` instead of pi-ask-user, activating
    /// over one with pi-ask-user, drops the package from `settings.json` and
    /// registers the extension, so no Pi process has two `ask_user` tools.
    #[test]
    fn pi_ask_user_gives_way_to_the_ask_user_extension() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PiRuntimePaths::for_data_dir(temp.path());
        let managed = paths.current.join("npm/node_modules/pi-ask-user");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(managed.join("package.json"), "{}").unwrap();
        let next = temp.path().join("next-runtime");
        std::fs::create_dir_all(next.join("extensions")).unwrap();
        std::fs::write(
            next.join("extensions/cypher-ask-user.ts"),
            "export default () => {};",
        )
        .unwrap();
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        std::fs::write(
            paths.agent_dir.join("settings.json"),
            serde_json::to_vec(&serde_json::json!({
                "packages": [managed.display().to_string(), "npm:someone-else"],
                "extensions": [],
            }))
            .unwrap(),
        )
        .unwrap();

        prune_stale_managed_packages(&paths, &next).unwrap();
        initialize_agent(&paths, &next).unwrap();

        let settings: Value =
            serde_json::from_slice(&std::fs::read(paths.agent_dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            settings["packages"],
            serde_json::json!(["npm:someone-else"])
        );
        assert_eq!(
            settings["extensions"],
            serde_json::json!([paths
                .current
                .join("extensions/cypher-ask-user.ts")
                .display()
                .to_string()])
        );
    }

    /// Phase 4b (docs/design/runtimes.md §15.14): a Runtime without
    /// pi-claude-bridge and pi-web-search-claude-bridge activating over one
    /// that had them drops both from `settings.json` (the retired-package
    /// rule), so no Pi process loads a bridge left on disk.
    #[test]
    fn the_bridge_packages_leave_settings_when_a_runtime_without_them_activates() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PiRuntimePaths::for_data_dir(temp.path());
        let managed = paths.current.join("npm/node_modules");
        let names = [
            "pi-claude-bridge",
            "pi-web-search-claude-bridge",
            "pi-web-search",
        ];
        for name in names {
            std::fs::create_dir_all(managed.join(name)).unwrap();
            std::fs::write(managed.join(name).join("package.json"), "{}").unwrap();
        }
        let next = temp.path().join("next-runtime");
        std::fs::create_dir_all(next.join("npm/node_modules/pi-web-search")).unwrap();
        std::fs::write(
            next.join("npm/node_modules/pi-web-search/package.json"),
            "{}",
        )
        .unwrap();
        std::fs::create_dir_all(&paths.agent_dir).unwrap();
        std::fs::write(
            paths.agent_dir.join("settings.json"),
            serde_json::to_vec(&serde_json::json!({
                "packages": names.map(|name| managed.join(name).display().to_string()),
            }))
            .unwrap(),
        )
        .unwrap();
        prune_stale_managed_packages(&paths, &next).unwrap();
        let settings: Value =
            serde_json::from_slice(&std::fs::read(paths.agent_dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(
            settings["packages"],
            serde_json::json!([managed.join("pi-web-search").display().to_string()])
        );
    }

    /// A Runtime without the Claude runtime's driver is checked for its
    /// update every 30 minutes, one with it at the usual 6 hours.
    #[test]
    fn a_runtime_without_the_claude_driver_is_checked_for_its_update_sooner() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PiRuntimePaths::for_data_dir(temp.path());
        assert!(!lacks_claude_driver(&paths), "nothing installed yet");
        for file in [
            paths.executable.clone(),
            paths.package_dir.join("package.json"),
            paths.current.join("runtime.json"),
        ] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "{}").unwrap();
        }
        assert!(paths.installed());
        assert!(lacks_claude_driver(&paths), "1.5.2.6 and older");
        std::fs::create_dir_all(paths.current.join("claude-driver")).unwrap();
        std::fs::write(paths.current.join("claude-driver/main.mjs"), "").unwrap();
        assert!(!lacks_claude_driver(&paths));
    }
}
