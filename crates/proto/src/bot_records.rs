//! The records behind the Botboard (docs/design/agent-bots.md §6–§13.1):
//! a bot's plans and orchestrations, notebook, routines, its projects'
//! routines, its activity log, approvals, and its network.
//!
//! Each record is a registry row of its own kind, synced to every owner
//! device like the `bots` rows. Rows are LWW **per field**, so every field
//! has one writer: the bot's host engine writes the state it owns, and any
//! owner device writes the small control fields a person sets (a plan's
//! `decision`, a work item's `stopRequestedAt`, a routine's definition).
//! The host watches the rows and acts on control fields, so approving a
//! plan or stopping work from any device is one row edit, queued offline
//! like every other.
//!
//! The registry refuses any op over 16 KiB and a refused batch wedges sync,
//! so every text field here has a cap ([`clip`]) and writers clamp before
//! writing; `cypher_doc` refuses an oversized row outright as a backstop.
//! Times are epoch milliseconds.

use chrono::{DateTime, Datelike, Duration, NaiveDateTime, NaiveTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::plan_body::REV_MAX;
use crate::{BotScope, SandboxLevel};

/// Registry row kinds.
pub const KIND_BOT_WORK: &str = "botWork";
pub const KIND_BOT_NOTES: &str = "botNotes";
pub const KIND_BOT_ROUTINES: &str = "botRoutines";
pub const KIND_BOT_ACTIVITY: &str = "botActivity";
pub const KIND_BOT_APPROVALS: &str = "botApprovals";
pub const KIND_BOT_CONNECTIONS: &str = "botConnections";
pub const KIND_BOT_INVITES: &str = "botInvites";
pub const KIND_BOT_EXCHANGES: &str = "botExchanges";
pub const KIND_BOT_SHORTCUTS: &str = "botShortcuts";

/// Every record kind, in [`BotRecords`] order.
pub const BOT_RECORD_KINDS: [&str; 12] = [
    KIND_BOT_WORK,
    KIND_BOT_NOTES,
    KIND_BOT_ROUTINES,
    KIND_BOT_ACTIVITY,
    KIND_BOT_APPROVALS,
    KIND_BOT_CONNECTIONS,
    KIND_BOT_INVITES,
    KIND_BOT_EXCHANGES,
    crate::KIND_MEMORY_STORES,
    KIND_BOT_SHORTCUTS,
    crate::KIND_BOT_SEGMENTS,
    crate::KIND_BOT_DECISIONS,
];

// ── caps ────────────────────────────────────────────────────────────────────

pub const TITLE_MAX: usize = 120;
pub const LINE_MAX: usize = 300;
pub const STEP_TITLE_MAX: usize = 160;
pub const DETAIL_MAX: usize = 400;
/// Every step's detail together (what the orchestration needs to start
/// each step); one step may use all of it. With the other caps this keeps a
/// work row under the registry's per-row size ([`WORK_ROW_MAX`]).
pub const PLAN_DETAILS_MAX: usize = 4_000;
/// A step's progress note.
pub const STEP_NOTE_MAX: usize = 200;
/// The largest work row written, in E2E-sealed UTF-16 units of its JSON
/// (matching `cypher_doc`'s `check_record`, which refuses a row over 14 Ki).
pub const WORK_ROW_MAX: usize = 13_800;
/// Sealed UTF-16 headroom reserved when [`BotWork::cut_plan`] creates a row
/// without a result, so adding lifecycle fields (`decision`, `startedAt`,
/// `endedAt`, `resultRev`, step sessions) and a readable result preview on
/// completion fits without truncating an unbacked detail.
pub const PLAN_RESULT_HEADROOM: usize = 2_800;
pub const INSTRUCTION_MAX: usize = 1_500;
pub const RESULT_MAX: usize = 2_000;
pub const NOTE_MAX: usize = 1_000;
pub const PROMPT_MAX: usize = 4_000;
pub const ANSWER_MAX: usize = 8_000;
pub const PLAN_STEPS_MAX: usize = 10;
pub const STEP_SESSIONS_MAX: usize = 8;
/// Sessions one plan records as steered ([`BotWork::steered`]).
pub const STEERED_MAX: usize = 16;

/// Limits the host enforces per bot (§6.6), when its [`PlanSettings`]
/// leave them out.
pub const MAX_RUNNING_WORK: usize = 3;
pub const MAX_SESSIONS_PER_WORK: usize = 8;
/// How long an orchestration may run before the host stops it.
pub const WORK_TIME_BUDGET_MS: i64 = 4 * 60 * 60 * 1000;
/// What an owner may set them to.
pub const PLAN_TIME_LIMIT_MIN_MINUTES: u32 = 15;
pub const PLAN_TIME_LIMIT_MAX_MINUTES: u32 = 72 * 60;
pub const RUNNING_WORK_CAP: u32 = 10;
pub const SESSIONS_PER_WORK_CAP: u32 = 24;
/// Time an owner adds to a running plan, in all.
pub const PLAN_TIME_ADDED_MAX_MINUTES: u32 = 72 * 60;
/// The coordinating session is told this long before its time is up.
pub const PLAN_WARN_BEFORE_MS: i64 = 15 * 60 * 1000;
/// A model id, as a session choice names it.
pub const MODEL_ID_MAX: usize = 200;
/// Records the host keeps per bot before pruning the oldest.
pub const KEEP_ACTIVITY: usize = 200;
pub const KEEP_FINISHED_WORK: usize = 40;
pub const KEEP_EXCHANGES: usize = 200;
/// Notes the prompt carries (newest first); the tool reads the rest.
pub const NOTES_IN_PROMPT: usize = 40;

/// `text` trimmed to at most `max` characters, an ellipsis marking a cut.
pub fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// `n` with thousands separators, as the refusals write it: 4,000.
fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Refuse `text` over `max` characters (counted as [`clip`] counts them),
/// with the overshoot: "`what` has 4,120 characters, 120 over the 4,000
/// `holder` holds. Nothing is cut: shorten it and `again`." A text the row
/// keeps whole is refused, never cut without a word
/// (docs/design/plan-body.md §9).
pub fn refuse_over(
    text: &str,
    max: usize,
    what: &str,
    holder: &str,
    again: &str,
) -> Result<(), String> {
    let len = text.trim().chars().count();
    if len <= max {
        return Ok(());
    }
    Err(format!(
        "{what} has {} characters, {} over the {} {holder} holds. Nothing is cut: shorten \
         it and {again}.",
        grouped(len),
        grouped(len - max),
        grouped(max)
    ))
}

/// The owner's edit of an answer to review (`Mutate reviewBotExchange`):
/// refused over [`ANSWER_MAX`] rather than cut before it is sent.
pub fn check_review_text(text: &str) -> Result<(), String> {
    refuse_over(text, ANSWER_MAX, "The answer", "an answer", "send it again")
}

/// E2E field envelope overhead (28-byte header + 16-byte ChaCha20-Poly1305
/// tag) and prefix (`"e2e1:"`), matching `cypher_e2e::envelope`.
const E2E_ENVELOPE_OVERHEAD: usize = 28 + 16;
const E2E_FIELD_PREFIX_LEN: usize = 5;
const ELLIPSIS_UTF8_BYTES: usize = '…'.len_utf8();

/// UTF-16 units of `"e2e1:" + base64url(envelope)` (quotes excluded) for a
/// JSON value of `plaintext_utf8_len` bytes, matching
/// `cypher_e2e::envelope::sealed_field_units`.
pub(crate) fn sealed_field_units(plaintext_utf8_len: usize) -> usize {
    (4 * (plaintext_utf8_len + E2E_ENVELOPE_OVERHEAD)).div_ceil(3) + E2E_FIELD_PREFIX_LEN
}

/// What `c` takes inside a serde_json string in UTF-8 bytes.
fn json_utf8_bytes(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if c < ' ' => 6,
        c => c.len_utf8(),
    }
}

fn json_str_utf8_bytes(text: &str) -> usize {
    text.chars().map(json_utf8_bytes).sum()
}

/// Whether replacing a suffix of `text` with `'…'` can shrink its JSON UTF-8
/// byte weight while keeping at least 1 character.
fn can_shorten_for_sealed(text: &str) -> bool {
    text.chars().take(2).count() > 1 && json_str_utf8_bytes(text) > ELLIPSIS_UTF8_BYTES
}

/// Shorten `text` (ending with `'…'`) enough to save at least
/// `over_sealed_units` after base64url sealing, down to `"…"` (1 char) if
/// needed. Returns `true` when `text` strictly shrank in JSON UTF-8 bytes.
fn shorten_for_sealed(text: &mut String, over_sealed_units: usize) -> bool {
    let before_bytes = json_str_utf8_bytes(text);
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 1 || before_bytes <= ELLIPSIS_UTF8_BYTES {
        return false;
    }
    let need_bytes = (3 * over_sealed_units).div_ceil(4).max(1);
    let target_kept = before_bytes
        .saturating_sub(need_bytes)
        .saturating_sub(ELLIPSIS_UTF8_BYTES);
    let mut keep = 0;
    let mut kept_bytes = 0;
    for &c in &chars[..chars.len() - 1] {
        let weight = json_utf8_bytes(c);
        if kept_bytes + weight > target_kept {
            break;
        }
        kept_bytes += weight;
        keep += 1;
    }
    let next: String = chars[..keep]
        .iter()
        .copied()
        .chain(std::iter::once('…'))
        .collect();
    if json_str_utf8_bytes(&next) >= before_bytes {
        return false;
    }
    *text = next;
    true
}

/// Stand-in shape for exact E2E-sealed UTF-16 accounting of registry records.
#[derive(Clone, Copy)]
enum SealedStandIn {
    /// `StandIn::Omit` / `StandIn::Null` -> `null` (4 UTF-16 units).
    Null,
    /// `StandIn::Keep { keep, set: &[] }` -> projected JSON object.
    Keep(&'static [&'static str]),
}

fn json_utf16_units(value: &serde_json::Value) -> usize {
    serde_json::to_string(value).map_or(0, |json| json.encode_utf16().count())
}

fn json_str_utf16_units(text: &str) -> usize {
    serde_json::to_string(text).map_or(text.encode_utf16().count() + 2, |json| {
        json.encode_utf16().count()
    })
}

/// Exact UTF-16 wire size of a registry record after
/// `cypher_e2e::fields::seal_fields`, matching `cypher_doc`'s `check_record`:
/// `serde_json::to_string(&sealed_fields).encode_utf16().count() + kind.len() + id.len()`.
fn sealed_record_units(
    kind: &str,
    id: &str,
    map: &serde_json::Map<String, serde_json::Value>,
    sealed_fields: &[(&str, SealedStandIn)],
) -> usize {
    let mut entry_count = 0usize;
    let mut entries_units = 0usize;

    let mut add_entry = |key: &str, val_units: usize| {
        entry_count += 1;
        entries_units += json_str_utf16_units(key) + 1 + val_units;
    };

    for (field, value) in map {
        if let Some((_, stand_in)) = sealed_fields.iter().find(|(name, _)| name == field) {
            let sealed_key = format!("{field}Sealed");
            if value.is_null() {
                add_entry(field, 4);
                add_entry(&sealed_key, 4);
            } else {
                let plaintext_bytes = serde_json::to_string(value).map_or(0, |json| json.len());
                // Sealed value is an ASCII JSON string `"e2e1:<b64url>"` (+2 quotes).
                add_entry(&sealed_key, sealed_field_units(plaintext_bytes) + 2);
                let stand_in_units = match stand_in {
                    SealedStandIn::Null => 4,
                    SealedStandIn::Keep(keep) => match value {
                        serde_json::Value::Object(obj) => {
                            let projected: serde_json::Map<String, serde_json::Value> = keep
                                .iter()
                                .filter_map(|k| obj.get(*k).map(|v| ((*k).to_string(), v.clone())))
                                .collect();
                            json_utf16_units(&serde_json::Value::Object(projected))
                        }
                        other => json_utf16_units(other),
                    },
                };
                add_entry(field, stand_in_units);
            }
        } else {
            add_entry(field, json_utf16_units(value));
        }
    }

    let object_units = 2 + entries_units + entry_count.saturating_sub(1);
    object_units + kind.len() + id.len()
}

/// Sealed fields of `botWork` (mirrors `cypher_e2e::fields::SEALED_FIELDS`).
const BOT_WORK_SEALED_FIELDS: &[(&str, SealedStandIn)] = &[
    ("title", SealedStandIn::Null),
    ("instruction", SealedStandIn::Null),
    ("summary", SealedStandIn::Null),
    ("steps", SealedStandIn::Null),
    ("result", SealedStandIn::Null),
    ("steered", SealedStandIn::Null),
    ("levelQuote", SealedStandIn::Null),
    ("decision", SealedStandIn::Keep(&["approve", "at"])),
];

/// Sealed fields of `botExchanges` (mirrors `cypher_e2e::fields::SEALED_FIELDS`).
const BOT_EXCHANGE_SEALED_FIELDS: &[(&str, SealedStandIn)] = &[
    ("question", SealedStandIn::Null),
    ("answer", SealedStandIn::Null),
    ("review", SealedStandIn::Keep(&["send", "at"])),
];

fn clip_opt(text: &Option<String>, max: usize) -> Option<String> {
    text.as_deref()
        .map(|t| clip(t, max))
        .filter(|t| !t.is_empty())
}

// ── capabilities ────────────────────────────────────────────────────────────

/// What a bot's owner threads may do beyond reading (§4.2). Independent
/// switches; rows written before they existed read as all off (read-only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BotCapabilities {
    /// Pi's shell and file tools in the bot's local projects, under
    /// permission control with those checkouts as workspace roots.
    pub work_directly: bool,
    /// Plans, worktrees and sessions in its projects, on any owner device.
    pub coordinate: bool,
    /// Steer, answer or stop sessions it did not start (each confirmed by
    /// the owner).
    pub steer: bool,
}

impl BotCapabilities {
    /// What a new bot starts with: it works in its local projects and
    /// coordinates (every plan still waits for the owner's approval); it
    /// steers others' sessions only once the owner turns that on.
    pub fn new_bot() -> Self {
        Self {
            work_directly: true,
            coordinate: true,
            steer: false,
        }
    }
}

// ── session choices and plan settings ───────────────────────────────────────

/// The model, thinking level and GPT Fast mode of a session a workspace
/// starts. Each field left out follows what the session falls back to (a
/// step's choice, then the workspace's, then its chat's).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionChoice {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<crate::ReasoningLevel>,
    /// GPT Fast mode (priority processing on GPT models from 5.4 on).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
}

/// The `modelOptions` key a run's GPT Fast mode travels in.
pub const FAST_MODEL_OPTION: &str = "fast";

/// Resolve the target harness and stored model id for a trimmed model pick on
/// top of `base_harness`. Returns `(target_harness, target_model, explicit)`
/// where `explicit` is `true` when the model pick itself identified a runtime
/// (`antigravity/<id>` or `<provider>/<model>`), rather than inheriting
/// `base_harness`.
fn resolve_model_route(
    raw: &str,
    base_harness: crate::HarnessId,
) -> (crate::HarnessId, &str, bool) {
    if let Some(bare) = crate::antigravity_model(raw) {
        return (crate::HarnessId::Antigravity, bare, true);
    }
    if let Some((provider, id)) = raw.split_once('/')
        && !provider.is_empty()
        && !id.is_empty()
    {
        let harness = if base_harness == crate::HarnessId::Mock && provider == "mock" {
            crate::HarnessId::Mock
        } else {
            crate::HarnessId::Pi
        };
        return (harness, raw, true);
    }
    (base_harness, raw, false)
}

impl SessionChoice {
    pub fn is_empty(&self) -> bool {
        self.model.is_none() && self.thinking.is_none() && self.fast.is_none()
    }

    /// `self`, with what it leaves out taken from `fallback`.
    pub fn or(&self, fallback: &SessionChoice) -> SessionChoice {
        SessionChoice {
            model: self.model.clone().or_else(|| fallback.model.clone()),
            thinking: self.thinking.or(fallback.thinking),
            fast: self.fast.or(fallback.fast),
        }
    }

    /// Blank model ids read as none; ids are capped.
    pub fn clamp(&mut self) {
        self.model = clip_opt(&self.model, MODEL_ID_MAX);
    }

    /// What a chat config chooses, as a choice. Bare model ids from
    /// Antigravity and native Claude carry their provider prefixes so applying
    /// the choice onto another baseline routes back to the same runtime.
    pub fn of_config(config: &crate::ChatConfig) -> SessionChoice {
        let model = config
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(|m| match config.harness {
                crate::HarnessId::Antigravity if crate::antigravity_model(m).is_none() => {
                    format!("{}/{m}", crate::ANTIGRAVITY_PROVIDER)
                }
                crate::HarnessId::ClaudeCode if !m.contains('/') => {
                    format!("{}/{m}", crate::CLAUDE_SUBSCRIPTION_PROVIDER)
                }
                _ => m.to_string(),
            });
        SessionChoice {
            model,
            thinking: config.reasoning,
            fast: config
                .model_options
                .get(FAST_MODEL_OPTION)
                .and_then(serde_json::Value::as_bool),
        }
    }

