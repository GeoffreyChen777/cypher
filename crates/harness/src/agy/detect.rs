//! Finding the owner's agy and Cypher's plugin in it
//! (docs/design/antigravity.md §Q2, §Q7). Cypher never bundles agy: it runs
//! the install on `PATH`, `/opt/homebrew/bin` or `~/.local/bin`. It reads
//! only its own plugin's `plugin.json` under `~/.gemini/config/plugins/`,
//! never agy's token file or keyring.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// The agy version this release was built and probed against (design
/// §Q7: `agy acp` 1.5.25). Older installs are reported unsupported; the
/// driver states its own tested range in `ready` and refuses outside it.
pub const MIN_AGY_VERSION: &str = "1.5.25";

/// The plugin's name (`plugin.json` `name`, `agy plugin uninstall <name>`).
pub const PLUGIN_NAME: &str = "cypher-antigravity";

/// The fixed places agy installs to besides `PATH`.
fn fixed_candidates(home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from("/opt/homebrew/bin/agy")];
    if let Some(home) = home {
        out.push(home.join(".local/bin/agy"));
    }
    out
}

/// The owner's home (`$HOME`).
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// The owner's agy: `PATH` (the process's and the login shell's, as every
/// CLI), then `/opt/homebrew/bin/agy`, then `~/.local/bin/agy`. A stat per
/// candidate; never spawns.
pub fn find_agy() -> Option<PathBuf> {
    crate::resolve_cli("agy").or_else(|| {
        fixed_candidates(home_dir().as_deref())
            .into_iter()
            .find(|path| path.is_file())
    })
}

/// `agy --version` (prints `1.5.25`), with a timeout. Spawns agy, which
/// reads no credential for it.
pub async fn agy_version(agy: &Path) -> Option<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(agy)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    parse_version(&String::from_utf8_lossy(&output.stdout))
        .or_else(|| parse_version(&String::from_utf8_lossy(&output.stderr)))
}

/// The first dotted number in `text` (`agy 1.5.25 (abc)` → `1.5.25`).
pub fn parse_version(text: &str) -> Option<String> {
    text.split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ')')
        .map(|word| word.trim_start_matches('v'))
        .find(|word| {
            word.contains('.')
                && word
                    .split('.')
                    .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        })
        .map(str::to_owned)
}

/// Dotted-number comparison (`1.5.25 >= 1.5.3`); a part that is not a
/// number compares as 0.
pub fn version_at_least(version: &str, min: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    let (a, b) = (parts(version), parts(min));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x > y;
        }
    }
    true
}

/// Cypher's plugin in the owner's agy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginStatus {
    /// `connected`, `stale` (older than the Runtime's) or `missing`.
    pub state: String,
    /// The installed plugin's version.
    pub installed: Option<String>,
    /// The Runtime bundle's plugin version.
    pub want: Option<String>,
}

fn plugin_version(dir: &Path) -> Option<String> {
    let file = dir.join("plugin.json");
    if std::fs::metadata(&file).ok()?.len() > 65_536 {
        return None;
    }
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()?;
    value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

/// Where agy keeps an installed plugin of ours.
pub fn installed_plugin_dir(home: &Path) -> PathBuf {
    home.join(".gemini/config/plugins").join(PLUGIN_NAME)
}

/// The plugin's state: the installed copy's `version` against the bundle's.
pub fn plugin_status(home: &Path, bundle: Option<&Path>) -> PluginStatus {
    let installed = plugin_version(&installed_plugin_dir(home));
    let want = bundle.and_then(plugin_version);
    let state = match (&installed, &want) {
        (None, _) => "missing",
        (Some(have), Some(want)) if !version_at_least(have, want) => "stale",
        _ => "connected",
    };
    PluginStatus {
        state: state.into(),
        installed,
        want,
    }
}

/// Run `agy plugin <args>` (agy's own supported plugin commands), returning
/// its combined output on success.
pub async fn agy_plugin(agy: &Path, args: &[&str]) -> Result<String, String> {
    let output = tokio::time::timeout(
        Duration::from_secs(60),
        tokio::process::Command::new(agy)
            .arg("plugin")
            .args(args)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "agy plugin did not finish within 60s".to_owned())?
    .map_err(|e| format!("agy plugin could not start: {e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .trim()
    .to_owned();
    if output.status.success() {
        Ok(text)
    } else {
        Err(if text.is_empty() {
            format!("agy plugin {} failed ({})", args.join(" "), output.status)
        } else {
            text
        })
    }
}

/// Settings → Providers → Antigravity → Connect: `agy plugin install <bundle>`.
pub async fn connect_plugin(agy: &Path, bundle: &Path) -> Result<String, String> {
    if !bundle.join("plugin.json").is_file() {
        return Err(format!(
            "this Runtime has no Antigravity plugin ({})",
            bundle.display()
        ));
    }
    agy_plugin(agy, &["install", &bundle.display().to_string()]).await
}

/// Disconnect: `agy plugin uninstall cypher-antigravity`.
pub async fn disconnect_plugin(agy: &Path) -> Result<String, String> {
    agy_plugin(agy, &["uninstall", PLUGIN_NAME]).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_and_compare() {
        assert_eq!(parse_version("1.5.25\n").as_deref(), Some("1.5.25"));
        assert_eq!(parse_version("agy v1.6.0 (abc)").as_deref(), Some("1.6.0"));
        assert_eq!(parse_version("no version"), None);
        assert!(version_at_least("1.5.25", MIN_AGY_VERSION));
        assert!(version_at_least("1.10.0", "1.9.9"));
        assert!(!version_at_least("1.5.3", "1.5.25"));
        assert!(version_at_least("2", "1.99"));
    }

    #[test]
    fn the_plugin_state_follows_the_installed_copy() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bundle = dir.path().join("bundle");
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(bundle.join("plugin.json"), r#"{"version":"0.2.0"}"#).unwrap();
        assert_eq!(plugin_status(&home, Some(&bundle)).state, "missing");
        let installed = installed_plugin_dir(&home);
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(installed.join("plugin.json"), r#"{"version":"0.1.0"}"#).unwrap();
        let status = plugin_status(&home, Some(&bundle));
        assert_eq!(status.state, "stale");
        assert_eq!(status.installed.as_deref(), Some("0.1.0"));
        assert_eq!(status.want.as_deref(), Some("0.2.0"));
        std::fs::write(installed.join("plugin.json"), r#"{"version":"0.2.0"}"#).unwrap();
        assert_eq!(plugin_status(&home, Some(&bundle)).state, "connected");
    }

    #[test]
    fn fixed_places_follow_the_design() {
        let home = Path::new("/Users/owner");
        assert_eq!(
            fixed_candidates(Some(home)),
            vec![
                PathBuf::from("/opt/homebrew/bin/agy"),
                PathBuf::from("/Users/owner/.local/bin/agy")
            ]
        );
    }
}
