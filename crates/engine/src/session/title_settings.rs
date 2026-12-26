//! Device-local title preferences, shared by RPC and every auto-title run.
//! Stored beside the engine identity, not in a UI/profile/workspace document.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use cypher_proto::TitleModelSettings;

use crate::EngineError;
use crate::util::lock;

#[derive(Clone)]
pub struct TitleSettingsStore {
    inner: Arc<Mutex<PathBuf>>,
}

impl TitleSettingsStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            inner: Arc::new(Mutex::new(data_dir.join("title-settings.json"))),
        }
    }

    /// The settings as the Titles page reads them. `agy_unserved` is never
    /// set since agy round 8: every chat's helper has a model (its
    /// provider's small one or its own), so an older desktop's hint stays
    /// hidden.
    pub fn load_for_page(&self) -> Result<TitleModelSettings, EngineError> {
        self.load()
    }

    pub fn load(&self) -> Result<TitleModelSettings, EngineError> {
        let path = lock(&self.inner);
        match std::fs::read(&*path) {
            Ok(bytes) => {
                let settings = serde_json::from_slice(&bytes).map_err(other)?;
                validate(&settings)?;
                Ok(settings)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(TitleModelSettings::default())
            }
            Err(error) => Err(other(error)),
        }
    }

    /// Serialize writes and publish atomically. An unsuccessful save leaves the
    /// old preference in force; a title snapshots it once before its retries.
    pub fn save(&self, settings: &TitleModelSettings) -> Result<(), EngineError> {
        validate(settings)?;
        // The wire's read-only flag is never saved.
        let settings = TitleModelSettings {
            agy_unserved: false,
            ..settings.clone()
        };
        let path = lock(&self.inner);
        write_locked(&path, &settings)
    }

    /// Switch back to Automatic (`model: None`) if the stored choice is still
    /// `failed_model`. Leaves a newer manual choice untouched.
    pub fn reset_to_auto_if(&self, failed_model: &str) -> Result<bool, EngineError> {
        let failed_model = failed_model.trim();
        let path = lock(&self.inner);
        let current = match std::fs::read(&*path) {
            Ok(bytes) => {
                let settings: TitleModelSettings = serde_json::from_slice(&bytes).map_err(other)?;
                validate(&settings)?;
                settings
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(other(error)),
        };
        if current.model.as_deref().map(str::trim) != Some(failed_model) {
            return Ok(false);
        }
        write_locked(&path, &TitleModelSettings::default())?;
        Ok(true)
    }

    /// Switch back to Automatic when `failed_model` failed, logging the
    /// transition and leaving any newer manual selection intact.
    pub(crate) fn fallback_to_auto(&self, failed_model: &str, reason: &str) -> bool {
        match self.reset_to_auto_if(failed_model) {
            Ok(true) => {
                tracing::warn!(
                    model = failed_model,
                    %reason,
                    "configured title model failed; switched Automatic titles back to Automatic"
                );
                true
            }
            Ok(false) => false,
            Err(error) => {
                tracing::warn!(
                    model = failed_model,
                    %error,
                    "could not reset failed title model to Automatic"
                );
                false
            }
        }
    }
}

fn write_locked(path: &Path, settings: &TitleModelSettings) -> Result<(), EngineError> {
    std::fs::create_dir_all(path.parent().unwrap()).map_err(other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(settings).map_err(other)?).map_err(other)?;
    std::fs::rename(tmp, path).map_err(other)?;
    Ok(())
}

pub fn validate(settings: &TitleModelSettings) -> Result<(), EngineError> {
    if let Some(model) = &settings.model
        && (model.is_empty()
            || model.len() > 512
            || model.chars().any(|c| c.is_whitespace() || c.is_control()))
    {
        return Err(EngineError::Other(
            "Choose a valid model from this device's catalog".into(),
        ));
    }
    Ok(())
}

/// These errors reach the Settings UI verbatim, so they carry the underlying
/// message without the `io:` prefix [`EngineError::Io`] would add.
fn other(err: impl std::fmt::Display) -> EngineError {
    EngineError::Other(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_preferences_persist_and_are_device_local() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let store = TitleSettingsStore::new(a.path());
        assert_eq!(store.load().unwrap(), TitleModelSettings::default());
        let chosen = TitleModelSettings {
            model: Some("provider/model".into()),
            ..Default::default()
        };
        store.save(&chosen).unwrap();
        assert_eq!(TitleSettingsStore::new(a.path()).load().unwrap(), chosen);
        assert_eq!(
            TitleSettingsStore::new(b.path()).load().unwrap().model,
            None
        );
        assert!(
            store
                .save(&TitleModelSettings {
                    model: Some(" ".into()),
                    ..Default::default()
                })
                .is_err()
        );
        assert_eq!(store.load().unwrap(), chosen);
        store.save(&TitleModelSettings::default()).unwrap();
        assert_eq!(store.load().unwrap().model, None);
    }

    #[test]
    fn corrupt_preferences_do_not_silently_enable_another_model() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("title-settings.json"), b"not json").unwrap();
        assert!(TitleSettingsStore::new(dir.path()).load().is_err());
    }

    #[test]
    fn reset_to_auto_if_only_clears_matching_model() {
        let dir = tempfile::tempdir().unwrap();
        let store = TitleSettingsStore::new(dir.path());
        // Missing file / already Automatic: no-op.
        assert!(!store.reset_to_auto_if("old/missing").unwrap());
        store
            .save(&TitleModelSettings {
                model: Some("old/missing".into()),
                ..Default::default()
            })
            .unwrap();
        // A different model name leaves the stored preference untouched.
        assert!(!store.reset_to_auto_if("other/model").unwrap());
        assert_eq!(store.load().unwrap().model.as_deref(), Some("old/missing"));
        // Matching failed model resets to Automatic (`None`).
        assert!(store.reset_to_auto_if("old/missing").unwrap());
        assert_eq!(store.load().unwrap().model, None);
        // Second reset is a no-op.
        assert!(!store.reset_to_auto_if("old/missing").unwrap());
        // A newer manual choice written concurrently is not clobbered.
        store
            .save(&TitleModelSettings {
                model: Some("new/working".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(!store.reset_to_auto_if("old/missing").unwrap());
        assert_eq!(store.load().unwrap().model.as_deref(), Some("new/working"));
    }
}
