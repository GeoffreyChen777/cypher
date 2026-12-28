//! Which registry fields are sealed (§6.1), the plaintext stand-in each
//! keeps, and the §6.2 rule for plain writes from shipped clients.
//!
//! The rule is generic: a field holding the owner's or an agent's free text,
//! or text derived from a chat, is sealed; ids, states, times, counts and
//! enums stay plaintext. A sealed field `f` is written as `fSealed` (the
//! ciphertext, [`crate::envelope::seal_field`]) plus `f` (its stand-in).
//! [`SEALED_FIELDS`] lists every row kind with every field classified;
//! `tests/it/fields_complete.rs` fails when a row struct gains a field the
//! table doesn't classify.
//!
//! Stand-ins:
//! - [`StandIn::Text`]: a placeholder shipped clients show (titles, names).
//! - [`StandIn::Omit`]: `null` in a required field, so shipped decoders drop
//!   the leaf record instead of showing (or approving) what they can't read.
//! - [`StandIn::Null`]: `null` in an optional field.
//! - [`StandIn::Json`]: a fixed empty value (`""`, `[]`).
//! - [`StandIn::Keep`] / [`StandIn::KeepEach`]: an object (or each object of
//!   an array) reduced to the listed keys, plus fixed values: what the
//!   Worker or a shipped decoder needs structurally (ids, kinds, times).

use serde_json::{Map, Value};

use crate::Refusal;
use crate::envelope::{ContentKey, open_field, seal_field_with_nonce};

/// Whose key seals a row's fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOf {
    /// The row's own `e2e` field (`chats`, `bots`, `memoryStores`).
    Own,
    /// The `chats` row with the same id (`sessions`).
    Chat,
    /// The `bots` row named by the row's `botId`.
    Bot,
    /// Nothing is sealed in this kind.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandIn {
    Text(&'static str),
    Null,
    Omit,
    /// A JSON literal.
    Json(&'static str),
    Keep {
        keep: &'static [&'static str],
        /// `(key, JSON literal)` written over the kept keys.
        set: &'static [(&'static str, &'static str)],
    },
    KeepEach {
        keep: &'static [&'static str],
        set: &'static [(&'static str, &'static str)],
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SealedField {
    pub field: &'static str,
    pub stand_in: StandIn,
}

/// One row kind: its key and every field, sealed or plain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowRule {
    pub kind: &'static str,
    pub key: KeyOf,
    pub sealed: &'static [SealedField],
    pub plain: &'static [&'static str],
}

pub const CHAT_TITLE: &str = "加密聊天";
pub const CHAT_PREVIEW: &str = "加密聊天，更新 Cypher 后查看";
pub const WORKSPACE_NAME: &str = "加密工作区";

const fn s(field: &'static str, stand_in: StandIn) -> SealedField {
    SealedField { field, stand_in }
}

use StandIn::{Json, Keep, KeepEach, Null, Omit, Text};

