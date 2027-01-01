//! macOS app-bundle installs — the desktop path.

use super::*;

/// Download + unpack the app tarball into `{data_dir}/updates/<ver>/Cypher.app`
/// (idempotent). Returns the staged bundle path.
pub async fn stage_mac_app(
    edge_url: &str,
    manifest: &Manifest,
    data_dir: &Path,
) -> anyhow::Result<PathBuf> {
    let version = &manifest.version;
    validate_version(version)?;
    let dir = data_dir.join("updates").join(version);
    let staged = dir.join("Cypher.app");
    if staged.join("Contents/MacOS/cypher").exists() {
        return Ok(staged);
    }
    {
        let dir = dir.clone();
        off_runtime(move || {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))
        })
        .await?;
    }
    let file = manifest.mac_app_file();
    let tarball = dir.join(&file);
    download_release_file(edge_url, manifest, &file, &tarball).await?;
    // Extracting the whole app bundle takes seconds: blocking pool, not a worker.
    let staged = off_runtime(move || {
        run(
            "tar",
            &[
                "-xzf",
                &tarball.to_string_lossy(),
                "-C",
                &dir.to_string_lossy(),
            ],
        )?;
        std::fs::remove_file(&tarball).ok();
        let binary = staged.join("Contents/MacOS/cypher");
        if !binary.exists() {
            bail!("app tarball {file} did not contain Cypher.app");
        }
        Ok(staged)
    })
    .await?;
    // A newer bundle supersedes any older one still waiting to be applied.
    let (data_dir, version) = (data_dir.to_path_buf(), version.clone());
    off_runtime(move || {
        prune_staged_updates(&data_dir, |staged| version_newer(&version, staged));
        Ok(())
    })
    .await?;
    Ok(staged)
}

/// Delete the staged app bundles under `{data_dir}/updates` that `stale`
/// selects by version. Entries not named like a release are left alone.
pub(super) fn prune_staged_updates(data_dir: &Path, stale: impl Fn(&str) -> bool) {
    let Ok(entries) = std::fs::read_dir(data_dir.join("updates")) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(version) = name.to_str() else {
            continue;
        };
        if validate_version(version).is_err() || !stale(version) {
            continue;
        }
        let path = entry.path();
        #[cfg(target_os = "macos")]
        {
            let staged_app = path.join("Cypher.app");
            if staged_app.join("Contents/Info.plist").is_file() {
                unregister_bundle_with_launch_services(&staged_app);
            }
        }
        let removed = if path.is_dir() && !path.is_symlink() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match removed {
            Ok(()) => tracing::info!(%version, "removed staged app update"),
            Err(err) => {
                tracing::warn!(%version, error = %err, "could not remove staged app update")
            }
        }
    }
}

/// Canonical bundle identifier of the packaged production macOS app.
/// Icon-cache daemon restarts are gated on this bundle id so dev/preview
/// bundles and test fixtures never bounce the user's Dock or NotificationCenter.
#[cfg(any(target_os = "macos", test))]
pub(crate) const PRODUCTION_MAC_BUNDLE_ID: &str = "ai.mvp-lab.cypher";

/// State file inside `{data_dir}` storing the SHA-256 icon fingerprint that
/// macOS icon/notification caches have already been refreshed for.
pub(crate) const MAC_ICON_FINGERPRINT_FILE: &str = "macos-icon-fingerprint";

/// Minimum age of prior data-dir state (such as `device-id`) before treating an
/// installation without a recorded icon fingerprint as an existing pre-migration
/// install rather than a brand-new first boot.
#[cfg(any(target_os = "macos", test))]
pub(crate) const PRIOR_INSTALL_AGE_THRESHOLD: std::time::Duration =
    std::time::Duration::from_secs(30);

#[cfg(target_os = "macos")]
pub(crate) const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

#[cfg(target_os = "macos")]
const KILLALL: &str = "/usr/bin/killall";

/// Per-user macOS services that hold in-memory app icon caches independently of
/// LaunchServices:
/// 1. `iconservicesagent` — per-user IconServices cache agent (on-demand).
/// 2. `usernoted` — user notification daemon (`AppCache` / `_cachedBundle`).
/// 3. `NotificationCenter` — notification banner & drawer UI (`ISIcon` cache).
/// 4. `Dock` — pinned/running Dock tile icon textures.
///
/// All four run under the logged-in user's UID and are respawned automatically
/// by `launchd` when signaled.
#[cfg(target_os = "macos")]
pub(crate) const MAC_ICON_CACHE_PROCESSES: &[&str] = &[
    "iconservicesagent",
    "usernoted",
    "NotificationCenter",
    "Dock",
];

