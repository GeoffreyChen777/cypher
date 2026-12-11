//! Sealed registry fields (docs/design/e2e-chats.md §6): the one place the
//! replica seals on write and unseals on read, so every typed reader and
//! writer above it sees plaintext rows exactly as before.
//!
//! The table of which fields are sealed, their stand-ins and the §6.2 rule
//! live in `cypher_e2e::fields`. What this module adds is key resolution
//! from the replica's own rows: a row's key is the `e2e` field of the row
//! the table names ([`KeyOf`]): its own (`chats`, `bots`, `memoryStores`),
//! the chat with the same id (`sessions`), or the workspace named by its
//! `botId` (every bot record). Opening the wrapped keys is the engine's
//! [`Sealer`]: it holds the account key ring and caches what it unwrapped.

use std::collections::BTreeMap;
use std::sync::Arc;

use cypher_e2e::fields::{self, KeyOf};
use cypher_e2e::{ContentKey, RowE2e, RowState};
use serde_json::{Map, Value};

/// The keys of one encrypted row this device holds.
#[derive(Debug, Clone, Default)]
pub struct RowKeys {
    /// Every key that opens the row's fields.
    pub read: Vec<ContentKey>,
    /// The key new writes seal with: the newest of the row's keys (after
    /// the union with every key this device has seen for it), `None` when
    /// this device can't open it.
    pub write: Option<ContentKey>,
}

/// Opens the keys an encrypted row's `e2e` field carries. The engine
/// implements it over its key ring; it must not touch the registry (it is
/// called under the replica's lock).
pub trait Sealer: Send + Sync + 'static {
    /// The keys of `key_kind/key_id`, whose `e2e` field is `e2e`.
    fn keys(&self, key_kind: &str, key_id: &str, e2e: &RowE2e) -> RowKeys;

    /// The `e2e` field a row this device creates starts with (`chats`,
    /// `bots`), or `None` for a plaintext row. `inherited`: it comes from an
    /// encrypted chat or workspace (§3.4); `requested`: the creator asked
    /// for (`Some(true)`) or against (`Some(false)`) encryption.
    fn new_row(
        &self,
        _kind: &str,
        _id: &str,
        _inherited: bool,
        _requested: Option<bool>,
    ) -> Option<RowE2e> {
        None
    }
}

/// How a new chat row came to be: what it inherits encryption from beyond
/// its own markers (a fork's or side chat's source), and the creator's
/// explicit choice.
#[derive(Debug, Clone, Copy, Default)]
pub struct NewRow<'a> {
    pub from: Option<&'a str>,
    pub encrypted: Option<bool>,
}

/// Where a row's key lives: the kind and id of the row carrying the `e2e`
/// field, and that field.
pub(crate) struct KeyRow {
    pub(crate) kind: &'static str,
    pub(crate) id: String,
    pub(crate) e2e: RowE2e,
}

impl KeyRow {
    /// Fields are sealed only once the row is switched (`state: on`);
    /// during a conversion they stay plaintext (§9.3).
    pub(crate) fn sealing(&self) -> bool {
        self.e2e.state == RowState::On
    }
}

pub(crate) fn parse_e2e(value: Option<&Value>) -> Option<RowE2e> {
    match value? {
        Value::Null => None,
        value => match serde_json::from_value::<RowE2e>(value.clone()) {
            Ok(e2e) => Some(e2e),
            Err(err) => {
                tracing::warn!(error = %err, "e2e: unreadable `e2e` field; row treated as plaintext");
                None
            }
        },
    }
}

/// The kind whose `e2e` field keys `kind`'s rows, and the id of that row
/// given the row's id and fields. `None`: nothing of `kind` is sealed.
pub(crate) fn key_target(
    kind: &str,
    id: &str,
    fields: &BTreeMap<String, Value>,
) -> Option<(&'static str, String)> {
    let rule = fields::rule(kind)?;
    match rule.key {
        KeyOf::None => None,
        KeyOf::Own => Some((rule.kind, id.to_string())),
        KeyOf::Chat => Some(("chats", id.to_string())),
        KeyOf::Bot => fields
            .get("botId")
            .and_then(Value::as_str)
            .map(|bot| ("bots", bot.to_string())),
    }
}

/// Whether a write to a row keyed by `key_row` can go out now: the row is
/// plaintext (or not switched yet), or this device holds its write key.
pub(crate) fn can_write(key_row: Option<&KeyRow>, sealer: Option<&Arc<dyn Sealer>>) -> bool {
    let Some(key_row) = key_row.filter(|key_row| key_row.sealing()) else {
        return true;
    };
    sealer
        .and_then(|sealer| sealer.keys(key_row.kind, &key_row.id, &key_row.e2e).write)
        .is_some()
}

