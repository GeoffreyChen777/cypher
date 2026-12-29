//! `ListCommands` replies (protocol/vectors/commands-v1.json `listings`)
//! against the decoder a shipped client has (desktop 0.4.10 and iOS build
//! 51, built from main `ff27ee87`): `SlashCommand` was three fields there,
//! `name`, `description` (defaulted) and `inputHint` (optional), with serde's
//! default of ignoring unknown keys — and iOS's `Decodable` twin is the same
//! three. Every table row decodes into that shape with the same three values,
//! and round-trips through today's `SlashCommand` byte for byte.

use cypher_proto::{CommandKind, SlashCommand};
use serde::Deserialize;
use serde_json::Value;

/// `cypher_proto::SlashCommand` at `ff27ee87`, verbatim.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShippedSlashCommand {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    input_hint: Option<String>,
}

fn vector() -> Value {
    let path = format!(
        "{}/../../protocol/vectors/commands-v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn every_reply_row_decodes_in_the_shipped_shape_and_round_trips() {
    let root = vector();
    let mut rows = 0;
    for listing in root["listings"].as_array().unwrap() {
        let Some(reply) = listing.get("reply") else {
            continue;
        };
        // The whole reply, as a shipped client decodes it.
        let shipped: Vec<ShippedSlashCommand> = serde_json::from_value(reply.clone())
            .unwrap_or_else(|e| panic!("{}: {e}", listing["name"]));
        let current: Vec<SlashCommand> = serde_json::from_value(reply.clone()).unwrap();
        assert_eq!(shipped.len(), current.len());
        for ((old, new), wire) in shipped.iter().zip(&current).zip(reply.as_array().unwrap()) {
            assert_eq!(old.name, new.name);
            assert_eq!(old.description, new.description);
            assert_eq!(old.input_hint, new.input_hint);
            assert_eq!(&serde_json::to_value(new).unwrap(), wire, "{}", new.name);
            assert!(
                new.kind.is_some(),
                "{}: a table row says whose it is",
                new.name
            );
            rows += 1;
        }
    }
    assert!(rows >= 30, "{rows}");
}

/// A legacy row (the harness's own list) is the shipped shape exactly: none
/// of the table's fields is written.
#[test]
fn a_legacy_row_writes_only_the_shipped_fields() {
    let rows: Vec<SlashCommand> = serde_json::from_value(vector()["piListed"].clone()).unwrap();
    for row in rows {
        let wire = serde_json::to_value(&row).unwrap();
        let keys: Vec<&String> = wire.as_object().unwrap().keys().collect();
        assert!(
            keys.iter()
                .all(|key| ["name", "description", "inputHint"].contains(&key.as_str())),
            "{keys:?}"
        );
    }
}

/// A kind a later host sends reads as `Unknown`, not a decode failure.
#[test]
fn an_unknown_kind_still_decodes() {
    let row: SlashCommand =
        serde_json::from_value(serde_json::json!({"name": "x", "kind": "later"})).unwrap();
    assert_eq!(row.kind, Some(CommandKind::Unknown));
}