    /// Apply the choice to a session's config: a model it names replaces
    /// the config's harness and model (and the old model's options, Fast mode
    /// aside), a thinking level replaces its level, Fast mode its switch.
    pub fn apply(&self, config: &mut crate::ChatConfig) {
        self.apply_with_explicit_harness(config);
    }

    fn apply_with_explicit_harness(&self, config: &mut crate::ChatConfig) -> bool {
        let mut explicit_harness = false;
        if let Some(raw) = self
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            let (target_harness, target_model, explicit) = resolve_model_route(raw, config.harness);
            explicit_harness = explicit;
            if config.harness != target_harness || config.model.as_deref() != Some(target_model) {
                config
                    .model_options
                    .retain(|key, _| key == FAST_MODEL_OPTION);
            }
            config.harness = target_harness;
            config.model = Some(target_model.to_string());
        }
        if let Some(thinking) = self.thinking {
            config.reasoning = Some(thinking);
        }
        if let Some(fast) = self.fast {
            config
                .model_options
                .insert(FAST_MODEL_OPTION.into(), fast.into());
        }
        explicit_harness
    }

    /// [`Self::apply`] to a run's request.
    pub fn apply_to_run(&self, request: &mut crate::RunRequest) {
        let original_harness = request.harness;
        let mut config = crate::ChatConfig {
            harness: original_harness.unwrap_or(crate::HarnessId::Pi),
            model: request.model.take(),
            reasoning: request.reasoning,
            model_options: std::mem::take(&mut request.model_options),
            sandbox: request.sandbox,
            computer_use: None,
        };
        let explicit_harness = self.apply_with_explicit_harness(&mut config);
        if original_harness.is_some() || explicit_harness {
            request.harness = Some(config.harness);
        }
        request.model = config.model;
        request.reasoning = config.reasoning;
        request.model_options = config.model_options;
    }

    /// "claude-opus-5-5, high thinking, Fast mode", for a model to read;
    /// empty when it chooses nothing.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(model) = &self.model {
            parts.push(model.clone());
        }
        if let Some(thinking) = self.thinking {
            parts.push(format!("{} thinking", thinking.word()));
        }
        match self.fast {
            Some(true) => parts.push("Fast mode".into()),
            Some(false) => parts.push("no Fast mode".into()),
            None => {}
        }
        parts.join(", ")
    }
}

/// How a workspace's plans run (§6.6). Each limit left out is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PlanSettings {
    /// Minutes a plan may run before the host stops it (default 240).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_limit_minutes: Option<u32>,
    /// Plans running at once; approved ones wait for a slot (default 3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running_max: Option<u32>,
    /// Sessions one plan may start (default 8).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions_max: Option<u32>,
    /// The permission level a new plan runs at, its sessions and its
    /// coordinating session (default workspace-write, "Edit project").
    /// The owner changes a plan's own on its card ([`BotWork::level`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<SandboxLevel>,
}

impl PlanSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// A plan's time limit, in minutes, within what an owner may set.
    pub fn time_limit_minutes(&self) -> u32 {
        clamp_time_limit(
            self.time_limit_minutes
                .unwrap_or((WORK_TIME_BUDGET_MS / 60_000) as u32),
        )
    }

    pub fn running_max(&self) -> usize {
        self.running_max
            .map_or(MAX_RUNNING_WORK, |n| n.clamp(1, RUNNING_WORK_CAP) as usize)
    }

    pub fn sessions_max(&self) -> usize {
        self.sessions_max.map_or(MAX_SESSIONS_PER_WORK, |n| {
            n.clamp(1, SESSIONS_PER_WORK_CAP) as usize
        })
    }

    /// The level a new plan is proposed at.
    pub fn level(&self) -> SandboxLevel {
        self.level.unwrap_or(SandboxLevel::WorkspaceWrite)
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(minutes) = self.time_limit_minutes
            && !(PLAN_TIME_LIMIT_MIN_MINUTES..=PLAN_TIME_LIMIT_MAX_MINUTES).contains(&minutes)
        {
            return Err(format!(
                "A plan's time limit is {} minutes to {} hours.",
                PLAN_TIME_LIMIT_MIN_MINUTES,
                PLAN_TIME_LIMIT_MAX_MINUTES / 60
            ));
        }
        if self
            .running_max
            .is_some_and(|n| !(1..=RUNNING_WORK_CAP).contains(&n))
        {
            return Err(format!("Plans at once is 1 to {RUNNING_WORK_CAP}."));
        }
        if self
            .sessions_max
            .is_some_and(|n| !(1..=SESSIONS_PER_WORK_CAP).contains(&n))
        {
            return Err(format!(
                "Sessions per plan is 1 to {SESSIONS_PER_WORK_CAP}."
            ));
        }
        Ok(())
    }
}

/// `minutes` within what a plan's time limit may be.
pub fn clamp_time_limit(minutes: u32) -> u32 {
    minutes.clamp(PLAN_TIME_LIMIT_MIN_MINUTES, PLAN_TIME_LIMIT_MAX_MINUTES)
}

/// "4 hours", "90 minutes", "1 hour 30 minutes".
pub fn describe_minutes(minutes: u32) -> String {
    let plural = |n: u32, one: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {one}s")
        }
    };
    match (minutes / 60, minutes % 60) {
        (0, m) => plural(m, "minute"),
        (h, 0) => plural(h, "hour"),
        (h, m) => format!("{} {}", plural(h, "hour"), plural(m, "minute")),
    }
}

// ── threads ─────────────────────────────────────────────────────────────────

/// Which of a bot's threads a chat is. The bot chat is `Main`; the rest are
/// hidden chats the host creates.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BotThread {
    #[default]
    Main,
    /// Carries out one approved plan.
    #[serde(rename_all = "camelCase")]
    Work { work_id: String },
    /// Where one routine runs.
    #[serde(rename_all = "camelCase")]
    Routine { routine_id: String },
    /// A project routine's session: an ordinary coding session in the
    /// project that the routine owns. Hidden like the bot's threads, but it
    /// runs as a plain session, not as the bot.
    #[serde(rename_all = "camelCase")]
    RoutineSession { routine_id: String },
    /// Where one connection's questions run.
    #[serde(rename_all = "camelCase")]
    Peer { connection_id: String },
    /// A closed topic of the workspace's own chat
    /// (docs/design/workspace-segments.md): read-only history, opened from
    /// its card. Shipped clients read it as `Unknown`.
    Segment,
    /// A thread kind from a newer engine: shown nowhere, does nothing.
    #[serde(other)]
    Unknown,
}

// ── plans and orchestrations (§6) ───────────────────────────────────────────

/// How a workspace `BotWork` item executes (docs/design/work-v2.md §3).
/// Legacy rows omit `kind` and decode as `Orchestrate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkKind {
    /// Multi-step orchestration with a hidden coordination thread (`propose_plan`).
    #[default]
    Orchestrate,
    /// Single-session delegated background work (`delegate_work`), auto-dispatched
    /// directly to a worker session with no orchestration thread.
    Delegate,
}

impl WorkKind {
    pub fn is_orchestrate(&self) -> bool {
        *self == Self::Orchestrate
    }

    pub fn is_delegate(&self) -> bool {
        *self == Self::Delegate
    }
}

/// One plan or delegated work item, from proposal/dispatch through execution
/// to the result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotWork {
    pub id: String,
    pub bot_id: String,
    /// Execution mode (docs/design/work-v2.md §3): `Orchestrate` (default,
    /// omitted on the wire) or `Delegate` (`"delegate"`).
    #[serde(default, skip_serializing_if = "WorkKind::is_orchestrate")]
    pub kind: WorkKind,
    /// Originating Topic transcript entry id at the moment the work was
    /// created (docs/design/work-v2.md §6): lets the host build a bounded
    /// anchored context brief without hand-copying the chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_entry_id: Option<String>,
    /// Whether delegated work runs in an isolated git worktree (`None` on
    /// legacy or orchestrated rows; `Some(true)` default for `Delegate`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<bool>,
    pub title: String,
    /// The owner's instruction, verbatim: the orchestration's brief.
    #[serde(default)]
    pub instruction: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub steps: Vec<WorkStep>,
    #[serde(default)]
    pub state: WorkState,
    /// The chat the plan was proposed in (its card lives there).
    pub chat_id: String,
    /// The `propose_plan` tool call that draws the card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// The orchestration thread, once approved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_chat_id: Option<String>,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// Owner-written: approve or cancel the proposal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<PlanDecision>,
    /// Owner-written: stop the orchestration and its sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_requested_at: Option<i64>,
    /// Host-written when the orchestration ends: its workspace's chat is
    /// owed a result notice (the card, and the agent's short turn). A row
    /// that ended under an engine without notices lacks it and gets none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notify: bool,
    /// Minutes it may run, set when it was proposed (the plan's own, else
    /// the workspace's). Rows from before it run on the workspace's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_limit_minutes: Option<u32>,
    /// Owner-written: minutes added to the limit while it runs, in all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_added_minutes: Option<u32>,
    /// Host-written: when the coordinating session was told its time is
    /// nearly up, against the limit as it was then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warned_at: Option<i64>,
    /// The coordinating session's model, thinking and Fast mode; what it
    /// leaves out follows the workspace's chat.
    #[serde(default, skip_serializing_if = "SessionChoice::is_empty")]
    pub coordinator_choice: SessionChoice,
    /// Host-written, set when the plan's text was cut to fit the row: the
    /// rev of the full text in the workspace chat doc's
    /// `planBodies[id].plan` ([`PlanBody`](crate::PlanBody)). Absent = the
    /// row is the whole plan: `instruction` and the steps' details are not
    /// previews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_rev: Option<String>,
    /// The same for `result` (`planBodies[id].result`,
    /// [`PlanResult`](crate::PlanResult)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_rev: Option<String>,
    /// Host-written: sessions the orchestration steered but didn't start
    /// (`steer_session` after the owner allowed it), oldest first. Their
    /// questions are the plan's too ([`Self::plan_chat_ids`]), but steering
    /// one again still needs the owner: they are not [`Self::session_ids`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steered: Vec<String>,
    /// Owner-written: the permission level the owner chose for the plan, on
    /// its card when approving or at any time while it runs (Mutate
    /// `setBotWorkLevel`). Absent: [`Self::proposed_level`] stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<SandboxLevel>,
    /// Host-written when proposed: the level the card offers, the
    /// workspace's default ([`PlanSettings::level`]) unless the owner's own
    /// words asked for another ([`Self::level_quote`]). Rows from before it
    /// run at workspace-write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_level: Option<SandboxLevel>,
    /// Host-written: the owner's words, verbatim, a proposal cited for a
    /// level above the workspace's default (the card shows them).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level_quote: Option<String>,
    /// Host-written: the level last given to the plan's sessions and its
    /// coordinating session. Absent on a running row from before levels:
    /// workspace-write, what its sessions were started with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_level: Option<SandboxLevel>,
    /// Owner-written: when the owner last opened/acknowledged this finished
    /// work item (epoch ms). Compared against `ended_at` (else `created_at`)
    /// so just-finished unread work stays on its topic's child spine until
    /// seen on any device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
}

/// The most of the owner's words a proposal's level cites.
pub const LEVEL_QUOTE_MAX: usize = LINE_MAX;

