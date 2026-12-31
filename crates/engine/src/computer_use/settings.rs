//! Device-local Computer Use v1 settings (`computer-use-settings.json`),
//! stored beside the engine identity (never synced into `ChatRoom` or workspace docs).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cypher_proto::ComputerUseSettings;

use crate::EngineError;
use crate::util::lock;

/// Atomic, mutex-serialized device-local store for [`ComputerUseSettings`].
#[derive(Clone)]
pub struct ComputerUseSettingsStore {
    inner: Arc<Mutex<PathBuf>>,
}

impl ComputerUseSettingsStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            inner: Arc::new(Mutex::new(data_dir.join("computer-use-settings.json"))),
        }
    }

    /// Load device-local settings; missing file returns defaults (`enabled = false`,
    /// seeded with `DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS`). Corrupt JSON fails closed.
    pub fn load(&self) -> Result<ComputerUseSettings, EngineError> {
        let path = lock(&self.inner);
        match std::fs::read(&*path) {
            Ok(bytes) => {
                let settings: ComputerUseSettings =
                    serde_json::from_slice(&bytes).map_err(other)?;
                settings.validate().map_err(EngineError::Other)?;
                Ok(settings.normalized())
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(ComputerUseSettings::default())
            }
            Err(err) => Err(other(err)),
        }
    }

    /// Validate, normalize (always keeping default blocked bundle IDs), and persist atomically.
    pub fn save(&self, settings: &ComputerUseSettings) -> Result<ComputerUseSettings, EngineError> {
        settings.validate().map_err(EngineError::Other)?;
        let normalized = settings.normalized();
        let path = lock(&self.inner);
        write_locked(&path, &normalized)?;
        Ok(normalized)
    }
}

fn write_locked(path: &Path, settings: &ComputerUseSettings) -> Result<(), EngineError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(other)?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_vec_pretty(settings).map_err(other)?;
    std::fs::write(&tmp, json).map_err(other)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path).map_err(other)?;
    Ok(())
}

fn other(err: impl std::fmt::Display) -> EngineError {
    EngineError::Other(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_persist_per_device_and_always_retain_defaults() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let store_a = ComputerUseSettingsStore::new(dir_a.path());
        let store_b = ComputerUseSettingsStore::new(dir_b.path());

        let defaults = store_a.load().unwrap();
        assert!(!defaults.enabled);
        assert_eq!(
            defaults.blocked_bundle_ids,
            cypher_proto::default_computer_use_blocked_bundle_ids()
        );

        let saved = store_a
            .save(&ComputerUseSettings {
                enabled: true,
                blocked_bundle_ids: vec!["com.example.Vault".into()],
                default_model: Some(cypher_proto::ComputerUseModelChoice::new(
                    Some(cypher_proto::HarnessId::Pi),
                    "openai-codex/gpt-6.1-terra",
                    Some(cypher_proto::ReasoningLevel::Low),
                )),
                background_only: Some(true),
                show_cursor: Some(false),
            })
            .unwrap();
        assert!(saved.enabled);
        assert_eq!(
            saved.default_model.as_ref().map(|m| m.model.as_str()),
            Some("openai-codex/gpt-6.1-terra")
        );
        assert!(
            saved
                .blocked_bundle_ids
                .iter()
                .any(|id| id == "com.1password.1password")
        );
        assert!(
            saved
                .blocked_bundle_ids
                .iter()
                .any(|id| id == "com.example.Vault")
        );

        assert_eq!(
            ComputerUseSettingsStore::new(dir_a.path()).load().unwrap(),
            saved
        );
        assert!(!store_b.load().unwrap().enabled);
    }

    #[test]
    fn default_blocklist_matches_desktop_control_crate_verbatim() {
        assert_eq!(
            cypher_proto::DEFAULT_COMPUTER_USE_BLOCKED_BUNDLE_IDS,
            cypher_desktop_control::DEFAULT_BLOCKED_BUNDLE_IDS
        );
    }

    #[test]
    fn corrupt_settings_file_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("computer-use-settings.json"), b"{bad json").unwrap();
        assert!(ComputerUseSettingsStore::new(dir.path()).load().is_err());
    }
}
