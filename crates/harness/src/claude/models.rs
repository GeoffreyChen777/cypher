//! The Claude runtime's model list (docs/design/runtimes.md §15.14): the
//! Runtime ships it beside the driver (`claude-driver/models.json`, rows as
//! Pi reports a model), and the host lists it twice: as the `claude-code`
//! harness's models under their Claude Code ids, and in Pi's catalogue under
//! the wire name [`cypher_proto::CLAUDE_SUBSCRIPTION_PROVIDER`] (`claude-bridge/<id>`),
//! which every shipped client lists, picks and names Claude models by. Both
//! go through the Pi harness's own row mapping, so a row reads exactly as the
//! retired bridge's did: label, `claude-bridge · 1M context`, effort ladder.

use std::path::Path;

use cypher_proto::{CLAUDE_SUBSCRIPTION_PROVIDER, Model};
use serde_json::Value;

/// The file beside the driver's entry point.
pub const MODELS_FILE: &str = "models.json";

/// Larger files are not read (the list is a few kB).
const MAX_BYTES: u64 = 1 << 20;

/// The rows of a `models.json` as Pi's catalogue lists them
/// (`claude-bridge/<id>`). A missing or unreadable file lists nothing.
pub fn subscription_models(file: &Path) -> Vec<Model> {
    if !std::fs::metadata(file).is_ok_and(|meta| meta.len() <= MAX_BYTES) {
        return Vec::new();
    }
    let Some(root) = std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        tracing::warn!(file = %file.display(), "the Claude runtime's model list is unreadable");
        return Vec::new();
    };
    root.get("models")
        .and_then(Value::as_array)
        .map(|rows| rows.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|row| {
            row.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty() && !id.contains('/'))
        })
        .filter_map(|row| {
            let mut row = row.clone();
            row.as_object_mut()?.insert(
                "provider".into(),
                Value::String(CLAUDE_SUBSCRIPTION_PROVIDER.into()),
            );
            crate::pi::model_row(&row)
        })
        .collect()
}

/// The same rows under their Claude Code ids (a `claude-code` chat's).
pub fn native_models(file: &Path) -> Vec<Model> {
    subscription_models(file)
        .into_iter()
        .filter_map(|model| {
            let id = cypher_proto::claude_subscription_model(&model.id)?.to_owned();
            Some(Model { id, ..model })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipped() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../pi-runtime/claude-driver")
            .join(MODELS_FILE)
    }

    /// `protocol/vectors/native-claude-models-v1.json` `hostCatalog`: what the
    /// host lists for the shipped file, row for row (the names, sizes and
    /// ladders the bridge showed).
    #[test]
    fn the_shipped_list_reads_as_the_vectors_host_catalog() {
        let vectors: Value = serde_json::from_str(include_str!(
            "../../../../protocol/vectors/native-claude-models-v1.json"
        ))
        .unwrap();
        let listed = subscription_models(&shipped());
        assert!(listed.len() >= 10, "{listed:?}");
        let rows = vectors["hostCatalog"]["rows"].as_array().unwrap();
        assert!(!rows.is_empty());
        for row in rows {
            let want: Model = serde_json::from_value(row.clone()).unwrap();
            let got = listed
                .iter()
                .find(|model| model.id == want.id)
                .unwrap_or_else(|| panic!("{} is not listed", want.id));
            assert_eq!(got, &want);
        }
        assert_eq!(
            listed.iter().map(|m| m.id.as_str()).collect::<Vec<_>>()[..3],
            vectors["hostCatalog"]["first"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap())
                .collect::<Vec<_>>()[..],
            "picker order"
        );
        // Each shows under its CC id on a native chat, unchanged otherwise.
        let native = native_models(&shipped());
        assert_eq!(native.len(), listed.len());
        for (native, listed) in native.iter().zip(&listed) {
            assert_eq!(format!("claude-bridge/{}", native.id), listed.id);
            assert_eq!(native.label, listed.label);
            assert_eq!(native.reasoning_levels, listed.reasoning_levels);
        }
    }

    #[test]
    fn a_missing_or_broken_file_lists_nothing_and_bad_rows_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(MODELS_FILE);
        assert!(subscription_models(&file).is_empty());
        std::fs::write(&file, "not json").unwrap();
        assert!(subscription_models(&file).is_empty());
        std::fs::write(
            &file,
            r#"{"models":[{"id":""},{"id":"a/b"},{"name":"no id"},{"id":"claude-x","name":"Claude X","contextWindow":200000}]}"#,
        )
        .unwrap();
        let listed = subscription_models(&file);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "claude-bridge/claude-x");
        assert_eq!(listed[0].label, "Claude X");
        assert_eq!(
            listed[0].description.as_deref(),
            Some("claude-bridge · 200k context")
        );
        assert!(listed[0].reasoning_levels.is_empty());
    }
}