impl BotWork {
    /// The fields only an owner device writes.
    pub const OWNER_FIELDS: &'static [&'static str] = &[
        "decision",
        "stopRequestedAt",
        "timeAddedMinutes",
        "level",
        "lastSeenAt",
    ];

    /// The level the plan runs at: the owner's choice, else what it was
    /// proposed at, else (rows from before levels) workspace-write.
    pub fn effective_level(&self) -> SandboxLevel {
        self.level
            .or(self.proposed_level)
            .unwrap_or(SandboxLevel::WorkspaceWrite)
    }

    /// The level its sessions were last given ([`Self::applied_level`]).
    pub fn level_in_effect(&self) -> SandboxLevel {
        self.applied_level.unwrap_or(SandboxLevel::WorkspaceWrite)
    }

    /// Its whole time limit in minutes: its own (else `fallback`, the
    /// workspace's) plus what the owner added.
    pub fn limit_minutes(&self, fallback: u32) -> u32 {
        let own = self.time_limit_minutes.map_or(fallback, clamp_time_limit);
        own + self
            .time_added_minutes
            .unwrap_or(0)
            .min(PLAN_TIME_ADDED_MAX_MINUTES)
    }

    /// When it is stopped for time, once it has started.
    pub fn deadline_ms(&self, fallback: u32) -> Option<i64> {
        self.started_at
            .map(|started| started + i64::from(self.limit_minutes(fallback)) * 60_000)
    }

    /// Cap every text to fit the row in E2E-sealed UTF-16 units
    /// (`<= WORK_ROW_MAX`). Over a cap, `instruction`, the steps' details and
    /// `result` become previews (an ellipsis marks each cut);
    /// [`Self::cut_plan`] and [`Self::cut_result`] keep the full text as a
    /// body when that happens.
    pub fn clamp(&mut self) {
        self.clamp_to(WORK_ROW_MAX);
    }

    /// Like [`Self::clamp`], fitting the row to at most `max_units` E2E-sealed
    /// UTF-16 units.
    pub(crate) fn clamp_to(&mut self, max_units: usize) {
        self.coordinator_choice.clamp();
        self.context_entry_id = clip_opt(&self.context_entry_id, TITLE_MAX);
        self.level_quote = clip_opt(&self.level_quote, LEVEL_QUOTE_MAX);
        self.body_rev = clip_opt(&self.body_rev, REV_MAX);
        self.result_rev = clip_opt(&self.result_rev, REV_MAX);
        self.title = clip(&self.title, TITLE_MAX);
        self.instruction = clip(&self.instruction, INSTRUCTION_MAX);
        self.summary = clip_opt(&self.summary, DETAIL_MAX);
        self.result = clip_opt(&self.result, RESULT_MAX);
        self.steps.truncate(PLAN_STEPS_MAX);
        self.steered.truncate(STEERED_MAX);
        for step in &mut self.steps {
            step.clamp();
        }
        // The details share one budget: the longest gives way first.
        while self.details_len() > PLAN_DETAILS_MAX {
            let over = self.details_len() - PLAN_DETAILS_MAX;
            let Some(longest) = self
                .steps
                .iter_mut()
                .filter_map(|step| step.detail.as_mut())
                .max_by_key(|detail| detail.chars().count())
            else {
                break;
            };
            let keep = longest.chars().count().saturating_sub(over);
            *longest = clip(longest, keep.max(1));
        }
        self.fit_row(max_units);
    }

    /// The steps' details together, in characters.
    pub fn details_len(&self) -> usize {
        self.steps
            .iter()
            .filter_map(|step| step.detail.as_deref())
            .map(|detail| detail.chars().count())
            .sum()
    }

    /// Exact UTF-16 wire size of this row after E2E field sealing, matching
    /// `cypher_e2e::fields::seal_fields` + `cypher_doc`'s `check_record`.
    pub fn sealed_row_units(&self) -> usize {
        let Ok(serde_json::Value::Object(map)) = serde_json::to_value(self) else {
            return 0;
        };
        sealed_record_units(KIND_BOT_WORK, &self.id, &map, BOT_WORK_SEALED_FIELDS)
    }

    /// Fit the row within `max_units` E2E-sealed UTF-16 units. Priority order:
    /// `result` (down to 1 char, since `cut_result` keeps the full text in
    /// `planBodies[id].result`), then longest `steps[*].detail` (by JSON UTF-8
    /// byte weight, down to 1 char), then `instruction` (also in `PlanBody`),
    /// then `summary`, then longest `steps[*].note`, then `level_quote` /
    /// step `title` / `title` as ultimate backstop.
    fn fit_row(&mut self, max_units: usize) {
        for _ in 0..64 {
            let units = self.sealed_row_units();
            if units <= max_units {
                return;
            }
            let over = units - max_units;
            let shrunk =
                if let Some(result) = self.result.as_mut().filter(|r| can_shorten_for_sealed(r)) {
                    shorten_for_sealed(result, over)
                } else if let Some(detail) = self
                    .steps
                    .iter_mut()
                    .filter_map(|step| step.detail.as_mut())
                    .filter(|detail| can_shorten_for_sealed(detail))
                    .max_by_key(|detail| json_str_utf8_bytes(detail))
                {
                    shorten_for_sealed(detail, over)
                } else if can_shorten_for_sealed(&self.instruction) {
                    shorten_for_sealed(&mut self.instruction, over)
                } else if let Some(summary) =
                    self.summary.as_mut().filter(|s| can_shorten_for_sealed(s))
                {
                    shorten_for_sealed(summary, over)
                } else if let Some(note) = self
                    .steps
                    .iter_mut()
                    .filter_map(|step| step.note.as_mut())
                    .filter(|note| can_shorten_for_sealed(note))
                    .max_by_key(|note| json_str_utf8_bytes(note))
                {
                    shorten_for_sealed(note, over)
                } else if let Some(quote) = self
                    .level_quote
                    .as_mut()
                    .filter(|q| can_shorten_for_sealed(q))
                {
                    shorten_for_sealed(quote, over)
                } else if let Some(step_title) = self
                    .steps
                    .iter_mut()
                    .map(|step| &mut step.title)
                    .filter(|title| can_shorten_for_sealed(title))
                    .max_by_key(|title| json_str_utf8_bytes(title))
                {
                    shorten_for_sealed(step_title, over)
                } else if can_shorten_for_sealed(&self.title) {
                    shorten_for_sealed(&mut self.title, over)
                } else {
                    false
                };
            if !shrunk {
                return;
            }
        }
    }

    /// How an open step reads once its plan has ended as `self.state`: what
    /// was under way ended with the plan (done, or failed), what never
    /// started was skipped, and a stopped plan skipped the rest. The steps
    /// of a live plan, of a cancelled one (it never ran: they stay as
    /// proposed) and steps already closed read as they are.
    pub fn ended_step_state(&self, step: StepState) -> StepState {
        let open = matches!(
            step,
            StepState::Pending | StepState::Running | StepState::Asking
        );
        if !open {
            return step;
        }
        match (self.state, step) {
            (WorkState::Proposed | WorkState::Running | WorkState::Cancelled, _) => step,
            (WorkState::Done, StepState::Running | StepState::Asking) => StepState::Done,
            (WorkState::Failed, StepState::Running | StepState::Asking) => StepState::Failed,
            _ => StepState::Skipped,
        }
    }

    /// Close the steps an ended plan left open ([`Self::ended_step_state`]),
    /// ending them when the plan did. `true` when a step changed.
    pub fn close_steps(&mut self, now_ms: i64) -> bool {
        let ended = self.ended_at.unwrap_or(now_ms);
        let states: Vec<StepState> = self
            .steps
            .iter()
            .map(|step| self.ended_step_state(step.state))
            .collect();
        let mut changed = false;
        for (step, state) in self.steps.iter_mut().zip(states) {
            if step.state != state {
                step.state = state;
                step.ended_at.get_or_insert(ended);
                changed = true;
            }
        }
        changed
    }

    pub fn is_live(&self) -> bool {
        matches!(self.state, WorkState::Proposed | WorkState::Running)
    }

    /// Awaiting the owner's approval: proposed, and nobody decided yet.
    pub fn awaiting_approval(&self) -> bool {
        self.state == WorkState::Proposed && self.decision.is_none()
    }

    /// When a finished work item ended, falling back to `created_at` for
    /// older rows that lack `ended_at`.
    pub fn finished_at(&self) -> i64 {
        self.ended_at.unwrap_or(self.created_at)
    }

    /// Whether a finished work item (`Done`, `Failed`, `Stopped`) has not yet
    /// been seen/acknowledged by the owner (`last_seen_at`). Live and
    /// cancelled plans never read as finished-unread.
    pub fn is_unread(&self) -> bool {
        if !matches!(
            self.state,
            WorkState::Done | WorkState::Failed | WorkState::Stopped
        ) {
            return false;
        }
        self.last_seen_at
            .is_none_or(|seen| self.finished_at() > seen)
    }

    /// Every session the orchestration started, in step order.
    pub fn session_ids(&self) -> impl Iterator<Item = &str> {
        self.steps
            .iter()
            .flat_map(|s| s.sessions.iter().map(String::as_str))
    }

    /// Every chat whose question is the plan's: the sessions it started,
    /// then the ones it steered, each once. (Child chats under them count
    /// too; [`crate::view::ChatTree::question`] walks those.)
    pub fn plan_chat_ids(&self) -> Vec<&str> {
        let mut seen = std::collections::HashSet::new();
        self.session_ids()
            .chain(self.steered.iter().map(String::as_str))
            .filter(|id| seen.insert(*id))
            .collect()
    }

    /// The steps' states with `asking(chat id)` applied: a running step
    /// whose sessions (or, for the current step, a steered session) wait
    /// on an answer is Asking, and back to Running once none does. Every
    /// other state stays. `asking` is the plan-question rule (the chat or a
    /// child chat under it asks).
    pub fn settled_steps(&self, asking: impl Fn(&str) -> bool) -> Vec<StepState> {
        let current = self
            .steps
            .iter()
            .position(|s| matches!(s.state, StepState::Running | StepState::Asking));
        let steered = self.steered.iter().any(|id| asking(id));
        self.steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                let waiting = step.sessions.iter().any(|id| asking(id))
                    || (steered && current == Some(index));
                match step.state {
                    StepState::Running if waiting => StepState::Asking,
                    StepState::Asking if !waiting => StepState::Running,
                    other => other,
                }
            })
            .collect()
    }

    /// Steps done out of all, for the Work card's bar.
    pub fn progress(&self) -> (usize, usize) {
        let done = self
            .steps
            .iter()
            .filter(|s| matches!(s.state, StepState::Done | StepState::Skipped))
            .count();
        (done, self.steps.len())
    }

    /// The step running now (or asking), else the first pending one.
    pub fn current_step(&self) -> Option<(usize, &WorkStep)> {
        self.steps
            .iter()
            .enumerate()
            .find(|(_, s)| matches!(s.state, StepState::Running | StepState::Asking))
            .or_else(|| {
                self.steps
                    .iter()
                    .enumerate()
                    .find(|(_, s)| s.state == StepState::Pending)
            })
    }

    /// Whether this work item is single-session delegated work (`WorkKind::Delegate`).
    pub fn is_delegate(&self) -> bool {
        self.kind.is_delegate()
    }

    /// Most recent lifecycle timestamp for ordering (ended, else started, else created).
    pub fn activity_at(&self) -> i64 {
        self.ended_at.or(self.started_at).unwrap_or(self.created_at)
    }

    /// The E2E-encrypted chat doc that receives live owner steer commands
    /// (`SteerBotWork` → `SessionCommandPayload::Steer`, docs/design/work-v2.md §7.2):
    /// - `Delegate`: the single worker session (`steps[0].sessions[0]`).
    /// - `Orchestrate`: the hidden orchestration thread (`thread_chat_id`).
    pub fn steer_target_chat_id(&self) -> Option<&str> {
        let raw = match self.kind {
            WorkKind::Delegate => self
                .steps
                .first()
                .and_then(|step| step.sessions.first())
                .map(String::as_str),
            WorkKind::Orchestrate => self.thread_chat_id.as_deref(),
        };
        raw.map(str::trim).filter(|id| !id.is_empty())
    }

    /// Compact progress counter (`"2/4"`) for multi-step `Orchestrate` work.
    /// Returns `None` for single-session `Delegate` work (omits redundant `"0/1"` / `"1/1"`).
    pub fn progress_badge(&self) -> Option<String> {
        if self.is_delegate() || self.steps.is_empty() {
            return None;
        }
        let (done, total) = self.progress();
        Some(format!("{done}/{total}"))
    }

    /// Human-readable step count (`"1 step"`, `"3 steps"`) for `Orchestrate` work.
    /// Returns `None` for single-session `Delegate` work (omits redundant `"1 step"`).
    pub fn step_count_label(&self) -> Option<String> {
        if self.is_delegate() || self.steps.is_empty() {
            return None;
        }
        let n = self.steps.len();
        Some(format!("{n} step{}", if n == 1 { "" } else { "s" }))
    }

    /// Quiet subtitle line for an inline Work/Plan card:
    /// - `Delegate`: `"Work[ · place][ · up to limit]"` (omits `"1 step"`).
    /// - `Orchestrate`: `"Plan[ · N step(s)][ · place][ · up to limit]"`.
    pub fn card_subtitle(&self, place: Option<&str>, limit_minutes: Option<u32>) -> String {
        let mut sub = if self.is_delegate() {
            "Work".to_string()
        } else if let Some(steps) = self.step_count_label() {
            format!("Plan · {steps}")
        } else {
            "Plan".to_string()
        };
        if let Some(place) = place.map(str::trim).filter(|p| !p.is_empty()) {
            sub.push_str(&format!(" · {place}"));
        }
        if let Some(minutes) = limit_minutes {
            sub.push_str(&format!(" · up to {}", format_work_limit(minutes)));
        }
        sub
    }

    /// Single-line lifecycle phase summary shared across Desktop and iOS
    /// (docs/design/work-v2.md §2.1):
    /// - `Delegate` omits redundant `"1 step"` / `"step 1 of 1"` copy.
    /// - `Orchestrate` preserves multi-step counts (`"Running · step 2 of 4 · 12m"`).
    pub fn phase_summary(&self, now_ms: i64) -> String {
        let took = self
            .started_at
            .zip(self.ended_at)
            .map(|(start, end)| format_work_span(end - start));
        match self.state {
            WorkState::Proposed => match &self.decision {
                None => match self.step_count_label() {
                    Some(steps) => format!("Awaiting your approval · {steps}"),
                    None => "Awaiting your approval".into(),
                },
                Some(decision) if decision.approve => {
                    if self.is_delegate() {
                        "Starting…".into()
                    } else {
                        "Approved · starting…".into()
                    }
                }
                Some(_) => "Cancelling…".into(),
            },
            WorkState::Running if self.stop_requested_at.is_some() => "Stopping…".into(),
            WorkState::Running => {
                let mut line = if self.is_delegate() {
                    "Running".to_string()
                } else {
                    let (done, total) = self.progress();
                    if total > 0 {
                        let step = self
                            .current_step()
                            .map_or(done.min(total), |(ix, _)| ix + 1);
                        format!("Running · step {step} of {total}")
                    } else {
                        "Running".to_string()
                    }
                };
                if let Some(start) = self.started_at {
                    line.push_str(&format!(" · {}", format_work_span(now_ms - start)));
                }
                line
            }
            WorkState::Done => took.map_or("Done".into(), |t| format!("Done · took {t}")),
            WorkState::Failed => took.map_or("Failed".into(), |t| format!("Failed after {t}")),
            WorkState::Stopped => took.map_or("Stopped".into(), |t| format!("Stopped after {t}")),
            WorkState::Cancelled => "Cancelled".into(),
        }
    }

    /// Secondary status line for a running Work row:
    /// - `Delegate` omits `"Step 1 of 1 · "` and `"1 of 1 steps done"`, showing
    ///   asking state, step note, distinct step title, summary, or `"Starting…"` / `"Running"`.
    /// - `Orchestrate` shows `"Step {ix+1} of {total} · {title}"` or `"Finishing · {total} of {total} steps done"`.
    pub fn running_step_summary(&self) -> String {
        let total = self.steps.len();
        if self.is_delegate() {
            return match self.current_step() {
                Some((_, step)) => {
                    let note = step
                        .note
                        .as_deref()
                        .map(crate::view::single_line)
                        .filter(|s| !s.is_empty());
                    if step.state == StepState::Asking {
                        return match note {
                            Some(note) => format!("Waiting on you · {note}"),
                            None => "Waiting on you".into(),
                        };
                    }
                    if let Some(note) = note {
                        return note;
                    }
                    let step_title = crate::view::single_line(&step.title);
                    let work_title = crate::view::single_line(&self.title);
                    if !step_title.is_empty() && !step_title.eq_ignore_ascii_case(&work_title) {
                        return step_title;
                    }
                    if let Some(summary) = self
                        .summary
                        .as_deref()
                        .map(crate::view::single_line)
                        .filter(|s| !s.is_empty())
                    {
                        return summary;
                    }
                    if step.sessions.is_empty() {
                        "Starting…".into()
                    } else {
                        "Running".into()
                    }
                }
                None if total > 0 => "Finishing…".into(),
                None => "Starting…".into(),
            };
        }
        match self.current_step() {
            Some((ix, step)) => format!(
                "Step {} of {total} · {}",
                ix + 1,
                crate::view::single_line(&step.title)
            ),
            None if total > 0 => format!("Finishing · {total} of {total} steps done"),
            None => "Starting…".into(),
        }
    }
}

/// Compact elapsed duration in its largest units: `"40s"`, `"12m"`, `"1h 5m"`, `"3d"`.
pub fn format_work_span(ms: i64) -> String {
    let s = (ms / 1000).max(0);
    match s {
        0..60 => format!("{s}s"),
        60..3_600 => format!("{}m", s / 60),
        3_600..86_400 if (s / 60) % 60 == 0 => format!("{}h", s / 3_600),
        3_600..86_400 => format!("{}h {}m", s / 3_600, (s / 60) % 60),
        _ => format!("{}d", s / 86_400),
    }
}

/// Compact time limit in hours and minutes: `"45m"`, `"1h"`, `"1h 30m"`, `"8h"`.
pub fn format_work_limit(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

/// `SteerBotWork` request parameters (forwardable via `targetDeviceId` to the
/// workspace's host device; docs/design/work-v2.md §7).
///
/// **E2E invariant:** `prompt` is delivered ONLY over the E2E-encrypted
/// `SessionCommandPayload::Steer` channel on [`BotWork::steer_target_chat_id`];
/// it is NEVER stored in plaintext on `BotWork` registry rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SteerBotWorkRequest {
    pub work_id: String,
    pub prompt: String,
    /// Optional client-minted message id for durable deduplication on the
    /// target session doc.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

/// `SteerBotWork` reply returned by the workspace's host once the durable
/// `SessionCommandPayload::Steer` command is queued on the target session doc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SteerBotWorkReply {
    pub work_id: String,
    pub target_chat_id: String,
    pub command_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkState {
    #[default]
    Proposed,
    Running,
    Done,
    Failed,
    Stopped,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanDecision {
    pub approve: bool,
    pub at: i64,
}

/// One step of a plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkStep {
    pub id: String,
    pub title: String,
    /// The project (space id) it works in, when it works in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub state: StepState,
    /// Sessions this step started.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    /// The model, thinking and Fast mode of the sessions it starts; what it
    /// leaves out follows the workspace's choice for sessions.
    #[serde(default, skip_serializing_if = "SessionChoice::is_empty")]
    pub session_choice: SessionChoice,
}

impl WorkStep {
    fn clamp(&mut self) {
        self.title = clip(&self.title, STEP_TITLE_MAX);
        // No step holds more than the whole plan's budget; the steps share
        // it in `BotWork::clamp`.
        self.detail = clip_opt(&self.detail, PLAN_DETAILS_MAX);
        self.note = clip_opt(&self.note, STEP_NOTE_MAX);
        self.sessions.truncate(STEP_SESSIONS_MAX);
        self.session_choice.clamp();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepState {
    #[default]
    Pending,
    Running,
    /// A session it started is waiting on an answer.
    Asking,
    Done,
    Failed,
    Skipped,
}

// ── notebook (§7) ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotNote {
    pub id: String,
    pub bot_id: String,
    pub text: String,
    #[serde(default)]
    pub source: NoteSource,
    pub created_at: i64,
    pub updated_at: i64,
}

impl BotNote {
    pub fn clamp(&mut self) {
        self.text = clip(&self.text, NOTE_MAX);
        if let NoteSource::Bot { title, .. } = &mut self.source {
            *title = clip_opt(title, TITLE_MAX);
        }
    }
}

/// Where a note came from (provenance, §7).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum NoteSource {
    /// Written or edited by the owner.
    #[default]
    Owner,
    /// Written by the bot, from the thread or session named.
    #[serde(rename_all = "camelCase")]
    Bot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
}

// ── schedules and routines (§8) ─────────────────────────────────────────────

/// When a routine or task runs, in the host device's local time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Schedule {
    /// At `time` ("HH:MM") on `days` (1 = Monday … 7 = Sunday; empty =
    /// every day).
    #[serde(rename_all = "camelCase")]
    Daily {
        time: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        days: Vec<u8>,
    },
    /// Every `minutes` (at least [`Schedule::MIN_INTERVAL`]).
    #[serde(rename_all = "camelCase")]
    Interval { minutes: u32 },
    /// Only when run by hand.
    Manual,
    /// Once, at `at` ("YYYY-MM-DDTHH:MM", local time): a reminder.
    #[serde(rename_all = "camelCase")]
    Once { at: String },
}

impl Default for Schedule {
    fn default() -> Self {
        Self::Daily {
            time: "09:00".into(),
            days: Vec::new(),
        }
    }
}

