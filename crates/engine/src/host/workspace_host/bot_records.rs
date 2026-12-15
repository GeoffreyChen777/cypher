//! Bot records on the registry (cypher_proto::bot_records): typed writes
//! that send only the fields their writer owns, and the records watch.

use serde::Serialize;
use serde_json::{Map, Value};

use super::*;

/// Which fields of a record a write carries.
#[derive(Debug, Clone, Copy)]
pub enum Fields<'a> {
    /// Every field.
    All,
    /// Only these (camelCase) fields.
    Only(&'a [&'a str]),
    /// Every field but these: the host leaves an owner's control fields
    /// alone, and an owner device leaves the host's state alone.
    Except(&'a [&'a str]),
    /// [`Fields::Except`], writing `null` for each of `clear` the value
    /// leaves out, so an optional field set back to none is cleared.
    ExceptClearing {
        drop: &'a [&'a str],
        clear: &'a [&'a str],
    },
}

/// `value`'s fields as a row write, filtered by `fields`. A field the value
/// serializes as absent (`None` skipped) is written as `null` when `fields`
/// names it, so clearing reaches other devices.
pub fn record_fields<T: Serialize>(
    value: &T,
    fields: Fields<'_>,
) -> Result<Map<String, Value>, EngineError> {
    let Value::Object(mut map) = serde_json::to_value(value)
        .map_err(|e| EngineError::Other(format!("record encode: {e}")))?
    else {
        return Err(EngineError::Other(
            "a record must serialize as an object".into(),
        ));
    };
    match fields {
        Fields::All => {}
        Fields::Only(keep) => {
            map.retain(|key, _| keep.contains(&key.as_str()));
            for key in keep {
                map.entry(key.to_string()).or_insert(Value::Null);
            }
        }
        Fields::Except(drop) => map.retain(|key, _| !drop.contains(&key.as_str())),
        Fields::ExceptClearing { drop, clear } => {
            map.retain(|key, _| !drop.contains(&key.as_str()));
            for key in clear {
                map.entry(key.to_string()).or_insert(Value::Null);
            }
        }
    }
    Ok(map)
}

impl WorkspaceHost {
    /// Write `value`'s `fields` to the `kind` row `id`, creating it if
    /// missing.
    pub fn put_record<T: Serialize>(
        &self,
        kind: &str,
        id: &str,
        value: &T,
        fields: Fields<'_>,
    ) -> Result<(), EngineError> {
        let map = record_fields(value, fields)?;
        Ok(self.mutate(|doc| doc.put_record(kind, id, map))?)
    }

    /// Write `value`'s `fields` to the existing `kind` row `id`; `false`
    /// (nothing written) when there is none, e.g. the owner deleted it.
    pub fn put_existing_record<T: Serialize>(
        &self,
        kind: &str,
        id: &str,
        value: &T,
        fields: Fields<'_>,
    ) -> Result<bool, EngineError> {
        let map = record_fields(value, fields)?;
        Ok(self.mutate(|doc| doc.update_record(kind, id, map))?)
    }

    /// Write raw fields of an existing row; `false` when there is none.
    pub fn update_record(
        &self,
        kind: &str,
        id: &str,
        fields: Map<String, Value>,
    ) -> Result<bool, EngineError> {
        Ok(self.mutate(|doc| doc.update_record(kind, id, fields))?)
    }

    /// Read-modify-write of one record in one step under the registry lock,
    /// so no other write lands between the read and the write: `decide`
    /// sees the row as it is now (overlay applied, decoded as `T`) and
    /// returns the row to write and which of its fields, or `None` to leave
    /// it. `false` when nothing was written (no such row, a row that doesn't
    /// decode, or `None`).
    pub fn update_record_with<'f, T>(
        &self,
        kind: &str,
        id: &str,
        decide: impl FnOnce(T) -> Option<(T, Fields<'f>)>,
    ) -> Result<bool, EngineError>
    where
        T: serde::de::DeserializeOwned + Serialize,
    {
        self.mutate(|doc| {
            let Some(now) = doc
                .record(kind, id)
                .and_then(|value| serde_json::from_value::<T>(value).ok())
            else {
                return Ok(false);
            };
            let Some((next, fields)) = decide(now) else {
                return Ok(false);
            };
            let map = record_fields(&next, fields)?;
            doc.update_record(kind, id, map).map_err(EngineError::from)
        })
    }

    pub fn delete_records(&self, kind: &str, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        self.mutate(|doc| doc.delete_records(kind, ids));
    }

    /// One record decoded as `T`, overlay applied.
    pub fn record<T: serde::de::DeserializeOwned>(&self, kind: &str, id: &str) -> Option<T> {
        self.read(|doc| doc.record(kind, id))
            .and_then(|value| serde_json::from_value(value).ok())
    }

    /// Every live record of `kind` decoded as `T` (malformed rows skipped).
    pub fn records<T: serde::de::DeserializeOwned>(&self, kind: &str) -> Vec<T> {
        self.read(|doc| doc.read_records(kind))
    }

    pub fn read_bot_records(&self) -> cypher_proto::BotRecords {
        self.read(|doc| doc.read_bot_records())
    }

    /// Every bot record, republished on change (`WatchBotRecords`).
    pub fn watch_bot_records(&self) -> watch::Receiver<cypher_proto::BotRecords> {
        self.inner.records_tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        id: &'static str,
        state: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        decision: Option<bool>,
    }

    #[test]
    fn writes_carry_only_their_writers_fields() {
        let row = Row {
            id: "w",
            state: "running",
            decision: None,
        };
        let host = record_fields(&row, Fields::Except(&["decision"])).unwrap();
        assert_eq!(
            Value::Object(host),
            serde_json::json!({"id": "w", "state": "running"})
        );
        let owner = record_fields(&row, Fields::Only(&["decision"])).unwrap();
        assert_eq!(Value::Object(owner), serde_json::json!({"decision": null}));
    }
}