/// Every registry row kind. Order is the vectors' order.
pub const SEALED_FIELDS: &[RowRule] = &[
    RowRule {
        kind: "devices",
        key: KeyOf::None,
        sealed: &[],
        plain: &[
            "id",
            "name",
            "platform",
            "lastSeenAt",
            "createdAt",
            "version",
            "caps",
        ],
    },
    RowRule {
        kind: "spaces",
        key: KeyOf::None,
        sealed: &[],
        plain: &[
            "id",
            "deviceId",
            "path",
            "name",
            "gitDetected",
            "gitCheckedAt",
            "checkoutId",
            "createdAt",
            "pinned",
            "icon",
            "color",
        ],
    },
    RowRule {
        kind: "chats",
        key: KeyOf::Own,
        sealed: &[
            s("title", Text(CHAT_TITLE)),
            s("lastMessagePreview", Text(CHAT_PREVIEW)),
            s(
                "child",
                Keep {
                    keep: &["parentChatId", "parentRunId", "agent", "mode", "toolCallId"],
                    // The profile is required: without it a shipped decoder
                    // drops the whole chat row.
                    set: &[("task", "\"\""), ("profile", "{\"systemPrompt\":\"\"}")],
                },
            ),
        ],
        plain: &[
            "id",
            "deviceId",
            "archived",
            "cwd",
            "branch",
            "checkoutId",
            "config",
            "lastMessageAt",
            "createdAt",
            "harnessSessionId",
            "harnessSessionCwd",
            "spaceId",
            "lastSeenAt",
            "roomGen",
            "bot",
            "memory",
            "startedBy",
            "pinned",
            "runtime",
            "e2e",
            "encryptRequestedAt",
        ],
    },
    RowRule {
        kind: "sessions",
        key: KeyOf::Chat,
        sealed: &[
            s(
                "subagents",
                KeepEach {
                    keep: &[
                        "runId",
                        "toolCallId",
                        "agent",
                        "mode",
                        "status",
                        "startedAt",
                        "updatedAt",
                        "endedAt",
                        "childChatId",
                    ],
                    set: &[("task", "\"\"")],
                },
            ),
            s("progress", Null),
            s("notice", Null),
            s("recovery", Null),
            s(
                "asking",
                Keep {
                    keep: &["requestId", "askedAt", "fromChatId", "permission", "tone"],
                    set: &[],
                },
            ),
        ],
        plain: &[
            "chatId",
            "deviceId",
            "status",
            "startedAt",
            "updatedAt",
            "contextUsage",
            "throughput",
        ],
    },
    RowRule {
        kind: "bots",
        key: KeyOf::Own,
        sealed: &[s("name", Text(WORKSPACE_NAME)), s("instructions", Null)],
        plain: &[
            "id",
            "icon",
            "color",
            "hostDeviceId",
            "chatId",
            "scope",
            "capabilities",
            "paused",
            "createdAt",
            "plans",
            "sessionChoice",
            "topics",
            "botRoomId",
            "migratedAt",
            "e2e",
        ],
    },
    RowRule {
        kind: "botWork",
        key: KeyOf::Bot,
        sealed: &[
            s("title", Omit),
            s("instruction", Omit),
            s("summary", Omit),
            s("steps", Omit),
            s("result", Omit),
            s("steered", Omit),
            s("levelQuote", Omit),
            s(
                "decision",
                Keep {
                    keep: &["approve", "at"],
                    set: &[],
                },
            ),
        ],
        plain: &[
            "id",
            "botId",
            "kind",
            "contextEntryId",
            "worktree",
            "state",
            "chatId",
            "toolCallId",
            "threadChatId",
            "createdAt",
            "startedAt",
            "endedAt",
            "stopRequestedAt",
            "notify",
            "timeLimitMinutes",
            "timeAddedMinutes",
            "warnedAt",
            "coordinatorChoice",
            "bodyRev",
            "resultRev",
            "level",
            "proposedLevel",
            "appliedLevel",
            "lastSeenAt",
        ],
    },
    RowRule {
        kind: "botNotes",
        key: KeyOf::Bot,
        sealed: &[
            s("text", Omit),
            s(
                "source",
                Keep {
                    keep: &["kind", "chatId"],
                    set: &[],
                },
            ),
        ],
        plain: &["id", "botId", "createdAt", "updatedAt"],
    },
    RowRule {
        kind: "botRoutines",
        key: KeyOf::Bot,
        sealed: &[
            s("name", Omit),
            s("prompt", Omit),
            s("runNote", Omit),
            s(
                "lastRun",
                Keep {
                    keep: &["at", "endedAt", "outcome", "chatId", "manual"],
                    set: &[],
                },
            ),
        ],
        plain: &[
            "id",
            "botId",
            "target",
            "model",
            "thinking",
            "fast",
            "schedule",
            "enabled",
            "writeNotes",
            "workDirectly",
            "createdAt",
            "updatedAt",
            "runRequestedAt",
            "threadChatId",
            "manualChatId",
            "worktreePath",
            "nextRunAt",
            "topicChatId",
            "lastSeenRunAt",
        ],
    },
    RowRule {
        kind: "botActivity",
        key: KeyOf::Bot,
        sealed: &[s("text", Omit)],
        plain: &["id", "botId", "at", "kind", "chatId", "workId", "spaceId"],
    },
    RowRule {
        kind: "botApprovals",
        key: KeyOf::Bot,
        sealed: &[
            s("action", Omit),
            s("reason", Omit),
            s(
                "decision",
                Keep {
                    keep: &["approve", "at"],
                    set: &[],
                },
            ),
        ],
        plain: &[
            "id",
            "botId",
            "threadChatId",
            "workId",
            "createdAt",
            "state",
        ],
    },
    RowRule {
        kind: "botConnections",
        key: KeyOf::None,
        sealed: &[],
        plain: &[
            "id",
            "botId",
            "peer",
            "createdAt",
            "replyMode",
            "scope",
            "revokeRequestedAt",
            "revokedAt",
            "threadChatId",
            "lastExchangeAt",
        ],
    },
    RowRule {
        kind: "botInvites",
        key: KeyOf::None,
        sealed: &[],
        plain: &[
            "id",
            "botId",
            "createdAt",
            "expiresAt",
            "uses",
            "maxUses",
            "revokeRequestedAt",
            "revokedAt",
        ],
    },
    RowRule {
        kind: "botExchanges",
        key: KeyOf::Bot,
        sealed: &[
            s("question", Omit),
            s("answer", Omit),
            s(
                "review",
                Keep {
                    keep: &["send", "at"],
                    set: &[],
                },
            ),
        ],
        plain: &[
            "id",
            "botId",
            "connectionId",
            "direction",
            "state",
            "askedAt",
            "answeredAt",
        ],
    },
    RowRule {
        kind: "botShortcuts",
        key: KeyOf::Bot,
        sealed: &[s("label", Omit), s("request", Omit)],
        plain: &["id", "botId", "icon", "order", "createdAt", "updatedAt"],
    },
    RowRule {
        kind: "botSegments",
        key: KeyOf::Bot,
        sealed: &[s("title", Null), s("summary", Null)],
        plain: &[
            "id",
            "botId",
            "chatId",
            "seq",
            "state",
            "reason",
            "openedAt",
            "closedAt",
            "range",
            "firstAt",
            "lastAt",
            "entries",
            "ownerMessages",
            "bytes",
            "summaryState",
            "pass",
            "seal",
            "prev",
            "next",
            "worktreePath",
        ],
    },
    RowRule {
        kind: "botDecisions",
        key: KeyOf::Bot,
        sealed: &[
            s("text", Omit),
            s("words", Omit),
            s(
                "edit",
                Keep {
                    keep: &["at"],
                    set: &[],
                },
            ),
        ],
        plain: &[
            "id",
            "botId",
            "at",
            "recordedAt",
            "source",
            "segmentId",
            "chatId",
            "entryId",
            "supersedes",
            "supersededBy",
            "undo",
        ],
    },
    RowRule {
        kind: "memoryStores",
        key: KeyOf::Own,
        sealed: &[
            s("preview", Json("\"\"")),
            s("held", Json("[]")),
            s("decided", Json("[]")),
            s(
                "lastPass",
                Keep {
                    keep: &[
                        "id", "at", "endedAt", "outcome", "changes", "tokens", "chatId", "sources",
                        "manual", "undo",
                    ],
                    set: &[],
                },
            ),
        ],
        plain: &[
            "id",
            "scope",
            "hostDeviceId",
            "files",
            "bytes",
            "archiveFiles",
            "archiveBytes",
            "pending",
            "createdAt",
            "updatedAt",
            "consolidation",
            "month",
            "passRequestedAt",
            "reclaimRequestedAt",
            "e2e",
        ],
    },
    // Account-wide, not tied to a chat or workspace: no key seals them in
    // this design (docs/design/e2e-chats.md §6.3).
    RowRule {
        kind: "customCommands",
        key: KeyOf::None,
        sealed: &[],
        plain: &[
            "id",
            "name",
            "description",
            "argumentHint",
            "body",
            "scope",
            "createdAt",
            "updatedAt",
        ],
    },
];