impl Schedule {
    pub const MIN_INTERVAL: u32 = 15;

    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Daily { time, days } => {
                NaiveTime::parse_from_str(time, "%H:%M")
                    .map_err(|_| "Pick a time like 09:00.".to_string())?;
                if days.iter().any(|d| !(1..=7).contains(d)) {
                    return Err("Days run from 1 (Monday) to 7 (Sunday).".into());
                }
                Ok(())
            }
            Self::Interval { minutes } if *minutes < Self::MIN_INTERVAL => {
                Err(format!("Run at most every {} minutes.", Self::MIN_INTERVAL))
            }
            Self::Interval { .. } | Self::Manual => Ok(()),
            Self::Once { at } => NaiveDateTime::parse_from_str(at, ONCE_FORMAT)
                .map(drop)
                .map_err(|_| "Pick a date and time like 2026-11-10T09:00.".to_string()),
        }
    }

    /// When a once-only schedule runs, in `tz`.
    pub fn once_at<Tz: TimeZone>(&self, tz: &Tz) -> Option<DateTime<Tz>> {
        let Self::Once { at } = self else {
            return None;
        };
        let at = NaiveDateTime::parse_from_str(at, ONCE_FORMAT).ok()?;
        tz.from_local_datetime(&at).earliest()
    }

    /// The first run strictly after `after`, in `after`'s time zone.
    pub fn next_after<Tz: TimeZone>(&self, after: &DateTime<Tz>) -> Option<DateTime<Tz>> {
        match self {
            Self::Manual => None,
            Self::Once { .. } => self.once_at(&after.timezone()).filter(|at| at > after),
            Self::Interval { minutes } => {
                Some(after.clone() + Duration::minutes((*minutes).max(Self::MIN_INTERVAL) as i64))
            }
            Self::Daily { time, days } => {
                let at = NaiveTime::parse_from_str(time, "%H:%M").ok()?;
                let tz = after.timezone();
                let start = after.date_naive();
                (0..=8).find_map(|offset| {
                    let date = start + Duration::days(offset);
                    let weekday = date.weekday().number_from_monday() as u8;
                    if !days.is_empty() && !days.contains(&weekday) {
                        return None;
                    }
                    let candidate = tz.from_local_datetime(&date.and_time(at)).earliest()?;
                    (candidate > *after).then_some(candidate)
                })
            }
        }
    }

    /// "Daily 09:00", "Weekdays 18:30", "Every 2 h", "Manual".
    pub fn describe(&self) -> String {
        match self {
            Self::Manual => "Manual".into(),
            Self::Once { at } => match NaiveDateTime::parse_from_str(at, ONCE_FORMAT) {
                Ok(at) => format!("Once, {}", at.format("%a %b %-d %H:%M")),
                Err(_) => "Once".into(),
            },
            Self::Interval { minutes } if minutes % 60 == 0 => match minutes / 60 {
                1 => "Every hour".into(),
                h => format!("Every {h} h"),
            },
            Self::Interval { minutes } => format!("Every {minutes} min"),
            Self::Daily { time, days } => {
                let mut sorted = days.clone();
                sorted.sort_unstable();
                sorted.dedup();
                let when = match sorted.as_slice() {
                    [] | [1, 2, 3, 4, 5, 6, 7] => "Daily".to_string(),
                    [1, 2, 3, 4, 5] => "Weekdays".to_string(),
                    [6, 7] => "Weekends".to_string(),
                    days => days
                        .iter()
                        .map(|d| {
                            ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
                                [(*d as usize).clamp(1, 7) - 1]
                        })
                        .collect::<Vec<_>>()
                        .join(", "),
                };
                format!("{when} {time}")
            }
        }
    }
}

/// The local date and time a once-only schedule names.
pub const ONCE_FORMAT: &str = "%Y-%m-%dT%H:%M";

/// One run of a routine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    pub outcome: RunOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The thread or session the run happened in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    /// Started by hand (Run now) in a fresh session, rather than by the
    /// schedule in the routine's standing one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,
}

impl RunRecord {
    pub fn clamp(&mut self) {
        self.summary = clip_opt(&self.summary, RESULT_MAX / 2);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunOutcome {
    Running,
    Done,
    Failed,
    /// Skipped: the bot was paused, or can no longer run it there.
    Skipped,
}

/// Who posted a message into a bot chat outside any turn (the doc's `post`
/// message part): a routine's output, attributed to the routine (§8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BotPost {
    /// One routine run's output (or why it failed).
    #[serde(rename_all = "camelCase")]
    Routine {
        routine_id: String,
        /// The routine's name when it ran.
        name: String,
        /// `Done` or `Failed`.
        outcome: RunOutcome,
        /// When the run started.
        run_at: i64,
        /// The routine's thread, where the whole run can be read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_chat_id: Option<String>,
        /// When the run ended: what the card shows ([`post_shown_at`]).
        /// Absent from engines before it: those cards show the entry's
        /// time. Shipped clients ignore it (no struct here denies an
        /// unknown field, nor does iOS's keyed decoder).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ended_at: Option<i64>,
    },
    /// A plan's end (§6.6): how it ended, with the result as the post's
    /// text. The plan's own page holds the rest while its record is kept.
    #[serde(rename_all = "camelCase")]
    Work {
        work_id: String,
        /// The plan's title when it ended.
        title: String,
        /// `Done`, `Failed` or `Stopped`.
        outcome: WorkState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<i64>,
        ended_at: i64,
    },
    /// The post that opens a topic (docs/design/workspace-segments.md §3.4):
    /// new clients draw a divider instead of its text, which is for shipped
    /// clients only.
    #[serde(rename_all = "camelCase")]
    Topic {
        segment_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prev_segment_id: Option<String>,
        #[serde(default)]
        reason: crate::SegmentReason,
    },
    /// A source from a newer engine: shown as plain text.
    #[serde(other)]
    Unknown,
}

impl BotPost {
    /// When the job this post is about ended (epoch ms), for the sources
    /// whose payload says so. A plan's does, and a routine's from an engine
    /// that writes `ended_at` (an older one's carries only when its run
    /// started, `run_at`); a topic's opening post and an unknown source name
    /// no job.
    pub fn ended_at(&self) -> Option<i64> {
        match self {
            Self::Work { ended_at, .. } => Some(*ended_at),
            Self::Routine { ended_at, .. } => *ended_at,
            Self::Topic { .. } | Self::Unknown => None,
        }
    }
}

/// The time a post's card shows as its own (the strip under it), given the
/// time its entry was written (`entry_at`, the entry's `createdAt`; both
/// epoch ms).
///
/// A card is written when its host gets to it, which can be long after the
/// job ended: a host that slept through the night posts yesterday's plan in
/// the morning. So the card shows when the job ended, and its entry keeps
/// its own time and its place in the conversation. Three things fall back to
/// the entry's time: a source whose payload has no end time, an end time that
/// is no time (≤ 0), and one later than the card itself (a job cannot end
/// after its card was written; the two clocks disagree and the card's is the
/// one the rest of the conversation is on). An entry without a time of its
/// own (≤ 0) takes any real end time.
///
/// Both clients draw from this rule (`protocol/vectors/result-notices-v1.json`;
/// iOS `BotPost.shownAt(entryAt:)`).
pub fn post_shown_at(from: &BotPost, entry_at: i64) -> i64 {
    match from.ended_at() {
        Some(ended) if ended > 0 && (entry_at <= 0 || ended <= entry_at) => ended,
        _ => entry_at,
    }
}

/// The id prefix of the turn a host starts in a workspace chat to tell its
/// agent that a background job ended (`bot-event-<post entry id>`). The
/// post before it is what the owner sees; apps draw nothing for the turn's
/// own message.
pub const BOT_EVENT_PREFIX: &str = "bot-event-";

/// The workspace-chat entry id of a plan's result post: one per plan.
pub fn work_post_id(work_id: &str) -> String {
    format!("work-{work_id}-ended")
}

/// Where a routine runs and what it can reach.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RoutineTarget {
    /// The bot's own agent, in a hidden thread: it reads everything the bot
    /// reads and posts its output in the bot chat.
    #[default]
    Workspace,
    /// An ordinary coding session in one of the bot's projects, hidden and
    /// opened from the routine; it can change that project's code. Runs on
    /// the project's device and needs the bot's *Coordinate*.
    #[serde(rename_all = "camelCase")]
    Project {
        space_id: String,
        /// Its own worktree (made on the first run, kept for the rest)
        /// rather than the project's checkout.
        #[serde(default)]
        worktree: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
}

impl RoutineTarget {
    pub fn space_id(&self) -> Option<&str> {
        match self {
            Self::Workspace => None,
            Self::Project { space_id, .. } => Some(space_id),
        }
    }
}

/// Where a routine lives in the two-zone workspace hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RoutineScope {
    /// Standing workspace-wide routine shown in the lower Workspace Base.
    #[default]
    Workspace,
    /// Topic-scoped routine nested under an open topic's child spine
    /// (`BotRoutine::topic_chat_id` is `Some`).
    Topic,
}

/// A bot job run by hand or on a schedule, in the background. Scheduled runs reuse
/// one standing session (`threadChatId`); each Run now gets a fresh one
/// (`manualChatId`), kept until the next replaces it. Topic-scoped routines post
/// into their topic; standing routines surface an unread dot in Workspace Base
/// until opened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutine {
    pub id: String,
    pub bot_id: String,
    pub name: String,
    pub prompt: String,
    #[serde(default)]
    pub target: RoutineTarget,
    /// The model its runs use; `None` follows the workspace chat's (a
    /// project routine written before this field may carry its own in
    /// `target`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Its runs' thinking level; `None` follows what the model falls back
    /// to (a project routine the workspace's choice for sessions, then the
    /// workspace chat's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<crate::ReasoningLevel>,
    /// Its runs' GPT Fast mode; `None` follows the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
    #[serde(default)]
    pub schedule: Schedule,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// May write to the notebook (it always reads it). A workspace routine's.
    #[serde(default)]
    pub write_notes: bool,
    /// May use Pi's shell and file tools in the bot's local projects, like
    /// an owner thread with *Work directly* (and only while the bot has it).
    /// Anything that asks for approval waits for the owner in Needs you.
    #[serde(default)]
    pub work_directly: bool,
    /// Topic chat this routine is scoped to; `None` = standing workspace
    /// routine in the lower Workspace Base, `Some(chat_id)` = topic-scoped
    /// routine nested under that topic's child spine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_chat_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    /// Owner-written: run once now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_requested_at: Option<i64>,
    /// Owner-written with a Run now: extra instructions for that run only.
    /// It belongs to the request it was written with (`at` is that
    /// request's `runRequestedAt`), so a later Run now without one never
    /// repeats it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_note: Option<RunNote>,
    /// Owner-written: when the owner last opened/read a standing routine's
    /// finished run (epoch ms). Compared against `last_run`'s end time so a
    /// finished run shows an unread dot until opened on any device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_run_at: Option<i64>,
    // Host-written (the bot's device for a workspace routine, the
    // project's for a project routine):
    /// The standing session scheduled runs reuse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_chat_id: Option<String>,
    /// The latest Run now's session; the next one replaces and deletes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_chat_id: Option<String>,
    /// A project routine's own worktree, once its first run made it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<RunRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<i64>,
}

/// A Run now's extra instructions ([`BotRoutine::run_note`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunNote {
    pub at: i64,
    pub text: String,
}

/// A Run now's note, at most this long.
pub const RUN_NOTE_MAX: usize = 2_000;

impl BotRoutine {
    /// Every session its runs happened in that still exists: the last run's,
    /// the standing thread and the latest Run now's, each once. A question
    /// or a blocked goal in any of them is the owner's whatever the run did
    /// since (a goal stays blocked after its run ended).
    pub fn session_ids(&self) -> Vec<&str> {
        let mut seen = std::collections::HashSet::new();
        self.last_run
            .as_ref()
            .and_then(|run| run.chat_id.as_deref())
            .into_iter()
            .chain(self.thread_chat_id.as_deref())
            .chain(self.manual_chat_id.as_deref())
            .filter(|id| seen.insert(*id))
            .collect()
    }

    /// Its runs' model, thinking level and Fast mode, as far as it names
    /// them.
    pub fn session_choice(&self) -> SessionChoice {
        SessionChoice {
            model: self.chosen_model().map(str::to_string),
            thinking: self.thinking,
            fast: self.fast,
        }
    }

    /// The note the Run now requested at `requested_at` carries.
    pub fn note_for(&self, requested_at: Option<i64>) -> Option<&str> {
        let note = self.run_note.as_ref()?;
        (Some(note.at) == requested_at)
            .then_some(note.text.trim())
            .filter(|text| !text.is_empty())
    }

    /// The model its runs should use, when it names one.
    pub fn chosen_model(&self) -> Option<&str> {
        self.model.as_deref().or(match &self.target {
            RoutineTarget::Project { model, .. } => model.as_deref(),
            RoutineTarget::Workspace => None,
        })
    }

    /// Whether this routine is scoped to a topic or stands at the workspace base.
    pub fn scope(&self) -> RoutineScope {
        if self
            .topic_chat_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
        {
            RoutineScope::Topic
        } else {
            RoutineScope::Workspace
        }
    }

    /// Whether the routine's latest finished run (`Done` or `Failed`) has not
    /// yet been seen by the owner (`last_seen_run_at`).
    pub fn has_unread_run(&self) -> bool {
        let Some(run) = &self.last_run else {
            return false;
        };
        if !matches!(run.outcome, RunOutcome::Done | RunOutcome::Failed) {
            return false;
        }
        let finished_at = run.ended_at.unwrap_or(run.at);
        self.last_seen_run_at.is_none_or(|seen| finished_at > seen)
    }

    /// The owner's optional fields: a save that leaves one out clears it.
    pub const OWNER_OPTIONAL_FIELDS: &'static [&'static str] =
        &["model", "thinking", "fast", "topicChatId"];

    /// Owner-written control/read-state fields that a definition save leaves alone.
    pub const OWNER_CONTROL_FIELDS: &'static [&'static str] =
        &["runRequestedAt", "runNote", "lastSeenRunAt"];

    /// The fields the host writes; everything else is the owner's.
    pub const HOST_FIELDS: &'static [&'static str] = &[
        "threadChatId",
        "manualChatId",
        "worktreePath",
        "lastRun",
        "nextRunAt",
    ];

    pub fn clamp(&mut self) {
        self.name = clip(&self.name, TITLE_MAX);
        self.prompt = clip(&self.prompt, PROMPT_MAX);
        self.model = clip_opt(&self.model, MODEL_ID_MAX);
        self.topic_chat_id = self
            .topic_chat_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        if let Some(note) = &mut self.run_note {
            note.text = clip(&note.text, RUN_NOTE_MAX);
        }
        if let Some(run) = &mut self.last_run {
            run.clamp();
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("Name the routine.".into());
        }
        if self.prompt.trim().is_empty() {
            return Err("Say what the routine should do.".into());
        }
        refuse_over(
            &self.prompt,
            PROMPT_MAX,
            "The prompt",
            "a routine",
            "save again",
        )?;
        if self
            .target
            .space_id()
            .is_some_and(|id| id.trim().is_empty())
        {
            return Err("Pick the project it runs in.".into());
        }
        self.schedule.validate()
    }
}

/// Shared parameter schema for the `save_routine` workspace tool and RPCs.
/// Accepts snake_case (agent tool calls) as well as camelCase aliases for
/// multi-word fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveRoutineParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub prompt: String,
    pub schedule: Schedule,
    /// May write the workspace's memory (named for the notebook it replaced;
    /// `write_memory` and `writeNotes` read the same).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "write_memory",
        alias = "writeNotes"
    )]
    pub write_notes: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "workDirectly"
    )]
    pub work_directly: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Where it runs: a project's name or id; empty for this workspace;
    /// left out, as before (a new routine runs in the workspace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A thinking level; "" goes back to following the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
    /// Explicit topic chat id to scope this routine to (`""` clears it to
    /// standing workspace scope).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "topicChatId"
    )]
    pub topic_chat_id: Option<String>,
    /// Explicit scope override (`"topic"` or `"workspace"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RoutineScope>,
}

fn yes() -> bool {
    true
}

// ── shortcuts ───────────────────────────────────────────────────────────────

/// A shortcut's label, as its chip shows it.
pub const SHORTCUT_LABEL_MAX: usize = 32;
/// The blank a request may hold: the shortcut asks for it on click.
pub const SHORTCUT_INPUT: &str = "{input}";
/// The icons a shortcut may name (the app draws each).
pub const SHORTCUT_ICONS: [&str; 16] = [
    "bolt",
    "star",
    "rocket",
    "play",
    "chat",
    "checklist",
    "code",
    "terminal",
    "bug",
    "test-tube",
    "document",
    "global",
    "calendar",
    "cup-hot",
    "magic-stick",
    "flag",
];

/// A button at the bottom of a workspace's sidebar: a request the owner
/// makes often, sent to the workspace's agent again on each click. Only
/// the agent makes and changes shortcuts, when the owner asks in the
/// workspace chat; the owner's devices only order and delete them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotShortcut {
    pub id: String,
    pub bot_id: String,
    pub label: String,
    /// One of [`SHORTCUT_ICONS`]; the app picks one when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// What a click sends to the agent; may hold [`SHORTCUT_INPUT`].
    pub request: String,
    /// Position among the workspace's shortcuts, lowest first.
    #[serde(default)]
    pub order: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