fn read_info_plist_xml(bundle: &Path) -> Option<String> {
    let plist_path = bundle.join("Contents").join("Info.plist");
    let bytes = std::fs::read(&plist_path).ok()?;
    if bytes.starts_with(b"bplist") {
        #[cfg(target_os = "macos")]
        {
            let output = std::process::Command::new("/usr/bin/plutil")
                .args(["-convert", "xml1", "-o", "-"])
                .arg(&plist_path)
                .output()
                .ok()?;
            if output.status.success() {
                return String::from_utf8(output.stdout).ok();
            }
        }
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Extract a top-level string value from an XML `Info.plist` without adding a
/// plist-parsing dependency.
pub(crate) fn plist_string_value(xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let mut rest = xml;
    while let Some(idx) = rest.find(&needle) {
        let after_key = rest[idx + needle.len()..].trim_start();
        if let Some(after_open) = after_key.strip_prefix("<string>")
            && let Some(end) = after_open.find("</string>")
        {
            let raw = &after_open[..end];
            return Some(
                raw.replace("&amp;", "&")
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"")
                    .replace("&apos;", "'"),
            );
        }
        rest = &rest[idx + needle.len()..];
    }
    None
}

/// True when `bundle` is the packaged production macOS app (`ai.mvp-lab.cypher`).
#[cfg(any(target_os = "macos", test))]
pub(crate) fn is_production_mac_bundle(bundle: &Path) -> bool {
    read_info_plist_xml(bundle)
        .and_then(|xml| plist_string_value(&xml, "CFBundleIdentifier"))
        .is_some_and(|id| id == PRODUCTION_MAC_BUNDLE_ID)
}

/// Collect `Assets.car` and all `*.icns` files inside `Contents/Resources`,
/// sorted deterministically by file name.
fn bundle_icon_resource_files(bundle: &Path) -> Vec<(String, PathBuf)> {
    let resources = bundle.join("Contents").join("Resources");
    let Ok(entries) = std::fs::read_dir(&resources) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        if name == "Assets.car" || name.ends_with(".icns") {
            files.push((name, path));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

/// Compute a stable SHA-256 fingerprint of a macOS bundle's icon definition:
/// `CFBundleIconName`, `CFBundleIconFile`, `Contents/Resources/Assets.car`, and
/// every `Contents/Resources/*.icns` file. Returns `None` when the bundle has
/// none of those icon declarations or assets.
pub(crate) fn bundle_icon_fingerprint(bundle: &Path) -> Option<String> {
    let plist_xml = read_info_plist_xml(bundle);
    let icon_name = plist_xml
        .as_deref()
        .and_then(|xml| plist_string_value(xml, "CFBundleIconName"));
    let icon_file = plist_xml
        .as_deref()
        .and_then(|xml| plist_string_value(xml, "CFBundleIconFile"));
    let resource_files = bundle_icon_resource_files(bundle);

    if icon_name.is_none() && icon_file.is_none() && resource_files.is_empty() {
        return None;
    }

    let mut hasher = Sha256::new();
    hasher.update(b"cypher-mac-icon-v1\0");
    hasher.update(b"CFBundleIconName=");
    if let Some(name) = &icon_name {
        hasher.update(name.as_bytes());
    }
    hasher.update(b"\0CFBundleIconFile=");
    if let Some(file) = &icon_file {
        hasher.update(file.as_bytes());
    }
    hasher.update(b"\0");

    let mut buf = [0u8; 64 * 1024];
    for (name, path) in resource_files {
        let Ok(mut file) = std::fs::File::open(&path) else {
            return None;
        };
        let Ok(meta) = file.metadata() else {
            return None;
        };
        hasher.update(b"resource=");
        hasher.update(name.as_bytes());
        hasher.update(b"\0len=");
        hasher.update(meta.len().to_string().as_bytes());
        hasher.update(b"\0");
        loop {
            match std::io::Read::read(&mut file, &mut buf) {
                Ok(0) => break,
                Ok(n) => hasher.update(&buf[..n]),
                Err(_) => return None,
            }
        }
        hasher.update(b"\0");
    }

    Some(format!("{:x}", hasher.finalize()))
}

pub(crate) fn read_recorded_mac_icon_fingerprint(data_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(data_dir.join(MAC_ICON_FINGERPRINT_FILE)).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn write_recorded_mac_icon_fingerprint(
    data_dir: &Path,
    fingerprint: &str,
) -> anyhow::Result<()> {
    let dest = data_dir.join(MAC_ICON_FINGERPRINT_FILE);
    let partial = tempfile::Builder::new()
        .prefix(".macos-icon-fingerprint-")
        .tempfile_in(data_dir)
        .with_context(|| {
            format!(
                "creating temp icon fingerprint file in {}",
                data_dir.display()
            )
        })?;
    std::fs::write(partial.path(), format!("{fingerprint}\n"))
        .context("writing macOS icon fingerprint")?;
    partial
        .persist(&dest)
        .with_context(|| format!("persisting {}", dest.display()))?;
    Ok(())
}

/// Detect whether `data_dir` belongs to a pre-existing installation (as opposed
/// to a brand-new install created during this very boot) so first-launch icon
/// cache self-healing refreshes upgraders from `<= 0.4.24` without bouncing
/// Dock/NotificationCenter for brand-new users.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn has_prior_installation_state(data_dir: &Path, now: std::time::SystemTime) -> bool {
    if data_dir.join("updates").exists() {
        return true;
    }
    for marker in ["device-id", "ui-settings.json"] {
        let path = data_dir.join(marker);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now
            .duration_since(modified)
            .ok()
            .is_some_and(|age| age >= PRIOR_INSTALL_AGE_THRESHOLD)
        {
            return true;
        }
    }
    false
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartupIconAction {
    /// Stored fingerprint already matches the running bundle.
    Noop,
    /// Brand-new install: record the current fingerprint without restarting
    /// macOS UI/notification daemons.
    RecordOnly,
    /// Existing install whose icon fingerprint changed (or pre-dates fingerprint
    /// tracking): refresh macOS caches and record the new fingerprint.
    RefreshAndRecord,
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn decide_startup_icon_action(
    current_fingerprint: &str,
    recorded_fingerprint: Option<&str>,
    has_prior_install: bool,
) -> StartupIconAction {
    match recorded_fingerprint {
        Some(recorded) if recorded == current_fingerprint => StartupIconAction::Noop,
        Some(_) => StartupIconAction::RefreshAndRecord,
        None if has_prior_install => StartupIconAction::RefreshAndRecord,
        None => StartupIconAction::RecordOnly,
    }
}

/// Bump the replaced bundle's modification timestamps (bundle root,
/// `Info.plist`, `Contents/Resources`, `Assets.car`, and `*.icns`) so Finder,
/// LaunchServices, and IconServices do not keep serving a cached icon or
/// metadata from the previous release (`ditto` preserves the tarball's
/// build-time mtime). Code signatures cover contents/xattrs, not mtime, so
/// `codesign --verify` remains valid.
pub(crate) fn touch_bundle_timestamps(bundle: &Path) -> anyhow::Result<()> {
    let mut paths: Vec<PathBuf> = vec![bundle.to_path_buf()];
    let info_plist = bundle.join("Contents").join("Info.plist");
    if info_plist.is_file() {
        paths.push(info_plist);
    }
    let resources = bundle.join("Contents").join("Resources");
    if resources.is_dir() {
        paths.push(resources);
    }
    for (_, asset_path) in bundle_icon_resource_files(bundle) {
        paths.push(asset_path);
    }
    let output = std::process::Command::new("touch")
        .arg("-c")
        .args(&paths)
        .output()
        .context("running touch")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("touch exited with {}: {}", output.status, stderr.trim());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn register_bundle_with_launch_services(bundle: &Path) -> anyhow::Result<()> {
    if !Path::new(LSREGISTER).is_file() {
        return Ok(());
    }
    let bundle_str = bundle.to_string_lossy();
    run(LSREGISTER, &["-f", &bundle_str])
}

#[cfg(target_os = "macos")]
fn unregister_bundle_with_launch_services(bundle: &Path) {
    if !Path::new(LSREGISTER).is_file() {
        return;
    }
    let bundle_str = bundle.to_string_lossy();
    if let Err(err) = run(LSREGISTER, &["-u", &bundle_str]) {
        tracing::debug!(
            bundle = %bundle.display(),
            error = %err,
            "could not unregister stale staged app bundle from LaunchServices"
        );
    }
}

#[cfg(target_os = "macos")]
fn should_restart_mac_icon_services(bundle: &Path) -> bool {
    is_production_mac_bundle(bundle) && cypher_env::var_os("DISABLE_MAC_ICON_REFRESH").is_none()
}

#[cfg(target_os = "macos")]
fn restart_mac_icon_cache_processes() {
    if !Path::new(KILLALL).is_file() {
        return;
    }
    for process in MAC_ICON_CACHE_PROCESSES {
        match std::process::Command::new(KILLALL).arg(process).output() {
            Ok(output) if output.status.success() => {
                tracing::info!(process, "restarted macOS icon cache process");
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                tracing::debug!(
                    process,
                    status = %output.status,
                    stderr = stderr.trim(),
                    "macOS icon cache process did not restart (likely not running)"
                );
            }
            Err(err) => {
                tracing::warn!(
                    process,
                    error = %err,
                    "could not signal macOS icon cache process"
                );
            }
        }
    }
}

/// Best-effort post-swap macOS metadata & icon-cache refresh:
/// - Always bumps bundle/plist/icon-resource mtimes and runs `lsregister -f`.
/// - Only when the bundle's icon fingerprint changed (and the bundle is the
///   production `ai.mvp-lab.cypher` app), restarts the per-user macOS services
///   that cache app icons in memory (`iconservicesagent`, `usernoted`,
///   `NotificationCenter`, `Dock`) and persists the refreshed fingerprint to
///   `data_dir` so startup reconciliation does not repeat the restart.
fn refresh_mac_bundle_registration(
    bundle: &Path,
    icon_changed: bool,
    new_fingerprint: Option<&str>,
    data_dir: Option<&Path>,
) {
    if let Err(err) = touch_bundle_timestamps(bundle) {
        tracing::warn!(
            bundle = %bundle.display(),
            error = %err,
            "could not update replaced app bundle timestamps"
        );
    }
    #[cfg(target_os = "macos")]
    if let Err(err) = register_bundle_with_launch_services(bundle) {
        tracing::warn!(
            bundle = %bundle.display(),
            error = %err,
            "could not re-register replaced app bundle with LaunchServices"
        );
    }
    #[cfg(target_os = "macos")]
    if icon_changed && should_restart_mac_icon_services(bundle) {
        restart_mac_icon_cache_processes();
        if let (Some(dir), Some(fp)) = (data_dir, new_fingerprint)
            && let Err(err) = write_recorded_mac_icon_fingerprint(dir, fp)
        {
            tracing::warn!(
                data_dir = %dir.display(),
                error = %err,
                "could not persist refreshed macOS icon fingerprint"
            );
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (icon_changed, new_fingerprint, data_dir);
}

/// Testable core for first-launch macOS icon-cache reconciliation.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn reconcile_mac_icon_cache_with(
    bundle: &Path,
    data_dir: &Path,
    now: std::time::SystemTime,
    refresh_caches: impl FnOnce(&Path),
) -> StartupIconAction {
    if !is_production_mac_bundle(bundle) {
        return StartupIconAction::Noop;
    }
    let Some(current_fp) = bundle_icon_fingerprint(bundle) else {
        return StartupIconAction::Noop;
    };
    let recorded_fp = read_recorded_mac_icon_fingerprint(data_dir);
    let prior_install = has_prior_installation_state(data_dir, now);
    let action = decide_startup_icon_action(&current_fp, recorded_fp.as_deref(), prior_install);
    match action {
        StartupIconAction::Noop => {}
        StartupIconAction::RecordOnly => {
            if let Err(err) = write_recorded_mac_icon_fingerprint(data_dir, &current_fp) {
                tracing::warn!(
                    data_dir = %data_dir.display(),
                    error = %err,
                    "could not record initial macOS icon fingerprint"
                );
            }
        }
        StartupIconAction::RefreshAndRecord => {
            refresh_caches(bundle);
            if let Err(err) = write_recorded_mac_icon_fingerprint(data_dir, &current_fp) {
                tracing::warn!(
                    data_dir = %data_dir.display(),
                    error = %err,
                    "could not record refreshed macOS icon fingerprint"
                );
            }
        }
    }
    action
}

/// One-shot startup self-healing for packaged macOS installs: catches users who
/// upgraded from an older updater (`<= 0.4.24`) or replaced `/Applications/Cypher.app`
/// manually via DMG drag-and-drop, refreshing LaunchServices, IconServices,
/// `usernoted`, `NotificationCenter`, and `Dock` once per icon fingerprint.
pub(crate) fn reconcile_mac_icon_cache_on_startup(bundle: &Path, data_dir: &Path) {
    #[cfg(target_os = "macos")]
    {
        // Custom `CYPHER_DATA_DIR` identifies dev/test instances — never bounce
        // the host user's Dock or NotificationCenter from them.
        if cypher_env::var_os("DATA_DIR").is_some()
            || cypher_env::var_os("DISABLE_MAC_ICON_REFRESH").is_some()
        {
            return;
        }
        let action =
            reconcile_mac_icon_cache_with(bundle, data_dir, std::time::SystemTime::now(), |b| {
                if let Err(err) = touch_bundle_timestamps(b) {
                    tracing::warn!(
                        bundle = %b.display(),
                        error = %err,
                        "could not update app bundle timestamps during startup icon refresh"
                    );
                }
                if let Err(err) = register_bundle_with_launch_services(b) {
                    tracing::warn!(
                        bundle = %b.display(),
                        error = %err,
                        "could not re-register app bundle during startup icon refresh"
                    );
                }
                restart_mac_icon_cache_processes();
            });
        if action == StartupIconAction::RefreshAndRecord {
            tracing::info!(
                bundle = %bundle.display(),
                "refreshed macOS icon and notification caches for updated app icon"
            );
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (bundle, data_dir);
}

/// Swap the installed bundle for the staged one: `ditto` the staged copy next to
/// the target (metadata-preserving, cross-volume safe), then two renames — the
/// old bundle is restored if the second rename fails — followed by a best-effort
/// timestamp bump, LaunchServices re-registration, and (when the icon assets
/// changed) a per-user icon/notification cache refresh.
pub fn apply_mac_app(staged: &Path, bundle: &Path) -> anyhow::Result<()> {
    apply_mac_app_in_data_dir(staged, bundle, None)
}

/// Like [`apply_mac_app`], and records the refreshed icon fingerprint inside
/// `data_dir` when the update changed the app icon so the newly relaunched app
/// does not repeat the icon-cache restart on startup.
pub fn apply_mac_app_for_data_dir(
    staged: &Path,
    bundle: &Path,
    data_dir: &Path,
) -> anyhow::Result<()> {
    apply_mac_app_in_data_dir(staged, bundle, Some(data_dir))
}

fn apply_mac_app_in_data_dir(
    staged: &Path,
    bundle: &Path,
    data_dir: Option<&Path>,
) -> anyhow::Result<()> {
    apply_mac_app_with(staged, bundle, data_dir, refresh_mac_bundle_registration)
}

pub(crate) fn apply_mac_app_with(
    staged: &Path,
    bundle: &Path,
    data_dir: Option<&Path>,
    refresh: impl FnOnce(&Path, bool, Option<&str>, Option<&Path>),
) -> anyhow::Result<()> {
    let old_fingerprint = bundle_icon_fingerprint(bundle);
    let new_fingerprint = bundle_icon_fingerprint(staged);
    let icon_changed = new_fingerprint.as_deref().is_some_and(|fp| {
        old_fingerprint.as_deref() != Some(fp)
            || data_dir.is_some_and(|dir| {
                read_recorded_mac_icon_fingerprint(dir).is_some_and(|recorded| recorded != fp)
            })
    });

    let parent = bundle
        .parent()
        .context("app bundle has no parent directory")?;
    let name = bundle
        .file_name()
        .context("app bundle has no name")?
        .to_string_lossy();
    let pid = std::process::id();
    let fresh = parent.join(format!(".{name}.new-{pid}"));
    let old = parent.join(format!(".{name}.old-{pid}"));
    let _ = std::fs::remove_dir_all(&fresh);
    run(
        "ditto",
        &[&staged.to_string_lossy(), &fresh.to_string_lossy()],
    )?;
    std::fs::rename(bundle, &old).context("moving the current app aside")?;
    if let Err(err) = std::fs::rename(&fresh, bundle) {
        let _ = std::fs::rename(&old, bundle);
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(err).context("installing the new app bundle");
    }
    let _ = std::fs::remove_dir_all(&old);
    refresh(bundle, icon_changed, new_fingerprint.as_deref(), data_dir);
    Ok(())
}

#[cfg(unix)]
pub(crate) fn relaunch_command(pid: u32, bundle: &Path) -> std::process::Command {
    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg("while /bin/kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; /usr/bin/open \"$2\"")
        .arg("_")
        .arg(pid.to_string())
        .arg(bundle);
    command
}

/// Detached relauncher: waits for THIS process to exit, then `open`s the bundle.
/// (Opening before exit would race the single-instance engine lock and the IPC
/// port.) The caller quits the app after this returns.
pub fn relaunch_app_after_exit(bundle: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let mut command = relaunch_command(std::process::id(), bundle);
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0);
        if let Err(err) = command.spawn() {
            tracing::error!(error = %err, "failed to spawn the relauncher");
        }
    }
    #[cfg(not(unix))]
    let _ = bundle;
}