pub fn rule(kind: &str) -> Option<&'static RowRule> {
    SEALED_FIELDS.iter().find(|rule| rule.kind == kind)
}

impl RowRule {
    pub fn sealed_field(&self, field: &str) -> Option<&'static SealedField> {
        self.sealed.iter().find(|sealed| sealed.field == field)
    }
}

/// `fSealed`.
pub fn sealed_name(field: &str) -> String {
    format!("{field}Sealed")
}

fn literal(json: &str) -> Value {
    serde_json::from_str(json).expect("stand-in literals are JSON")
}

fn project(value: &Value, keep: &[&str], set: &[(&str, &str)]) -> Value {
    let Value::Object(object) = value else {
        return value.clone();
    };
    let mut out: Map<String, Value> = keep
        .iter()
        .filter_map(|key| object.get(*key).map(|v| (key.to_string(), v.clone())))
        .collect();
    for (key, json) in set {
        out.insert(key.to_string(), literal(json));
    }
    Value::Object(out)
}

impl StandIn {
    /// The stand-in written in place of `value`.
    pub fn of(&self, value: &Value) -> Value {
        match *self {
            Text(text) => Value::String(text.to_string()),
            Null | Omit => Value::Null,
            Json(json) => literal(json),
            Keep { keep, set } => project(value, keep, set),
            KeepEach { keep, set } => match value {
                Value::Array(items) => {
                    Value::Array(items.iter().map(|item| project(item, keep, set)).collect())
                }
                other => other.clone(),
            },
        }
    }