impl BotShortcut {
    pub fn clamp(&mut self) {
        self.label = clip(&self.label, SHORTCUT_LABEL_MAX);
        self.request = clip(&self.request, PROMPT_MAX);
        if self
            .icon
            .as_deref()
            .is_some_and(|icon| !SHORTCUT_ICONS.contains(&icon))
        {
            self.icon = None;
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.label.trim().is_empty() {
            return Err("Give the shortcut a short label.".into());
        }
        if self.request.trim().is_empty() {
            return Err("Give the shortcut the request it sends.".into());
        }
        refuse_over(
            &self.request,
            PROMPT_MAX,
            "The request",
            "a shortcut",
            "save again",
        )
    }

    /// Whether a click asks for text first.
    pub fn wants_input(&self) -> bool {
        self.request.contains(SHORTCUT_INPUT)
    }

    /// The request a click sends, with `input` in every blank. Left empty,
    /// the blanks are dropped and the text around each tidied (see
    /// [`join_over_blank`]); the rest of the request stays as written.
    pub fn request_with(&self, input: &str) -> String {
        let input = input.trim();
        if !input.is_empty() || !self.wants_input() {
            return self.request.replace(SHORTCUT_INPUT, input);
        }
        let mut pieces = self.request.split(SHORTCUT_INPUT);
        let mut out = pieces.next().unwrap_or_default().to_string();
        for piece in pieces {
            join_over_blank(&mut out, piece);
        }
        out.trim().to_string()
    }
}

/// Punctuation that sits against the word before it.
const SHORTCUT_TIGHT: [char; 12] = [
    ',', '.', ':', ';', '!', '?', '，', '。', '：', '；', '！', '？',
];

/// Append `next` to `out` where an empty blank was: the spaces and tabs
/// on both sides become one space (none before [`SHORTCUT_TIGHT`]
/// punctuation or at a line's edge, none when neither side had any); a
/// blank that started the text or a line, or followed punctuation, takes
/// the punctuation after it along ("{input}, please review" → "please
/// review"); a blank alone on its line takes the line. Line breaks
/// elsewhere stay.
fn join_over_blank(out: &mut String, next: &str) {
    let gap = |c: char| c == ' ' || c == '\t';
    let kept = out.trim_end_matches(gap).len();
    let spaced = kept < out.len() || next.starts_with(gap);
    out.truncate(kept);
    let mut next = next.trim_start_matches(gap);
    if out.is_empty() || out.ends_with('\n') || out.ends_with(SHORTCUT_TIGHT) {
        next = next
            .trim_start_matches(SHORTCUT_TIGHT)
            .trim_start_matches(gap);
    }
    if out.ends_with('\n') && next.starts_with('\n') {
        next = &next[1..];
    }
    if spaced
        && !out.is_empty()
        && !out.ends_with('\n')
        && !next.is_empty()
        && !next.starts_with('\n')
        && !next.starts_with(SHORTCUT_TIGHT)
    {
        out.push(' ');
    }
    out.push_str(next);
}

// ── activity log (§4.4) ─────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotActivity {
    pub id: String,
    pub bot_id: String,
    pub at: i64,
    pub kind: ActivityKind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
}

impl BotActivity {
    pub fn clamp(&mut self) {
        self.text = clip(&self.text, LINE_MAX);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActivityKind {
    PlanProposed,
    PlanApproved,
    PlanCancelled,
    WorkFinished,
    WorkFailed,
    WorkStopped,
    SessionStarted,
    SessionSteered,
    SessionAnswered,
    SessionStopped,
    WorktreeCreated,
    NoteWritten,
    RoutineRan,
    TaskRan,
    ApprovalAsked,
    PeerAsked,
    PeerAnswered,
    ConnectionAdded,
    ConnectionRevoked,
    /// The owner changed a plan's permission level (its host gave it to the
    /// plan's sessions).
    PlanLevelChanged,
    /// The workspace moved to another host device.
    HostMoved,
    #[serde(other)]
    Other,
}

impl ActivityKind {
    /// The Activity panel's filter groups.
    pub fn group(self) -> ActivityGroup {
        match self {
            Self::PlanProposed
            | Self::PlanApproved
            | Self::PlanCancelled
            | Self::WorkFinished
            | Self::WorkFailed
            | Self::WorkStopped
            | Self::ApprovalAsked
            | Self::PlanLevelChanged
            | Self::HostMoved => ActivityGroup::Plans,
            Self::SessionStarted
            | Self::SessionSteered
            | Self::SessionAnswered
            | Self::SessionStopped
            | Self::WorktreeCreated => ActivityGroup::Sessions,
            Self::RoutineRan | Self::TaskRan => ActivityGroup::Routines,
            Self::NoteWritten => ActivityGroup::Notes,
            Self::PeerAsked
            | Self::PeerAnswered
            | Self::ConnectionAdded
            | Self::ConnectionRevoked => ActivityGroup::Network,
            Self::Other => ActivityGroup::Plans,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityGroup {
    Plans,
    Sessions,
    Routines,
    Notes,
    Network,
}

// ── approvals (the taint rule, §4.3; steering others' sessions) ─────────────

/// An action a thread may only take once the owner approves it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotApproval {
    pub id: String,
    pub bot_id: String,
    pub thread_chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<String>,
    /// The action in plain words ("Start a session in web: …").
    pub action: String,
    /// Why it needs approval.
    pub reason: String,
    pub created_at: i64,
    #[serde(default)]
    pub state: ApprovalState,
    /// Owner-written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<PlanDecision>,
}

impl BotApproval {
    pub const OWNER_FIELDS: &'static [&'static str] = &["decision"];

    pub fn clamp(&mut self) {
        self.action = clip(&self.action, DETAIL_MAX);
        self.reason = clip(&self.reason, LINE_MAX);
    }

    pub fn awaiting(&self) -> bool {
        self.state == ApprovalState::Pending && self.decision.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApprovalState {
    #[default]
    Pending,
    Approved,
    Declined,
    Expired,
}

// ── network (§11) ───────────────────────────────────────────────────────────

/// Another user's bot, as its owner published it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerBot {
    pub room_id: String,
    pub name: String,
    #[serde(default)]
    pub owner_name: String,
    /// The owner's profile photo, from their identity provider; only a URL
    /// [`crate::peer_avatar_url`] accepts ever lands here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_avatar_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReplyMode {
    /// Answers go back at once.
    #[default]
    Auto,
    /// Answers wait as drafts until the owner sends them.
    Review,
    /// Questions are declined.
    Off,
}

/// A mutual link between this bot and another user's bot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotConnection {
    pub id: String,
    pub bot_id: String,
    pub peer: PeerBot,
    pub created_at: i64,
    /// Owner-written.
    #[serde(default)]
    pub reply_mode: ReplyMode,
    /// Owner-written: narrows what this peer's questions may read (never
    /// wider than the bot's own scope). `None` = the bot's scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<BotScope>,
    /// Owner-written: revoke on both sides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoke_requested_at: Option<i64>,
    // Host-written:
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exchange_at: Option<i64>,
}

impl BotConnection {
    pub const OWNER_FIELDS: &'static [&'static str] = &["replyMode", "scope", "revokeRequestedAt"];

    pub fn is_live(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// An invite the owner created; the code itself is shown once and never
/// stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotInvite {
    pub id: String,
    pub bot_id: String,
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub uses: u32,
    pub max_uses: u32,
    /// Owner-written: revoke before it is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoke_requested_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
}

impl BotInvite {
    pub const OWNER_FIELDS: &'static [&'static str] = &["revokeRequestedAt"];

    pub fn is_open(&self, now_ms: i64) -> bool {
        self.revoked_at.is_none() && self.uses < self.max_uses && now_ms < self.expires_at
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExchangeDirection {
    /// A peer asked this bot.
    Incoming,
    /// This bot asked a peer.
    Outgoing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExchangeState {
    #[default]
    Queued,
    Delivered,
    Working,
    AwaitingReview,
    Answered,
    Declined,
    Expired,
}

/// One question between two bots and its answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotExchange {
    pub id: String,
    pub bot_id: String,
    pub connection_id: String,
    pub direction: ExchangeDirection,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default)]
    pub state: ExchangeState,
    pub asked_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<i64>,
    /// Owner-written, for an incoming exchange in Review mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewDecision>,
}

impl BotExchange {
    pub const OWNER_FIELDS: &'static [&'static str] = &["review"];

    /// Exact E2E-sealed UTF-16 wire size of the host-written fields
    /// (`Fields::Except(OWNER_FIELDS)`), matching `check_record`.
    pub fn sealed_host_row_units(&self) -> usize {
        let Ok(serde_json::Value::Object(mut map)) = serde_json::to_value(self) else {
            return 0;
        };
        for owner in Self::OWNER_FIELDS {
            map.remove(*owner);
        }
        sealed_record_units(
            KIND_BOT_EXCHANGES,
            &self.id,
            &map,
            BOT_EXCHANGE_SEALED_FIELDS,
        )
    }

    pub fn clamp(&mut self) {
        self.question = clip(&self.question, ANSWER_MAX / 2);
        self.answer = clip_opt(&self.answer, ANSWER_MAX);
        // Fit host-owned fields (`question` + `answer`) under the sealed
        // registry budget so E2E workspaces never fail `check_record`.
        for _ in 0..8 {
            let units = self.sealed_host_row_units();
            if units <= WORK_ROW_MAX {
                return;
            }
            let over = units - WORK_ROW_MAX;
            let shrunk =
                if let Some(answer) = self.answer.as_mut().filter(|a| can_shorten_for_sealed(a)) {
                    shorten_for_sealed(answer, over)
                } else if can_shorten_for_sealed(&self.question) {
                    shorten_for_sealed(&mut self.question, over)
                } else {
                    false
                };
            if !shrunk {
                return;
            }
        }
    }

    pub fn awaiting_review(&self) -> bool {
        self.direction == ExchangeDirection::Incoming
            && self.state == ExchangeState::AwaitingReview
            && self.review.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewDecision {
    /// Send (`true`, with the edited `text` when the owner changed it) or
    /// decline.
    pub send: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub at: i64,
}

// ── the whole set ───────────────────────────────────────────────────────────

/// Every bot record in the registry (the `WatchBotRecords` frame).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BotRecords {
    pub work: Vec<BotWork>,
    pub notes: Vec<BotNote>,
    pub routines: Vec<BotRoutine>,
    pub activity: Vec<BotActivity>,
    pub approvals: Vec<BotApproval>,
    pub connections: Vec<BotConnection>,
    pub invites: Vec<BotInvite>,
    pub exchanges: Vec<BotExchange>,
    /// Every memory store's row (docs/design/memory.md); not only
    /// workspaces' — the app lists all of them from this frame.
    pub memory_stores: Vec<crate::MemoryStore>,
    pub shortcuts: Vec<BotShortcut>,
    /// Workspace chats' topics (docs/design/workspace-segments.md §4.2).
    pub segments: Vec<crate::BotSegment>,
    /// The owners' decisions (§6).
    pub decisions: Vec<crate::BotDecision>,
}

/// One item on a bot's **Needs you** card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeedsYou {
    /// A plan awaiting approval (work id).
    Plan(String),
    /// An action awaiting approval (approval id).
    Approval(String),
    /// A worker or routine is asking (session id, work id for workers).
    Asking {
        chat_id: String,
        work_id: Option<String>,
    },
    /// A peer's answer drafted in Review mode (exchange id).
    Review(String),
}

impl BotRecords {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// What waits on the owner's decision for `bot_id`, oldest first within
    /// each kind and most pressing kind first. `asking(chat id)` says
    /// whether a session is waiting on an answer: callers pass the
    /// plan-question rule ([`crate::view::plan_question`]: the chat or a
    /// child chat under it has an open question). Only decisions: a failed
    /// routine run is state, shown on the routine, not here.
    pub fn needs_you(&self, bot_id: &str, asking: impl Fn(&str) -> bool) -> Vec<NeedsYou> {
        let mut items = Vec::new();
        let mut approvals: Vec<&BotApproval> = self
            .approvals
            .iter()
            .filter(|a| a.bot_id == bot_id && a.awaiting())
            .collect();
        approvals.sort_by_key(|a| a.created_at);
        items.extend(
            approvals
                .into_iter()
                .map(|a| NeedsYou::Approval(a.id.clone())),
        );
        let mut work: Vec<&BotWork> = self.work.iter().filter(|w| w.bot_id == bot_id).collect();
        work.sort_by_key(|w| w.created_at);
        // A session the bot started that waits on an answer needs the owner
        // whatever its work did since: the work may have ended (or been
        // stopped) while the question stays open.
        for w in &work {
            for chat_id in w.plan_chat_ids() {
                if asking(chat_id) {
                    items.push(NeedsYou::Asking {
                        chat_id: chat_id.to_string(),
                        work_id: Some(w.id.clone()),
                    });
                }
            }
        }
        let mut routines: Vec<&BotRoutine> = self
            .routines
            .iter()
            .filter(|r| r.bot_id == bot_id)
            .collect();
        routines.sort_by_key(|r| r.last_run.as_ref().map(|run| run.at));
        // Likewise a routine's session: its run may have ended while what
        // it asks stays open (a blocked goal outlives its run).
        for routine in routines {
            for chat_id in routine.session_ids() {
                if asking(chat_id) {
                    items.push(NeedsYou::Asking {
                        chat_id: chat_id.to_string(),
                        work_id: None,
                    });
                }
            }
        }
        items.extend(
            work.iter()
                .filter(|w| w.awaiting_approval())
                .map(|w| NeedsYou::Plan(w.id.clone())),
        );
        let mut reviews: Vec<&BotExchange> = self
            .exchanges
            .iter()
            .filter(|e| e.bot_id == bot_id && e.awaiting_review())
            .collect();
        reviews.sort_by_key(|e| e.asked_at);
        items.extend(reviews.into_iter().map(|e| NeedsYou::Review(e.id.clone())));
        items
    }

    /// The row of the store for `scope`, when it has one.
    pub fn memory_store(&self, scope: &crate::MemoryScope) -> Option<&crate::MemoryStore> {
        self.memory_stores.iter().find(|s| &s.scope == scope)
    }

    /// `bot_id`'s shortcuts, in their order.
    pub fn shortcuts_of(&self, bot_id: &str) -> Vec<&BotShortcut> {
        let mut mine: Vec<&BotShortcut> = self
            .shortcuts
            .iter()
            .filter(|s| s.bot_id == bot_id)
            .collect();
        mine.sort_by(|a, b| {
            a.order
                .cmp(&b.order)
                .then(a.created_at.cmp(&b.created_at))
                .then(a.id.cmp(&b.id))
        });
        mine
    }

    pub fn work_of<'a>(&'a self, bot_id: &'a str) -> impl Iterator<Item = &'a BotWork> + 'a {
        self.work.iter().filter(move |w| w.bot_id == bot_id)
    }

    /// The work item and step that started `chat_id`, when a bot did.
    pub fn started_by(&self, chat_id: &str) -> Option<(&BotWork, &WorkStep)> {
        self.work.iter().find_map(|w| {
            w.steps
                .iter()
                .find(|s| s.sessions.iter().any(|c| c == chat_id))
                .map(|s| (w, s))
        })
    }
}