/// A write as it goes to the room, and what of it had to wait.
#[derive(Debug, Default)]
pub(crate) struct SealedSet {
    /// The fields written now: plain ones, sealed ones under the row's key,
    /// and cleared sealed fields (`f: null, fSealed: null`).
    pub(crate) set: BTreeMap<String, Value>,
    /// Sealed fields with a value this device can't seal yet (no sealer,
    /// or no write key for the row): written once a key opens
    /// ([`super::RegistryDoc::write_held`]).
    pub(crate) held: BTreeMap<String, Value>,
}

/// Seal `set`, a write of `kind/id`, under `keys` when the key row is
/// switched. An encrypted row never gets plaintext in a sealed field from a
/// current client. Without a write key:
/// - a cleared field (`null`) is written as it is, with `fSealed: null`:
///   there is nothing to hide, and a stale sealed value must not outlive
///   it (a dead question's card on every other device);
/// - a value is held for when the key opens;
/// - a value that is its own stand-in is dropped: it is what a read without
///   the key gives, and writing it later would replace the real value.
pub(crate) fn seal_set(
    kind: &str,
    id: &str,
    set: BTreeMap<String, Value>,
    key_row: Option<&KeyRow>,
    sealer: Option<&Arc<dyn Sealer>>,
) -> SealedSet {
    let (Some(key_row), Some(rule)) = (key_row, fields::rule(kind)) else {
        return SealedSet {
            set,
            ..SealedSet::default()
        };
    };
    if !key_row.sealing() || !set.keys().any(|f| rule.sealed_field(f).is_some()) {
        return SealedSet {
            set,
            ..SealedSet::default()
        };
    }
    let write =
        sealer.and_then(|sealer| sealer.keys(key_row.kind, &key_row.id, &key_row.e2e).write);
    if let Some(key) = write {
        let map: Map<String, Value> = set.into_iter().collect();
        return SealedSet {
            set: fields::seal_fields(kind, id, &map, &key)
                .into_iter()
                .collect(),
            ..SealedSet::default()
        };
    }
    let mut out = SealedSet::default();
    let mut dropped = Vec::new();
    for (field, value) in set {
        let Some(sealed) = rule.sealed_field(&field) else {
            out.set.insert(field, value);
            continue;
        };
        if value.is_null() {
            out.set.insert(fields::sealed_name(&field), Value::Null);
            out.set.insert(field, Value::Null);
        } else if sealed.stand_in.is_stand_in(Some(&value)) {
            dropped.push(field);
        } else {
            out.held.insert(field, value);
        }
    }
    if !out.held.is_empty() || !dropped.is_empty() {
        let held: Vec<&String> = out.held.keys().collect();
        tracing::warn!(
            kind,
            row = id,
            ?held,
            ?dropped,
            "e2e: no key for an encrypted row yet; its sealed values wait for it"
        );
    }
    out
}

/// What reading one row gives: plaintext fields, and whether a sealed field
/// holds a newer plain write a key holder should seal again (§6.2).
pub(crate) struct Opened {
    pub(crate) fields: BTreeMap<String, Value>,
    pub(crate) reseal: Vec<String>,
    /// Sealed fields that didn't open: `fields` holds their stand-ins.
    pub(crate) unopened: Vec<String>,
}

/// Unseal a row read from the replica. Rows of a kind with no sealed
/// fields, and rows of plaintext chats and workspaces, pass through.
pub(crate) fn open_row(
    kind: &str,
    id: &str,
    row_fields: &BTreeMap<String, Value>,
    clocks: &BTreeMap<String, String>,
    key_row: Option<&KeyRow>,
    sealer: Option<&Arc<dyn Sealer>>,
) -> Option<Opened> {
    let rule = fields::rule(kind)?;
    if rule.sealed.is_empty() {
        return None;
    }
    let encrypted = key_row.is_some_and(KeyRow::sealing);
    let has_sealed = rule
        .sealed
        .iter()
        .any(|f| row_fields.contains_key(&fields::sealed_name(f.field)));
    if !encrypted && !has_sealed {
        return None;
    }
    let keys = match (key_row, sealer) {
        (Some(key_row), Some(sealer)) => sealer.keys(key_row.kind, &key_row.id, &key_row.e2e).read,
        _ => Vec::new(),
    };
    let map: Map<String, Value> = row_fields
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let clock_map: Map<String, Value> = clocks
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let unsealed = fields::unseal_fields(kind, id, &map, &clock_map, &keys, encrypted);
    for (field, refusal) in &unsealed.failed {
        tracing::debug!(
            kind,
            row = id,
            field,
            reason = refusal.reason(),
            "e2e: sealed field didn't open; showing its stand-in"
        );
    }
    Some(Opened {
        fields: unsealed.fields.into_iter().collect(),
        reseal: unsealed.reseal,
        unopened: unsealed
            .failed
            .into_iter()
            .map(|(field, _)| field)
            .collect(),
    })
}

pub(crate) fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