    /// Whether a plain field's value carries nothing the stand-in would
    /// drop. Absent and `null` hide nothing.
    pub fn is_stand_in(&self, value: Option<&Value>) -> bool {
        match value {
            None | Some(Value::Null) => true,
            Some(value) => *value == self.of(value),
        }
    }
}

/// The fields of a registry write with every sealed field of `kind` sealed
/// under `key`: `fSealed` holds the ciphertext, `f` its stand-in. A `null`
/// value is written as it is (nothing to hide), with `fSealed: null`.
/// Other fields pass through.
pub fn seal_fields(
    kind: &str,
    row_id: &str,
    fields: &Map<String, Value>,
    key: &ContentKey,
) -> Map<String, Value> {
    seal_fields_with(kind, row_id, fields, key, &mut |_| {
        crate::encoding::random()
    })
}

#[doc(hidden)]
pub fn seal_fields_with(
    kind: &str,
    row_id: &str,
    fields: &Map<String, Value>,
    key: &ContentKey,
    nonce: &mut dyn FnMut(&str) -> [u8; 12],
) -> Map<String, Value> {
    let Some(rule) = rule(kind) else {
        return fields.clone();
    };
    let mut out = Map::new();
    for (field, value) in fields {
        let Some(sealed) = rule.sealed_field(field) else {
            out.insert(field.clone(), value.clone());
            continue;
        };
        if value.is_null() {
            out.insert(field.clone(), Value::Null);
            out.insert(sealed_name(field), Value::Null);
            continue;
        }
        out.insert(
            sealed_name(field),
            Value::String(seal_field_with_nonce(
                key,
                kind,
                row_id,
                field,
                nonce(field),
                value,
            )),
        );
        out.insert(field.clone(), sealed.stand_in.of(value));
    }
    out
}

/// What a reader makes of an encrypted row.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Unsealed {
    /// The row's fields as a plaintext row would hold them (`fSealed`
    /// removed).
    pub fields: Map<String, Value>,
    /// Sealed fields holding a plain value: the row's writer seals them
    /// again (§6.2).
    pub reseal: Vec<String>,
    /// Sealed fields that didn't open: the stand-in is shown.
    pub failed: Vec<(String, Refusal)>,
}