/// Now, in epoch milliseconds.
pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    fn at(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    #[test]
    fn daily_schedules_find_the_next_matching_day() {
        let daily = Schedule::Daily {
            time: "09:00".into(),
            days: vec![],
        };
        // Monday 2026-10-19, 08:00 local (+01:00).
        let monday_early = at("2026-10-19T08:00:00+01:00");
        assert_eq!(
            daily.next_after(&monday_early).unwrap(),
            at("2026-10-19T09:00:00+01:00")
        );
        assert_eq!(
            daily.next_after(&at("2026-10-19T09:00:00+01:00")).unwrap(),
            at("2026-10-20T09:00:00+01:00"),
            "strictly after"
        );
        let weekdays = Schedule::Daily {
            time: "18:30".into(),
            days: vec![1, 2, 3, 4, 5],
        };
        // Friday evening → Monday.
        assert_eq!(
            weekdays
                .next_after(&at("2026-10-23T19:00:00+01:00"))
                .unwrap(),
            at("2026-10-26T18:30:00+01:00")
        );
        assert_eq!(weekdays.describe(), "Weekdays 18:30");
        assert_eq!(daily.describe(), "Daily 09:00");
        assert_eq!(Schedule::Interval { minutes: 120 }.describe(), "Every 2 h");
        assert!(Schedule::Manual.next_after(&monday_early).is_none());
        assert!(Schedule::Interval { minutes: 5 }.validate().is_err());
        assert!(
            Schedule::Daily {
                time: "25:00".into(),
                days: vec![]
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn long_texts_are_refused_with_the_overshoot_not_cut() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(4_000), "4,000");
        assert_eq!(grouped(1_234_567), "1,234,567");
        // Counted as `clip` counts: trimmed, in characters.
        let at_cap = format!("  {}\n", "界".repeat(PROMPT_MAX));
        assert_eq!(
            refuse_over(&at_cap, PROMPT_MAX, "It", "a row", "go"),
            Ok(())
        );
        assert_eq!(
            refuse_over(
                &"x".repeat(4_120),
                PROMPT_MAX,
                "The prompt",
                "a routine",
                "save again"
            ),
            Err(
                "The prompt has 4,120 characters, 120 over the 4,000 a routine holds. \
                 Nothing is cut: shorten it and save again."
                    .into()
            )
        );
        assert!(check_review_text(&"x".repeat(ANSWER_MAX)).is_ok());
        assert_eq!(
            check_review_text(&"x".repeat(ANSWER_MAX + 1)),
            Err(
                "The answer has 8,001 characters, 1 over the 8,000 an answer holds. \
                 Nothing is cut: shorten it and send it again."
                    .into()
            )
        );
    }

    #[test]
    fn records_round_trip_and_default_missing_fields() {
        let work: BotWork = serde_json::from_value(serde_json::json!({
            "id": "w1", "botId": "b", "title": "Fix it", "chatId": "c", "createdAt": 1,
            "steps": [{ "id": "1", "title": "Do", "state": "running", "sessions": ["s1"] }],
            "newField": true,
        }))
        .unwrap();
        assert_eq!(work.state, WorkState::Proposed);
        assert!(work.awaiting_approval());
        assert_eq!(work.session_ids().collect::<Vec<_>>(), ["s1"]);
        let thread: BotThread =
            serde_json::from_value(serde_json::json!({ "kind": "somethingNew" })).unwrap();
        assert_eq!(thread, BotThread::Unknown);
        let caps: BotCapabilities = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(caps, BotCapabilities::default());
        let kind: ActivityKind = serde_json::from_value(serde_json::json!("future")).unwrap();
        assert_eq!(kind, ActivityKind::Other);
    }

    #[test]
    fn clamping_bounds_every_text() {
        let mut work = BotWork {
            steered: Vec::new(),
            id: "w".into(),
            bot_id: "b".into(),
            kind: WorkKind::Orchestrate,
            context_entry_id: None,
            worktree: None,
            title: "t".repeat(500),
            instruction: "i".repeat(10_000),
            summary: Some("s".repeat(5_000)),
            steps: (0..30)
                .map(|i| WorkStep {
                    id: i.to_string(),
                    title: "x".repeat(1_000),
                    project: None,
                    detail: Some("d".repeat(2_000)),
                    state: StepState::Pending,
                    sessions: vec![],
                    note: None,
                    started_at: None,
                    ended_at: None,
                    session_choice: Default::default(),
                })
                .collect(),
            state: WorkState::Proposed,
            chat_id: "c".into(),
            tool_call_id: None,
            thread_chat_id: None,
            created_at: 0,
            started_at: None,
            ended_at: None,
            result: Some("r".repeat(9_000)),
            decision: None,
            stop_requested_at: None,
            notify: false,
            time_limit_minutes: None,
            time_added_minutes: None,
            warned_at: None,
            coordinator_choice: Default::default(),
            body_rev: None,
            result_rev: None,
            level: None,
            proposed_level: None,
            level_quote: None,
            applied_level: None,
            last_seen_at: None,
        };
        work.clamp();
        let units = serde_json::to_string(&work).unwrap().encode_utf16().count();
        assert!(units < 14 * 1024, "{units}");
        assert!(
            work.sealed_row_units() <= WORK_ROW_MAX,
            "sealed {}",
            work.sealed_row_units()
        );
        assert_eq!(work.title.chars().count(), TITLE_MAX);
        assert!(work.title.ends_with('…'));
        assert!(work.details_len() <= PLAN_DETAILS_MAX);

        // Text whose JSON runs long (every character escaped), with every
        // step noted and the most sessions a work starts: still a row the
        // registry takes even after E2E sealing.
        work.result = Some("\"".repeat(RESULT_MAX));
        work.instruction = "\"".repeat(INSTRUCTION_MAX);
        // The most sessions any workspace may let a plan start, and the
        // longest model choices, too.
        let choice = SessionChoice {
            model: Some("m".repeat(MODEL_ID_MAX)),
            thinking: Some(crate::ReasoningLevel::XHigh),
            fast: Some(true),
        };
        work.coordinator_choice = choice.clone();
        work.time_limit_minutes = Some(PLAN_TIME_LIMIT_MAX_MINUTES);
        work.time_added_minutes = Some(PLAN_TIME_ADDED_MAX_MINUTES);
        work.warned_at = Some(1_794_465_204_971);
        work.level = Some(crate::SandboxLevel::DangerFullAccess);
        work.proposed_level = Some(crate::SandboxLevel::DangerFullAccess);
        work.applied_level = Some(crate::SandboxLevel::DangerFullAccess);
        work.level_quote = Some("\"".repeat(LEVEL_QUOTE_MAX));
        let steps = work.steps.len();
        for (index, step) in work.steps.iter_mut().enumerate() {
            step.detail = Some("\"".repeat(PLAN_DETAILS_MAX));
            step.note = Some("n".repeat(STEP_NOTE_MAX));
            let share = (SESSIONS_PER_WORK_CAP as usize).div_ceil(steps);
            let count = share.min(
                SESSIONS_PER_WORK_CAP as usize
                    - (index * share).min(SESSIONS_PER_WORK_CAP as usize),
            );
            step.sessions = vec!["0".repeat(36); count];
            step.session_choice = choice.clone();
            step.started_at = Some(1_794_465_204_971);
            step.ended_at = Some(1_794_465_204_971);
        }
        assert_eq!(work.session_ids().count(), SESSIONS_PER_WORK_CAP as usize);
        work.clamp();
        let units = serde_json::to_string(&work).unwrap().encode_utf16().count();
        assert!(units <= WORK_ROW_MAX, "{units}");
        assert!(
            work.sealed_row_units() <= WORK_ROW_MAX,
            "sealed {}",
            work.sealed_row_units()
        );
        assert_eq!(
            work.session_ids().count(),
            SESSIONS_PER_WORK_CAP as usize,
            "no session dropped"
        );
    }

    #[test]
    fn a_session_choice_falls_back_field_by_field_and_applies_to_a_config() {
        let call = SessionChoice {
            model: Some("call".into()),
            ..Default::default()
        };
        let step = SessionChoice {
            model: Some("step".into()),
            thinking: Some(crate::ReasoningLevel::High),
            fast: None,
        };
        let workspace = SessionChoice {
            thinking: Some(crate::ReasoningLevel::Low),
            fast: Some(true),
            ..Default::default()
        };
        let choice = call.or(&step).or(&workspace);
        assert_eq!(choice.model.as_deref(), Some("call"));
        assert_eq!(choice.thinking, Some(crate::ReasoningLevel::High));
        assert_eq!(choice.fast, Some(true));
        assert_eq!(choice.describe(), "call, high thinking, Fast mode");

        let mut options = serde_json::Map::new();
        options.insert("effort".into(), "x".into());
        let mut config = crate::ChatConfig {
            harness: crate::HarnessId::Pi,
            model: Some("chat".into()),
            reasoning: Some(crate::ReasoningLevel::Medium),
            model_options: options,
            sandbox: crate::SandboxLevel::WorkspaceWrite,
            computer_use: None,
        };
        choice.apply(&mut config);
        assert_eq!(config.model.as_deref(), Some("call"));
        assert_eq!(config.reasoning, Some(crate::ReasoningLevel::High));
        assert_eq!(
            serde_json::Value::Object(config.model_options.clone()),
            serde_json::json!({ "fast": true }),
            "the old model's options go; Fast mode is set"
        );
        assert_eq!(SessionChoice::of_config(&config), choice);

        // An empty choice changes nothing, and is left out of the row.
        let before = config.clone();
        SessionChoice::default().apply(&mut config);
        assert_eq!(config, before);
        let mut blank = SessionChoice {
            model: Some("  ".into()),
            ..Default::default()
        };
        blank.clamp();
        assert!(blank.is_empty());
    }

    #[test]
    fn session_choice_routes_cross_runtime_models_and_round_trips_of_config() {
        use crate::{ChatConfig, HarnessId, ReasoningLevel, RunRequest, SandboxLevel};

        let make_config = |harness: HarnessId, model: Option<&str>| {
            let mut model_options = serde_json::Map::new();
            model_options.insert("effort".into(), "stale".into());
            model_options.insert(FAST_MODEL_OPTION.into(), true.into());
            ChatConfig {
                harness,
                model: model.map(str::to_string),
                reasoning: Some(ReasoningLevel::Medium),
                model_options,
                sandbox: SandboxLevel::WorkspaceWrite,
                computer_use: None,
            }
        };

        // Antigravity -> GPT (Pi)
        let mut cfg = make_config(HarnessId::Antigravity, Some("gemini-4-neon"));
        SessionChoice {
            model: Some("openai-codex/gpt-6.3-astra".into()),
            thinking: Some(ReasoningLevel::XHigh),
            fast: None,
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::Pi);
        assert_eq!(cfg.model.as_deref(), Some("openai-codex/gpt-6.3-astra"));
        assert_eq!(cfg.reasoning, Some(ReasoningLevel::XHigh));
        assert_eq!(
            serde_json::Value::Object(cfg.model_options.clone()),
            serde_json::json!({ "fast": true }),
            "non-fast options cleared on cross-runtime model switch"
        );

        // Antigravity -> multi-segment Pi model (e.g. openrouter/openai/...)
        let mut cfg = make_config(HarnessId::Antigravity, Some("gemini-4-neon"));
        SessionChoice {
            model: Some("openrouter/openai/gpt-5".into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::Pi);
        assert_eq!(cfg.model.as_deref(), Some("openrouter/openai/gpt-5"));

        // Antigravity -> Claude subscription (`claude-bridge/*` stages onto Pi so
        // fresh rows stay controllable and doc_host::route_run promotes to ClaudeCode).
        let mut cfg = make_config(HarnessId::Antigravity, Some("gemini-4-neon"));
        SessionChoice {
            model: Some("claude-bridge/claude-opus-5-5".into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::Pi);
        assert_eq!(cfg.model.as_deref(), Some("claude-bridge/claude-opus-5-5"));
        assert!(!cfg.model_options.contains_key("effort"));

        // Antigravity -> Antigravity (prefixed same model keeps options; new model drops stale)
        let mut cfg = make_config(HarnessId::Antigravity, Some("gemini-4-neon"));
        SessionChoice {
            model: Some("antigravity/gemini-4-neon".into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::Antigravity);
        assert_eq!(cfg.model.as_deref(), Some("gemini-4-neon"));
        assert!(
            cfg.model_options.contains_key("effort"),
            "same harness and bare model keeps existing options"
        );

        let mut cfg = make_config(HarnessId::Antigravity, Some("gemini-4-neon"));
        SessionChoice {
            model: Some("antigravity/gemini-4-hydrogen".into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::Antigravity);
        assert_eq!(cfg.model.as_deref(), Some("gemini-4-hydrogen"));
        assert!(!cfg.model_options.contains_key("effort"));

        // Antigravity -> Antigravity (bare model id inherits base harness)
        let mut cfg = make_config(HarnessId::Antigravity, Some("gemini-4-neon"));
        SessionChoice {
            model: Some("gemini-4-hydrogen".into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::Antigravity);
        assert_eq!(cfg.model.as_deref(), Some("gemini-4-hydrogen"));

        // ClaudeCode -> GPT (Pi)
        let mut cfg = make_config(HarnessId::ClaudeCode, Some("claude-opus-5-5"));
        SessionChoice {
            model: Some("openai-codex/gpt-6.3-astra".into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::Pi);
        assert_eq!(cfg.model.as_deref(), Some("openai-codex/gpt-6.3-astra"));
        assert!(!cfg.model_options.contains_key("effort"));

        // ClaudeCode -> Claude (`claude-bridge/*` normalizes to Pi; bare keeps ClaudeCode)
        let mut cfg = make_config(HarnessId::ClaudeCode, Some("claude-sonnet-5-5"));
        SessionChoice {
            model: Some("claude-bridge/claude-opus-5-5".into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::Pi);
        assert_eq!(cfg.model.as_deref(), Some("claude-bridge/claude-opus-5-5"));

        let mut cfg = make_config(HarnessId::ClaudeCode, Some("claude-sonnet-5-5"));
        SessionChoice {
            model: Some("claude-opus-5-5".into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::ClaudeCode);
        assert_eq!(cfg.model.as_deref(), Some("claude-opus-5-5"));

        // Pi -> Antigravity
        let mut cfg = make_config(HarnessId::Pi, Some("openai-codex/gpt-6.3-astra"));
        SessionChoice {
            model: Some("antigravity/gemini-4-neon".into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::Antigravity);
        assert_eq!(cfg.model.as_deref(), Some("gemini-4-neon"));
        assert!(!cfg.model_options.contains_key("effort"));

        // Empty choice inherits Antigravity unchanged.
        let mut cfg = make_config(HarnessId::Antigravity, Some("gemini-4-neon"));
        let before = cfg.clone();
        SessionChoice::default().apply(&mut cfg);
        assert_eq!(cfg, before);

        // Mock harness is preserved for `mock/*`, but overridden by other providers.
        let mut cfg = make_config(HarnessId::Mock, Some("mock/a"));
        SessionChoice {
            model: Some("mock/b".into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::Mock);
        assert_eq!(cfg.model.as_deref(), Some("mock/b"));

        SessionChoice {
            model: Some("openai-codex/gpt-6.3-astra".into()),
            ..Default::default()
        }
        .apply(&mut cfg);
        assert_eq!(cfg.harness, HarnessId::Pi);
        assert_eq!(cfg.model.as_deref(), Some("openai-codex/gpt-6.3-astra"));

        // apply_to_run: harness None vs Some(Antigravity)
        let make_run = |harness: Option<HarnessId>, model: Option<&str>| RunRequest {
            prompt: "hi".into(),
            harness,
            model: model.map(str::to_string),
            reasoning: None,
            model_options: Default::default(),
            cwd: "/tmp".into(),
            sandbox: SandboxLevel::WorkspaceWrite,
            auto_approve: false,
            attachments: Vec::new(),
            pending_attachments: Vec::new(),
            resume: None,
            worktree: None,
        };

        // None + bare model keeps harness = None.
        let mut req = make_run(None, None);
        SessionChoice {
            model: Some("ws-model".into()),
            thinking: Some(ReasoningLevel::Low),
            fast: None,
        }
        .apply_to_run(&mut req);
        assert_eq!(req.harness, None);
        assert_eq!(req.model.as_deref(), Some("ws-model"));
        assert_eq!(req.reasoning, Some(ReasoningLevel::Low));

        // None + explicit provider sets harness.
        let mut req = make_run(None, None);
        SessionChoice {
            model: Some("openai-codex/gpt-6.3-astra".into()),
            ..Default::default()
        }
        .apply_to_run(&mut req);
        assert_eq!(req.harness, Some(HarnessId::Pi));
        assert_eq!(req.model.as_deref(), Some("openai-codex/gpt-6.3-astra"));

        let mut req = make_run(None, None);
        SessionChoice {
            model: Some("antigravity/gemini-4-neon".into()),
            ..Default::default()
        }
        .apply_to_run(&mut req);
        assert_eq!(req.harness, Some(HarnessId::Antigravity));
        assert_eq!(req.model.as_deref(), Some("gemini-4-neon"));

        // Some(Antigravity) + GPT switches harness to Some(Pi).
        let mut req = make_run(Some(HarnessId::Antigravity), Some("gemini-4-neon"));
        SessionChoice {
            model: Some("openai-codex/gpt-6.3-astra".into()),
            thinking: Some(ReasoningLevel::XHigh),
            fast: Some(true),
        }
        .apply_to_run(&mut req);
        assert_eq!(req.harness, Some(HarnessId::Pi));
        assert_eq!(req.model.as_deref(), Some("openai-codex/gpt-6.3-astra"));
        assert_eq!(req.reasoning, Some(ReasoningLevel::XHigh));
        assert_eq!(req.model_options.get(FAST_MODEL_OPTION), Some(&true.into()));

        // Some(Antigravity) + bare model keeps Some(Antigravity).
        let mut req = make_run(Some(HarnessId::Antigravity), Some("gemini-4-neon"));
        SessionChoice {
            model: Some("gemini-4-hydrogen".into()),
            ..Default::default()
        }
        .apply_to_run(&mut req);
        assert_eq!(req.harness, Some(HarnessId::Antigravity));
        assert_eq!(req.model.as_deref(), Some("gemini-4-hydrogen"));

        // Some(Antigravity) + empty choice keeps Some(Antigravity).
        let mut req = make_run(Some(HarnessId::Antigravity), Some("gemini-4-neon"));
        SessionChoice::default().apply_to_run(&mut req);
        assert_eq!(req.harness, Some(HarnessId::Antigravity));
        assert_eq!(req.model.as_deref(), Some("gemini-4-neon"));

        // of_config round-trips Antigravity and ClaudeCode with provider prefixes.
        let agy_cfg = make_config(HarnessId::Antigravity, Some("gemini-4-neon"));
        let agy_choice = SessionChoice::of_config(&agy_cfg);
        assert_eq!(
            agy_choice.model.as_deref(),
            Some("antigravity/gemini-4-neon")
        );
        let mut rebuilt = make_config(HarnessId::Pi, Some("openai-codex/gpt-6.3-astra"));
        agy_choice.apply(&mut rebuilt);
        assert_eq!(rebuilt.harness, HarnessId::Antigravity);
        assert_eq!(rebuilt.model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(SessionChoice::of_config(&rebuilt), agy_choice);

        // Already-prefixed Antigravity config does not double-prefix.
        let agy_prefixed = make_config(HarnessId::Antigravity, Some("antigravity/gemini-4-neon"));
        assert_eq!(
            SessionChoice::of_config(&agy_prefixed).model.as_deref(),
            Some("antigravity/gemini-4-neon")
        );

        // Native Claude bare model gets `claude-bridge/` prefix.
        let cc_cfg = make_config(HarnessId::ClaudeCode, Some("claude-opus-5-5"));
        let cc_choice = SessionChoice::of_config(&cc_cfg);
        assert_eq!(
            cc_choice.model.as_deref(),
            Some("claude-bridge/claude-opus-5-5")
        );
        let mut cc_rebuilt = make_config(HarnessId::Antigravity, Some("gemini-4-neon"));
        cc_choice.apply(&mut cc_rebuilt);
        assert_eq!(cc_rebuilt.harness, HarnessId::Pi);
        assert_eq!(
            cc_rebuilt.model.as_deref(),
            Some("claude-bridge/claude-opus-5-5")
        );

        // Empty / blank model yields None for Antigravity and ClaudeCode too.
        assert_eq!(
            SessionChoice::of_config(&make_config(HarnessId::Antigravity, None)).model,
            None
        );
        assert_eq!(
            SessionChoice::of_config(&make_config(HarnessId::ClaudeCode, Some("  "))).model,
            None
        );
    }

    #[test]
    fn plan_levels_read_old_rows_and_round_trip() {
        use crate::SandboxLevel;
        // A row and settings from before levels: workspace-write, nothing
        // applied beyond it, and nothing new written back.
        let old: BotWork = serde_json::from_value(serde_json::json!({
            "id": "w", "botId": "b", "title": "t", "state": "running",
            "chatId": "c", "createdAt": 0,
        }))
        .unwrap();
        assert_eq!(old.effective_level(), SandboxLevel::WorkspaceWrite);
        assert_eq!(old.level_in_effect(), SandboxLevel::WorkspaceWrite);
        let json = serde_json::to_value(&old).unwrap();
        for key in ["level", "proposedLevel", "levelQuote", "appliedLevel"] {
            assert!(json.get(key).is_none(), "{key} left out");
        }
        let settings: PlanSettings =
            serde_json::from_value(serde_json::json!({ "timeLimitMinutes": 60 })).unwrap();
        assert_eq!(settings.level(), SandboxLevel::WorkspaceWrite);

        // The owner's choice wins over the proposal; both over the default.
        let mut work = old.clone();
        work.proposed_level = Some(SandboxLevel::ReadOnly);
        assert_eq!(work.effective_level(), SandboxLevel::ReadOnly);
        work.level = Some(SandboxLevel::DangerFullAccess);
        assert_eq!(work.effective_level(), SandboxLevel::DangerFullAccess);
        work.level_quote = Some("q".repeat(LEVEL_QUOTE_MAX * 2));
        work.applied_level = Some(SandboxLevel::DangerFullAccess);
        work.clamp();
        assert_eq!(
            work.level_quote.as_deref().map(|q| q.chars().count()),
            Some(LEVEL_QUOTE_MAX)
        );
        let json = serde_json::to_value(&work).unwrap();
        assert_eq!(json["level"], "danger-full-access");
        assert_eq!(json["proposedLevel"], "read-only");
        assert_eq!(json["appliedLevel"], "danger-full-access");
        assert_eq!(serde_json::from_value::<BotWork>(json).unwrap(), work);
        // Only an owner device writes the choice.
        assert!(BotWork::OWNER_FIELDS.contains(&"level"));
        for host in ["proposedLevel", "levelQuote", "appliedLevel"] {
            assert!(!BotWork::OWNER_FIELDS.contains(&host), "{host}");
        }
        // An activity line from a newer engine still reads.
        let kind: ActivityKind = serde_json::from_value("planLevelChanged".into()).unwrap();
        assert_eq!(kind.group(), ActivityGroup::Plans);
        assert_eq!(
            SandboxLevel::parse("full-access"),
            Some(SandboxLevel::DangerFullAccess)
        );
        assert!(SandboxLevel::DangerFullAccess.above(SandboxLevel::WorkspaceWrite));
        assert!(!SandboxLevel::ReadOnly.above(SandboxLevel::ReadOnly));
    }

    #[test]
    fn plan_settings_default_and_stay_in_bounds() {
        let plans = PlanSettings::default();
        assert_eq!(plans.time_limit_minutes(), 240);
        assert_eq!(plans.running_max(), MAX_RUNNING_WORK);
        assert_eq!(plans.sessions_max(), MAX_SESSIONS_PER_WORK);
        assert!(plans.validate().is_ok() && plans.is_default());
        let wild = PlanSettings {
            time_limit_minutes: Some(1),
            running_max: Some(0),
            sessions_max: Some(99),
            level: None,
        };
        assert!(wild.validate().is_err());
        assert_eq!(wild.time_limit_minutes(), PLAN_TIME_LIMIT_MIN_MINUTES);
        assert_eq!(wild.running_max(), 1);
        assert_eq!(wild.sessions_max(), SESSIONS_PER_WORK_CAP as usize);
        assert_eq!(
            serde_json::to_value(PlanSettings {
                time_limit_minutes: Some(480),
                ..Default::default()
            })
            .unwrap(),
            serde_json::json!({ "timeLimitMinutes": 480 })
        );
        assert_eq!(plans.level(), crate::SandboxLevel::WorkspaceWrite);
        assert_eq!(
            serde_json::to_value(PlanSettings {
                level: Some(crate::SandboxLevel::DangerFullAccess),
                ..Default::default()
            })
            .unwrap(),
            serde_json::json!({ "level": "danger-full-access" })
        );
        assert_eq!(describe_minutes(240), "4 hours");
        assert_eq!(describe_minutes(90), "1 hour 30 minutes");
        assert_eq!(describe_minutes(1), "1 minute");
    }

    #[test]
    fn a_run_note_belongs_to_its_request() {
        let mut routine: BotRoutine = serde_json::from_value(serde_json::json!({
            "id": "r", "botId": "b", "name": "n", "prompt": "p",
            "createdAt": 0, "updatedAt": 0,
            "runRequestedAt": 5, "runNote": { "at": 5, "text": " only web " },
        }))
        .unwrap();
        assert_eq!(routine.note_for(Some(5)), Some("only web"));
        routine.run_requested_at = Some(9);
        assert_eq!(
            routine.note_for(Some(9)),
            None,
            "a later request without one"
        );
    }

    /// One step may take the whole details budget. Every other text at its
    /// cap and made of quotes (two units each in JSON), on a plan that ran
    /// to its end: the row still fits. A detail of quotes, newlines and
    /// backslashes costs a proposal none of its characters.
    #[test]
    fn one_step_may_carry_every_detail_character() {
        let id = "0".repeat(36);
        let at = Some(1_794_465_204_971);
        let choice = SessionChoice {
            model: Some("m".repeat(MODEL_ID_MAX)),
            thinking: Some(crate::ReasoningLevel::XHigh),
            fast: Some(true),
        };
        let q = |max: usize| "\"".repeat(max);
        let ended = |detail: &str| BotWork {
            steered: Vec::new(),
            id: id.clone(),
            bot_id: id.clone(),
            kind: WorkKind::Orchestrate,
            context_entry_id: None,
            worktree: None,
            title: q(TITLE_MAX),
            instruction: q(INSTRUCTION_MAX),
            summary: Some(q(DETAIL_MAX)),
            steps: vec![WorkStep {
                id: "1".into(),
                title: q(STEP_TITLE_MAX),
                project: Some(id.clone()),
                detail: Some(detail.into()),
                state: StepState::Done,
                sessions: vec![id.clone(); STEP_SESSIONS_MAX],
                note: Some(q(STEP_NOTE_MAX)),
                started_at: at,
                ended_at: at,
                session_choice: choice.clone(),
            }],
            state: WorkState::Done,
            chat_id: id.clone(),
            tool_call_id: Some(id.clone()),
            thread_chat_id: Some(id.clone()),
            created_at: 1_794_465_204_971,
            started_at: at,
            ended_at: at,
            result: Some(q(RESULT_MAX)),
            decision: Some(PlanDecision {
                approve: true,
                at: 1_794_465_204_971,
            }),
            stop_requested_at: at,
            notify: true,
            time_limit_minutes: Some(PLAN_TIME_LIMIT_MAX_MINUTES),
            time_added_minutes: Some(PLAN_TIME_ADDED_MAX_MINUTES),
            warned_at: at,
            coordinator_choice: choice.clone(),
            body_rev: None,
            result_rev: None,
            level: None,
            proposed_level: None,
            level_quote: None,
            applied_level: None,
            last_seen_at: None,
        };
        // The proposal as the engine stores it: nothing has run yet.
        let proposed = |detail: &str| {
            let mut work = ended(detail);
            work.state = WorkState::Proposed;
            work.started_at = None;
            work.ended_at = None;
            work.result = None;
            work.decision = None;
            work.stop_requested_at = None;
            work.time_added_minutes = None;
            work.warned_at = None;
            let step = &mut work.steps[0];
            step.state = StepState::Pending;
            step.sessions.clear();
            step.note = None;
            step.started_at = None;
            step.ended_at = None;
            work
        };
        // One ASCII step detail at `PLAN_DETAILS_MAX` with normal ASCII fields
        // keeps every detail character even under E2E sealed accounting.
        let ascii_detail = "d".repeat(PLAN_DETAILS_MAX);
        let mut ascii_work = proposed(&ascii_detail);
        ascii_work.title = "t".repeat(TITLE_MAX);
        ascii_work.instruction = "i".repeat(INSTRUCTION_MAX);
        ascii_work.summary = Some("s".repeat(DETAIL_MAX));
        ascii_work.steps[0].title = "x".repeat(STEP_TITLE_MAX);
        ascii_work.clamp();
        assert!(ascii_work.sealed_row_units() <= WORK_ROW_MAX);
        assert_eq!(
            ascii_work.steps[0].detail.as_deref(),
            Some(ascii_detail.as_str())
        );

        // `PLAN_DETAILS_MAX` characters of `unit`, between letters so that
        // clamp's trim takes none of them.
        let detail = |unit: &str| {
            let fill: String = unit.chars().cycle().take(PLAN_DETAILS_MAX - 2).collect();
            format!("d{fill}d")
        };
        for unit in ["\"", "\n", "\"\n\\\t"] {
            let detail = detail(unit);
            assert_eq!(detail.chars().count(), PLAN_DETAILS_MAX);
            // Escaped text + all-quote other fields exceeds the sealed row
            // budget: `fit_row` trims only as much as needed.
            let mut work = proposed(&detail);
            work.clamp();
            let units = work.sealed_row_units();
            assert!(units <= WORK_ROW_MAX, "{unit:?}: {units}");
            assert!(
                units > WORK_ROW_MAX - 40,
                "{unit:?}: cut too much ({units})"
            );
            // Ended, with every field filled in: `result` gives way first
            // (all the way down to `"…"`), then `detail`.
            let mut work = ended(&detail);
            work.clamp();
            let units = work.sealed_row_units();
            assert!(units <= WORK_ROW_MAX, "{unit:?} ended: {units}");
            assert!(
                units > WORK_ROW_MAX - 40,
                "{unit:?}: cut too much ({units})"
            );
            assert_eq!(work.result.as_deref(), Some("…"));
            assert!(work.steps[0].detail.as_ref().unwrap().ends_with('…'));
        }
        // Control characters escape to six bytes each (`\u0001`): more than
        // the sealed row holds, so the detail gives way cleanly without
        // over-cutting.
        let control = detail("\u{1}");
        for mut work in [proposed(&control), ended(&control)] {
            work.clamp();
            let units = work.sealed_row_units();
            assert!(units <= WORK_ROW_MAX, "control characters: {units}");
            assert!(units > WORK_ROW_MAX - 40, "cut too much ({units})");
        }
    }

    #[test]
    fn a_plan_within_its_caps_is_stored_whole() {
        let step = |detail: &str| WorkStep {
            id: "1".into(),
            title: "t".repeat(STEP_TITLE_MAX),
            project: None,
            detail: Some(detail.into()),
            state: StepState::Pending,
            sessions: vec![],
            note: None,
            started_at: None,
            ended_at: None,
            session_choice: Default::default(),
        };
        let mut work = BotWork {
            steered: Vec::new(),
            id: "w".into(),
            bot_id: "b".into(),
            kind: WorkKind::Orchestrate,
            context_entry_id: None,
            worktree: None,
            title: "t".repeat(TITLE_MAX),
            instruction: "i".repeat(INSTRUCTION_MAX),
            summary: Some("s".repeat(DETAIL_MAX)),
            steps: vec![
                step(&"a".repeat(1_500)),
                step(&"b".repeat(1_500)),
                step(&"d".repeat(PLAN_DETAILS_MAX - 3_000)),
            ],
            state: WorkState::Proposed,
            chat_id: "c".into(),
            tool_call_id: None,
            thread_chat_id: None,
            created_at: 0,
            started_at: None,
            ended_at: None,
            result: None,
            decision: None,
            stop_requested_at: None,
            notify: false,
            time_limit_minutes: None,
            time_added_minutes: None,
            warned_at: None,
            coordinator_choice: Default::default(),
            body_rev: None,
            result_rev: None,
            level: None,
            proposed_level: None,
            level_quote: None,
            applied_level: None,
            last_seen_at: None,
        };
        let before = work.clone();
        work.clamp();
        assert!(work.sealed_row_units() <= WORK_ROW_MAX);
        assert_eq!(work, before, "nothing within the sealed caps is cut");
    }

    #[test]
    fn sealed_clamping_converges_for_cjk_emoji_escapes_and_legacy_stuck_rows() {
        let make_work = |detail: String, instruction: String, result: Option<String>| BotWork {
            steered: vec!["s".repeat(36); 2],
            id: "00000000-0000-0000-0000-000000000042".into(),
            bot_id: "00000000-0000-0000-0000-000000000001".into(),
            kind: WorkKind::Delegate,
            context_entry_id: Some("entry-1".into()),
            worktree: Some(true),
            title: "更新示例文档页面结构并补充多端演示与回归验证".into(),
            instruction,
            summary: Some("更新示例文档结构并补充交互演示与测试覆盖。".into()),
            steps: vec![WorkStep {
                id: "1".into(),
                title: "更新示例文档".into(),
                project: Some("space-1".into()),
                detail: Some(detail),
                state: StepState::Done,
                sessions: vec!["00000000-0000-0000-0000-000000000099".into()],
                note: Some("已完成构建与回归检查".into()),
                started_at: Some(1_798_700_000_000),
                ended_at: Some(1_798_701_000_000),
                session_choice: Default::default(),
            }],
            state: WorkState::Done,
            chat_id: "topic-1".into(),
            tool_call_id: Some("tc-1".into()),
            thread_chat_id: None,
            created_at: 1_798_700_000_000,
            started_at: Some(1_798_700_000_000),
            ended_at: Some(1_798_701_000_000),
            result,
            decision: Some(PlanDecision {
                approve: true,
                at: 1_798_700_000_000,
            }),
            stop_requested_at: None,
            notify: true,
            time_limit_minutes: Some(60),
            time_added_minutes: None,
            warned_at: None,
            coordinator_choice: Default::default(),
            body_rev: None,
            result_rev: Some("0123456789abcdef".into()),
            level: None,
            proposed_level: Some(SandboxLevel::WorkspaceWrite),
            level_quote: None,
            applied_level: Some(SandboxLevel::WorkspaceWrite),
            last_seen_at: None,
        };

        // Reproduces the production stuck-row shape: ~4,000 CJK detail + ~2,000 CJK result.
        let mut legacy = make_work(
            "官".repeat(4_000),
            "重".repeat(800),
            Some("完".repeat(2_000)),
        );
        assert!(legacy.sealed_row_units() > WORK_ROW_MAX);
        legacy.clamp();
        assert!(
            legacy.sealed_row_units() <= WORK_ROW_MAX,
            "sealed units {}",
            legacy.sealed_row_units()
        );
        // Priority: result shrank first (down to "…"), then detail shrank to fit;
        // instruction stayed intact because detail gave enough room.
        assert_eq!(legacy.result.as_deref(), Some("…"));
        assert!(legacy.steps[0].detail.as_deref().unwrap().ends_with('…'));
        assert_eq!(legacy.instruction, "重".repeat(800));

        // Mixed CJK + 4-byte emoji + escaped JSON characters.
        let mixed_unit = "你好🚀\"\\\n\u{0007}";
        let mixed_detail: String = mixed_unit.chars().cycle().take(3_500).collect();
        let mixed_instruction: String = mixed_unit.chars().cycle().take(1_500).collect();
        let mixed_result: String = mixed_unit.chars().cycle().take(2_000).collect();
        let mut mixed = make_work(mixed_detail, mixed_instruction, Some(mixed_result));
        mixed.clamp();
        assert!(
            mixed.sealed_row_units() <= WORK_ROW_MAX,
            "mixed sealed units {}",
            mixed.sealed_row_units()
        );
        assert!(
            mixed.sealed_row_units() > WORK_ROW_MAX - 64,
            "tight fit: {}",
            mixed.sealed_row_units()
        );

        // When result and details alone aren't enough, instruction gives way next,
        // then summary/note as backstop.
        let mut heavy_instruction =
            make_work("短".into(), "指".repeat(1_500), Some("果".repeat(2_000)));
        heavy_instruction.summary = Some("摘".repeat(400));
        heavy_instruction.steps = (0..PLAN_STEPS_MAX)
            .map(|i| WorkStep {
                id: i.to_string(),
                title: "步".repeat(STEP_TITLE_MAX),
                project: None,
                detail: Some("细".repeat(400)),
                state: StepState::Done,
                sessions: vec![],
                note: Some("注".repeat(STEP_NOTE_MAX)),
                started_at: Some(1),
                ended_at: Some(2),
                session_choice: Default::default(),
            })
            .collect();
        heavy_instruction.clamp();
        assert!(
            heavy_instruction.sealed_row_units() <= WORK_ROW_MAX,
            "heavy sealed units {}",
            heavy_instruction.sealed_row_units()
        );
    }

    #[test]
    fn bot_exchange_clamp_fits_sealed_row_budget() {
        let mut exchange = BotExchange {
            id: "ex-1".into(),
            bot_id: "bot-1".into(),
            connection_id: "conn-1".into(),
            direction: ExchangeDirection::Incoming,
            question: "问".repeat(ANSWER_MAX / 2),
            answer: Some("答".repeat(ANSWER_MAX)),
            state: ExchangeState::Answered,
            asked_at: 1,
            answered_at: Some(2),
            review: None,
        };
        assert!(exchange.sealed_host_row_units() > WORK_ROW_MAX);
        exchange.clamp();
        assert!(
            exchange.sealed_host_row_units() <= WORK_ROW_MAX,
            "sealed {}",
            exchange.sealed_host_row_units()
        );
        assert!(exchange.answer.as_deref().unwrap().ends_with('…'));

        // Even pure ASCII at both caps (4,000 + 8,000) exceeds 14 KiB once sealed.
        let mut ascii = BotExchange {
            question: "q".repeat(ANSWER_MAX / 2),
            answer: Some("a".repeat(ANSWER_MAX)),
            ..exchange
        };
        assert!(ascii.sealed_host_row_units() > WORK_ROW_MAX);
        ascii.clamp();
        assert!(ascii.sealed_host_row_units() <= WORK_ROW_MAX);
        assert_eq!(
            ascii.question.len(),
            ANSWER_MAX / 2,
            "answer shrinks before question"
        );
        assert!(ascii.answer.as_deref().unwrap().ends_with('…'));
    }

    #[test]
    fn an_ended_plan_closes_the_steps_it_left_open() {
        let step = |state: StepState| WorkStep {
            id: "1".into(),
            title: "s".into(),
            project: None,
            detail: None,
            state,
            sessions: vec![],
            note: None,
            started_at: Some(10),
            ended_at: None,
            session_choice: Default::default(),
        };
        let work = |state: WorkState| BotWork {
            steered: Vec::new(),
            id: "w".into(),
            bot_id: "b".into(),
            kind: WorkKind::Orchestrate,
            context_entry_id: None,
            worktree: None,
            title: "w".into(),
            instruction: String::new(),
            summary: None,
            steps: vec![
                step(StepState::Done),
                step(StepState::Running),
                step(StepState::Asking),
                step(StepState::Pending),
            ],
            state,
            chat_id: "c".into(),
            tool_call_id: None,
            thread_chat_id: None,
            created_at: 0,
            started_at: Some(5),
            ended_at: Some(90),
            result: None,
            decision: None,
            stop_requested_at: None,
            notify: false,
            time_limit_minutes: None,
            time_added_minutes: None,
            warned_at: None,
            coordinator_choice: Default::default(),
            body_rev: None,
            result_rev: None,
            level: None,
            proposed_level: None,
            level_quote: None,
            applied_level: None,
            last_seen_at: None,
        };
        let states = |w: &BotWork| w.steps.iter().map(|s| s.state).collect::<Vec<_>>();
        use StepState::{Asking, Done, Failed, Pending, Running, Skipped};

        let mut running = work(WorkState::Running);
        assert!(!running.close_steps(100), "a live plan keeps its steps");
        assert_eq!(states(&running), [Done, Running, Asking, Pending]);

        let mut done = work(WorkState::Done);
        assert!(done.close_steps(100));
        assert_eq!(states(&done), [Done, Done, Done, Skipped]);
        assert_eq!(done.steps[0].ended_at, None, "a closed step is left alone");
        assert_eq!(done.steps[1].ended_at, Some(90), "it ended with its plan");
        assert!(!done.close_steps(100), "nothing left to close");

        let mut failed = work(WorkState::Failed);
        failed.close_steps(100);
        assert_eq!(states(&failed), [Done, Failed, Failed, Skipped]);

        let mut stopped = work(WorkState::Stopped);
        stopped.close_steps(100);
        assert_eq!(states(&stopped), [Done, Skipped, Skipped, Skipped]);

        let mut cancelled = work(WorkState::Cancelled);
        assert!(!cancelled.close_steps(100), "it never ran");
        assert_eq!(states(&cancelled), [Done, Running, Asking, Pending]);
    }

    #[test]
    fn needs_you_orders_by_urgency() {
        let mut records = BotRecords::default();
        let step = |sessions: Vec<&str>| WorkStep {
            id: "1".into(),
            title: "s".into(),
            project: None,
            detail: None,
            state: StepState::Running,
            sessions: sessions.into_iter().map(Into::into).collect(),
            note: None,
            started_at: None,
            ended_at: None,
            session_choice: Default::default(),
        };
        let work = |id: &str, state: WorkState, sessions: Vec<&str>| BotWork {
            steered: Vec::new(),
            id: id.into(),
            bot_id: "b".into(),
            kind: WorkKind::Orchestrate,
            context_entry_id: None,
            worktree: None,
            title: id.into(),
            instruction: String::new(),
            summary: None,
            steps: vec![step(sessions)],
            state,
            chat_id: "c".into(),
            tool_call_id: None,
            thread_chat_id: None,
            created_at: 0,
            started_at: None,
            ended_at: None,
            result: None,
            decision: None,
            stop_requested_at: None,
            notify: false,
            time_limit_minutes: None,
            time_added_minutes: None,
            warned_at: None,
            coordinator_choice: Default::default(),
            body_rev: None,
            result_rev: None,
            level: None,
            proposed_level: None,
            level_quote: None,
            applied_level: None,
            last_seen_at: None,
        };
        records.work = vec![
            work("plan", WorkState::Proposed, vec![]),
            work("run", WorkState::Running, vec!["s1", "s2"]),
            work("other-bot", WorkState::Proposed, vec![]),
            work("ended", WorkState::Done, vec!["s3"]),
        ];
        records.work[2].bot_id = "x".into();
        records.approvals = vec![BotApproval {
            id: "a".into(),
            bot_id: "b".into(),
            thread_chat_id: "t".into(),
            work_id: None,
            action: "Start".into(),
            reason: "Peer".into(),
            created_at: 0,
            state: ApprovalState::Pending,
            decision: None,
        }];
        let items = records.needs_you("b", |chat| chat == "s2" || chat == "s3");
        assert_eq!(
            items,
            vec![
                NeedsYou::Approval("a".into()),
                NeedsYou::Asking {
                    chat_id: "s2".into(),
                    work_id: Some("run".into())
                },
                NeedsYou::Asking {
                    chat_id: "s3".into(),
                    work_id: Some("ended".into())
                },
                NeedsYou::Plan("plan".into()),
            ]
        );
        assert_eq!(records.started_by("s1").unwrap().0.id, "run");
    }

    /// The plan-asks misses (docs/design/plan-asks.md) are gone: a plan's
    /// question is one open in a step session, a session it steered, or
    /// any child chat under one, and it does not age out with the row.
    /// (1) a question in a subagent's child chat under a step session is
    /// listed under the step session; (2) a step session whose row stopped
    /// being refreshed (its run ended with a forwarded question held, its
    /// host offline) is listed, offline when its device is; the step reads
    /// Asking on the same rule. Every case: `tests/vectors/plan_asks_vectors.rs`.
    #[test]
    fn plan_questions_outside_fresh_step_rows_are_needs_you() {
        use crate::view::{ChatLink, ChatTree, PlanQuestion, plan_question};
        let mut records = BotRecords::default();
        let work: BotWork = serde_json::from_value(serde_json::json!({
            "id": "w", "botId": "b", "title": "Plan", "instruction": "",
            "state": "running", "chatId": "c", "createdAt": 0,
            "steps": [{ "id": "1", "title": "Step", "state": "running",
                         "sessions": ["step-session"] }]
        }))
        .unwrap();
        records.work = vec![work];
        let now = Utc::now();
        let row = |chat: &str, status, age_ms: i64, asking: bool| crate::Session {
            chat_id: chat.into(),
            device_id: "host".into(),
            status,
            started_at: None,
            updated_at: now - Duration::milliseconds(age_ms),
            subagents: Vec::new(),
            context_usage: None,
            throughput: None,
            recovery: None,
            progress: None,
            notice: None,
            asking: asking.then(|| crate::SessionAsk {
                request_id: format!("r-{chat}"),
                asked_at: 0,
                permission: None,
                tone: None,
                asked_by: None,
                from_chat_id: None,
                goal: None,
            }),
        };
        let tree = ChatTree::new([
            ChatLink {
                id: "step-session",
                parent_chat_id: None,
                archived: false,
            },
            ChatLink {
                id: "child-of-step-session",
                parent_chat_id: Some("step-session"),
                archived: false,
            },
        ]);
        let item = vec![NeedsYou::Asking {
            chat_id: "step-session".into(),
            work_id: Some("w".into()),
        }];

        // (1) The subagent's child chat asks; the step session itself not.
        let rows = [
            row("step-session", crate::SessionStatus::Idle, 600_000, false),
            row(
                "child-of-step-session",
                crate::SessionStatus::AwaitingInput,
                5_000,
                true,
            ),
        ];
        let q = |chat: &str| {
            plan_question(
                &tree,
                chat,
                |id| rows.iter().find(|r| r.chat_id == id),
                |_| true,
                now,
            )
        };
        assert_eq!(records.needs_you("b", |c| q(c).is_some()), item);
        assert_eq!(
            q("step-session"),
            Some(PlanQuestion {
                chat_id: "child-of-step-session".into(),
                offline: false
            })
        );
        assert_eq!(
            records.work[0].settled_steps(|c| q(c).is_some()),
            vec![StepState::Asking]
        );

        // (2) The step session's row is 46 s old (and its device offline);
        // its question is still open.
        let rows = [row(
            "step-session",
            crate::SessionStatus::AwaitingInput,
            46_000,
            true,
        )];
        let q = |chat: &str| {
            plan_question(
                &tree,
                chat,
                |id| rows.iter().find(|r| r.chat_id == id),
                |_| false,
                now,
            )
        };
        assert_eq!(records.needs_you("b", |c| q(c).is_some()), item);
        assert!(q("step-session").unwrap().offline);
    }

    #[test]
    fn steered_sessions_are_plan_chats_but_not_started_ones() {
        let work: BotWork = serde_json::from_value(serde_json::json!({
            "id": "w", "botId": "b", "title": "Plan", "chatId": "c", "createdAt": 0,
            "state": "running", "steered": ["x", "s1"],
            "steps": [
                { "id": "1", "title": "A", "state": "done", "sessions": ["s1"] },
                { "id": "2", "title": "B", "state": "running" },
                { "id": "3", "title": "C", "state": "pending" }
            ]
        }))
        .unwrap();
        assert_eq!(work.plan_chat_ids(), vec!["s1", "x"]);
        assert_eq!(work.session_ids().collect::<Vec<_>>(), vec!["s1"]);
        assert_eq!(
            work.settled_steps(|c| c == "x"),
            vec![StepState::Done, StepState::Asking, StepState::Pending]
        );
        assert_eq!(
            work.settled_steps(|_| false),
            vec![StepState::Done, StepState::Running, StepState::Pending]
        );
        let back: BotWork = serde_json::from_value(serde_json::to_value(&work).unwrap()).unwrap();
        assert_eq!(back.steered, work.steered);
    }

    #[test]
    fn a_routine_session_needs_the_owner_while_it_asks_whatever_its_run_did() {
        let mut routine: BotRoutine = serde_json::from_value(serde_json::json!({
            "id": "r", "botId": "b", "name": "Cleanup", "prompt": "Clean",
            "createdAt": 0, "updatedAt": 0,
            "lastRun": { "at": 1, "outcome": "running", "chatId": "routine-chat" }
        }))
        .unwrap();
        let mut records = BotRecords {
            routines: vec![routine.clone()],
            ..Default::default()
        };
        assert_eq!(
            records.needs_you("b", |id| id == "routine-chat"),
            vec![NeedsYou::Asking {
                chat_id: "routine-chat".into(),
                work_id: None
            }]
        );
        assert!(records.needs_you("other", |_| true).is_empty());
        assert!(records.needs_you("b", |_| false).is_empty());
        // What it asks outlives its run (a goal stays blocked after it,
        // docs/design/commands.md §16): listed while it asks, gone once not.
        for outcome in [RunOutcome::Done, RunOutcome::Failed, RunOutcome::Skipped] {
            routine.last_run.as_mut().unwrap().outcome = outcome;
            records.routines = vec![routine.clone()];
            assert_eq!(
                records.needs_you("b", |id| id == "routine-chat"),
                vec![NeedsYou::Asking {
                    chat_id: "routine-chat".into(),
                    work_id: None
                }],
                "{outcome:?}"
            );
            assert!(records.needs_you("b", |_| false).is_empty());
        }
        // Its standing thread and its latest Run now's session count too,
        // each once, the last run's first.
        routine.thread_chat_id = Some("routine-chat".into());
        routine.manual_chat_id = Some("manual-chat".into());
        records.routines = vec![routine.clone()];
        assert_eq!(routine.session_ids(), vec!["routine-chat", "manual-chat"]);
        assert_eq!(
            records.needs_you("b", |_| true),
            vec![
                NeedsYou::Asking {
                    chat_id: "routine-chat".into(),
                    work_id: None
                },
                NeedsYou::Asking {
                    chat_id: "manual-chat".into(),
                    work_id: None
                },
            ]
        );
    }

    #[test]
    fn shortcuts_read_back_in_order_and_fill_their_blank() {
        let shortcut: BotShortcut = serde_json::from_value(serde_json::json!({
            "id": "s1", "botId": "b1", "label": "Fix tests", "icon": "test-tube",
            "request": "Start a session in invoice-demo to fix the tests. {input}",
            "createdAt": 1, "updatedAt": 1,
        }))
        .unwrap();
        assert!(shortcut.validate().is_ok());
        assert!(shortcut.wants_input());
        assert_eq!(
            shortcut.request_with("  Focus on tax. "),
            "Start a session in invoice-demo to fix the tests. Focus on tax."
        );
        let mut odd = shortcut.clone();
        odd.icon = Some("unicorn".into());
        odd.clamp();
        assert_eq!(odd.icon, None, "only the app's icons");
        odd.request = " ".into();
        assert!(odd.validate().is_err());

        let mut records = BotRecords::default();
        for (id, order, bot) in [
            ("c", 2, "b1"),
            ("a", 0, "b1"),
            ("x", 0, "b2"),
            ("b", 1, "b1"),
        ] {
            let mut s = shortcut.clone();
            s.id = id.into();
            s.order = order;
            s.bot_id = bot.into();
            records.shortcuts.push(s);
        }
        let ids: Vec<&str> = records
            .shortcuts_of("b1")
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(ids, ["a", "b", "c"]);
    }

    #[test]
    fn an_empty_blank_drops_out_and_the_text_around_it_closes_up() {
        let with = |request: &str, input: &str| {
            let s: BotShortcut = serde_json::from_value(serde_json::json!({
                "id": "s", "botId": "b", "label": "x", "request": request,
                "createdAt": 1, "updatedAt": 1,
            }))
            .unwrap();
            s.request_with(input)
        };
        let cases = [
            (
                "Create a PR from branch {input} to main.",
                "",
                "Create a PR from branch to main.",
            ),
            ("Fix the tests. {input}", "  ", "Fix the tests."),
            // A leading blank takes its orphaned punctuation with it.
            ("{input}, please review", "", "please review"),
            ("Review the branch {input}.", "", "Review the branch."),
            ("Check {input} , then {input}  ship", "", "Check, then ship"),
            ("Before, {input}, after", "", "Before, after"),
            ("Fix it:\t{input}\nThen ship.", "", "Fix it:\nThen ship."),
            // A blank alone on its line takes the line; other lines stay.
            (
                "Line one\n{input}\nLine two\n\nLine  three",
                "",
                "Line one\nLine two\n\nLine  three",
            ),
            ("Explain{input}simply", "", "Explainsimply"),
            ("请修复{input}，然后测试", "", "请修复，然后测试"),
            ("{input}", "", ""),
            // Without a blank, or with text, nothing is tidied.
            ("  What's  stuck?  ", "", "  What's  stuck?  "),
            (
                "Create a PR from branch {input} to main.",
                " dev ",
                "Create a PR from branch dev to main.",
            ),
            ("{input}, please review", "This", "This, please review"),
            ("Fix  {input} ,then", "x", "Fix  x ,then"),
        ];
        for (request, input, sent) in cases {
            assert_eq!(with(request, input), sent, "{request:?} + {input:?}");
        }
    }
}