/// `a` strictly newer than `b`: registry HLCs compare as strings
/// (`crates/doc/src/registry/core.rs`); a field never written loses.
fn hlc_newer(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a > b,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Unseal a row read from the registry, before it is decoded. `clocks` is
/// the row's per-field HLCs; `keys` every key of the row (empty when the
/// row isn't encrypted or the key isn't held). §6.2: a plain value newer
/// than its sealed field that isn't the stand-in is a write from a shipped
/// client — it is shown, and resealed by the row's writer. A plain value in
/// an encrypted row without a sealed one is resealed too.
pub fn unseal_fields(
    kind: &str,
    row_id: &str,
    fields: &Map<String, Value>,
    clocks: &Map<String, Value>,
    keys: &[ContentKey],
    encrypted: bool,
) -> Unsealed {
    let mut out = Unsealed {
        fields: fields.clone(),
        ..Unsealed::default()
    };
    let Some(rule) = rule(kind) else {
        return out;
    };
    let clock = |name: &str| clocks.get(name).and_then(Value::as_str);
    for sealed in rule.sealed {
        let field = sealed.field;
        let name = sealed_name(field);
        let plain = fields.get(field);
        let plain_is_stand_in = sealed.stand_in.is_stand_in(plain);
        match out.fields.remove(&name) {
            Some(Value::String(text)) => {
                if hlc_newer(clock(field), clock(&name)) && !plain_is_stand_in {
                    out.reseal.push(field.to_string());
                    continue;
                }
                match open_field(keys, kind, row_id, field, &text) {
                    Ok(value) => {
                        out.fields.insert(field.to_string(), value);
                    }
                    Err(refusal) => out.failed.push((field.to_string(), refusal)),
                }
            }
            _ => {
                if encrypted && !plain_is_stand_in {
                    out.reseal.push(field.to_string());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn every_kind_is_listed_once_and_no_field_twice() {
        let mut kinds: Vec<_> = SEALED_FIELDS.iter().map(|r| r.kind).collect();
        kinds.sort();
        kinds.dedup();
        assert_eq!(kinds.len(), SEALED_FIELDS.len());
        for rule in SEALED_FIELDS {
            let mut names: Vec<&str> = rule.plain.to_vec();
            names.extend(rule.sealed.iter().map(|s| s.field));
            let count = names.len();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), count, "{} lists a field twice", rule.kind);
            assert_eq!(
                rule.sealed.is_empty(),
                rule.key == KeyOf::None,
                "{}",
                rule.kind
            );
            for name in names {
                assert!(!name.ends_with("Sealed"), "{}.{name}", rule.kind);
            }
        }
    }

    #[test]
    fn a_chat_row_seals_and_unseals() {
        let key = ContentKey::from_parts([1; 8], [2; 32]);
        let fields = map(json!({
            "id": "c1",
            "title": "Fix the login bug",
            "lastMessagePreview": null,
            "child": {"parentChatId": "p", "parentRunId": "r", "agent": "scout", "task": "look",
                      "mode": "sync", "profile": {"systemPrompt": "be brief", "tools": ["read"]}},
            "archived": false,
        }));
        let sealed = seal_fields("chats", "c1", &fields, &key);
        assert_eq!(sealed["title"], CHAT_TITLE);
        assert!(sealed["titleSealed"].as_str().unwrap().starts_with("e2e1:"));
        assert_eq!(sealed["lastMessagePreview"], Value::Null);
        assert_eq!(sealed["lastMessagePreviewSealed"], Value::Null);
        assert_eq!(
            sealed["child"],
            json!({"parentChatId": "p", "parentRunId": "r", "agent": "scout", "mode": "sync",
                   "task": "", "profile": {"systemPrompt": ""}})
        );
        assert_eq!(sealed["archived"], false);
        let clocks = Map::new();
        let read = unseal_fields(
            "chats",
            "c1",
            &sealed,
            &clocks,
            std::slice::from_ref(&key),
            true,
        );
        assert_eq!(read.fields, fields);
        assert!(read.reseal.is_empty() && read.failed.is_empty());
        // Without the key: the stand-ins, and the failures named.
        let read = unseal_fields("chats", "c1", &sealed, &clocks, &[], true);
        assert_eq!(read.fields["title"], CHAT_TITLE);
        assert_eq!(read.failed.len(), 2);
        // Moved to another row: fails authentication.
        let read = unseal_fields("chats", "c2", &sealed, &clocks, &[key], true);
        assert_eq!(
            read.failed[0],
            ("title".into(), Refusal::FailedAuthentication)
        );
    }

    #[test]
    fn a_newer_plain_write_wins_and_is_resealed() {
        let key = ContentKey::from_parts([1; 8], [2; 32]);
        let mut row = seal_fields("chats", "c1", &map(json!({"title": "Old"})), &key);
        let clocks = map(json!({
            "title": "0000000000002-000000-dev-old",
            "titleSealed": "0000000000001-000000-dev-new",
        }));
        row.insert("title".into(), json!("Renamed on 0.4.10"));
        let read = unseal_fields(
            "chats",
            "c1",
            &row,
            &clocks,
            std::slice::from_ref(&key),
            true,
        );
        assert_eq!(read.fields["title"], "Renamed on 0.4.10");
        assert_eq!(read.reseal, ["title"]);
        // A newer plain stand-in is not a rename.
        row.insert("title".into(), json!(CHAT_TITLE));
        let read = unseal_fields(
            "chats",
            "c1",
            &row,
            &clocks,
            std::slice::from_ref(&key),
            true,
        );
        assert_eq!(read.fields["title"], "Old");
        assert!(read.reseal.is_empty());
        // A plain title in an encrypted row with no sealed one.
        let read = unseal_fields(
            "chats",
            "c1",
            &map(json!({"title": "Plain"})),
            &Map::new(),
            &[key],
            true,
        );
        assert_eq!(read.fields["title"], "Plain");
        assert_eq!(read.reseal, ["title"]);
    }

    #[test]
    fn stand_ins_recognise_themselves() {
        let keep = KeepEach {
            keep: &["runId"],
            set: &[("task", "\"\"")],
        };
        let projected = keep.of(&json!([{"runId": "r", "task": "t", "progress": "p"}]));
        assert_eq!(projected, json!([{"runId": "r", "task": ""}]));
        assert!(keep.is_stand_in(Some(&projected)));
        assert!(!keep.is_stand_in(Some(&json!([{"runId": "r", "task": "t"}]))));
        assert!(keep.is_stand_in(None));
        assert!(Omit.is_stand_in(Some(&Value::Null)));
        assert!(!Omit.is_stand_in(Some(&json!("x"))));
        assert!(Json("[]").is_stand_in(Some(&json!([]))));
        assert!(Json("[]").is_stand_in(None));
        assert!(!Json("[]").is_stand_in(Some(&json!([{"id": "h"}]))));
        assert!(Text(CHAT_TITLE).is_stand_in(Some(&json!(CHAT_TITLE))));
        assert!(!Text(CHAT_TITLE).is_stand_in(Some(&json!("Mine"))));
    }

    #[test]
    fn session_asking_stand_in_keeps_permission_and_tone_and_seals_text() {
        let key = ContentKey::from_parts([3; 8], [4; 32]);
        let fields = map(json!({
            "chatId": "c1",
            "status": "awaitingInput",
            "asking": {
                "requestId": "req-1",
                "askedAt": 42,
                "fromChatId": "sub-1",
                "permission": "escalate",
                "tone": "warning",
                "askedBy": "scout",
                "goal": {"goalId": "g1", "objective": "SECRET", "reason": "SECRET-REASON"},
            },
        }));
        let sealed = seal_fields("sessions", "c1", &fields, &key);
        assert_eq!(
            sealed["asking"],
            json!({
                "requestId": "req-1",
                "askedAt": 42,
                "fromChatId": "sub-1",
                "permission": "escalate",
                "tone": "warning",
            })
        );
        assert!(
            sealed["askingSealed"]
                .as_str()
                .unwrap()
                .starts_with("e2e1:")
        );
        // Without the key: stand-in preserves enums, never leaks goal/askedBy.
        let locked = unseal_fields("sessions", "c1", &sealed, &Map::new(), &[], true);
        assert_eq!(locked.fields["asking"], sealed["asking"]);
        assert_eq!(locked.failed.len(), 1);
        // With the key: full ask opens cleanly.
        let opened = unseal_fields("sessions", "c1", &sealed, &Map::new(), &[key], true);
        assert_eq!(opened.fields, fields);
        assert!(opened.failed.is_empty() && opened.reseal.is_empty());
    }
}
