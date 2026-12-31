//! The engine side of the native Claude runtime's fork and handoff
//! (docs/design/runtimes.md §8, §9).
//!
//! Per-chat runtime state, host-local (`<device root>/native-runtime/
//! <chat>.json`, never synced: session ids and cwds are this host's):
//!
//! - `pendingFork`: a fork or in-place edit of a native chat that has not run
//!   yet. Its first run resumes `parentSession` with `forkSession: true`, cut
//!   at `resumeSessionAt` (the CC uuid of the last assistant entry kept, read
//!   from the parent's transcript, [`cypher_harness::claude::transcript`]).
//!   The fork's own session id arrives with its `SessionStarted` and replaces
//!   the parent's on the row; the pending fork is dropped then.
//! - `sessions`: the session each runtime last had in this chat, kept when
//!   the chat leaves that runtime (a model switch, §8), with the doc length
//!   at that moment. Switching back resumes it when the doc still starts with
//!   what that session saw, and hands off only the entries since.
//! - `pendingHandoff`: the next run on `to` is prefixed with a brief of the
//!   doc entries from `since` on (hidden context; the transcript shows the
//!   prompt as typed), and the chat's notice says where it continues.
//!
//! The brief (D7) is verbatim: user messages and answers as written, tool
//! calls as their one-line chips, the live plan and open questions. When it
//! exceeds [`BRIEF_BUDGET`] the older turns go to a model summary
//! ([`HandoffSummarizer`], the Context recovery model) and the latest turns
//! stay verbatim; without a summarizer the older turns are left out and
//! counted.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use cypher_doc::{MessagePart, MessageRole, SessionMessageEntry};
use cypher_proto::{HarnessId, ToolCall};
use serde::{Deserialize, Serialize};

use crate::util::lock;

/// The runtime keys of [`ChatRuntimeState::sessions`].
pub const RUNTIME_PI: &str = "pi";
pub const RUNTIME_CLAUDE: &str = cypher_proto::CLAUDE_SDK_RUNTIME;
/// An Antigravity chat's runtime key (docs/design/antigravity.md), also
/// the chat row's `runtime` marker once it has moved there.
pub const RUNTIME_AGY: &str = "antigravity";

/// The runtime key ([`ChatRuntimeState::sessions`]) a harness runs as.
pub fn runtime_key(harness: HarnessId) -> &'static str {
    match harness {
        HarnessId::ClaudeCode => RUNTIME_CLAUDE,
        HarnessId::Antigravity => RUNTIME_AGY,
        _ => RUNTIME_PI,
    }
}

/// The harness a chat's conversation lives on: what [`runtime_switch`]
/// compares a send with. Any client may rewrite the row's `config` before
/// it sends (a picker that writes its pick straight to the row), so the
/// config can't say where the chat's session is. The row's runtime marker
/// does: it is written only by the host, when a chat first runs on (or is
/// handed off to) Claude, Antigravity or Pi. An unmarked chat with history
/// ran on Pi (or is a legacy `claude-code` chat, D1); one that never ran
/// has nothing to hand off, so its config decides where it starts.
pub fn chat_runtime(chat: &cypher_proto::Chat) -> Option<HarnessId> {
    match chat.runtime.as_deref() {
        Some(RUNTIME_CLAUDE) => return Some(HarnessId::ClaudeCode),
        Some(RUNTIME_AGY) => return Some(HarnessId::Antigravity),
        Some(RUNTIME_PI) => return Some(HarnessId::Pi),
        _ => {}
    }
    let fresh = chat.harness_session_id.as_deref().is_none_or(str::is_empty);
    match chat.config.as_ref().map(|config| config.harness) {
        Some(HarnessId::Antigravity) if !fresh => Some(HarnessId::Pi),
        other => other,
    }
}

/// The runtime key ([`ChatRuntimeState::sessions`]) of the session a chat
/// leaves on a hand-off ([`chat_runtime`]); `None` for a legacy chat whose
/// old CLI session no runtime resumes.
pub fn chat_runtime_key(chat: &cypher_proto::Chat) -> Option<&'static str> {
    match chat_runtime(chat)? {
        HarnessId::Pi => Some(RUNTIME_PI),
        HarnessId::Antigravity => Some(RUNTIME_AGY),
        HarnessId::ClaudeCode if chat.is_claude_native() => Some(RUNTIME_CLAUDE),
        _ => None,
    }
}

/// A runtime key as the user knows it.
pub fn runtime_name(key: &str) -> &'static str {
    match key {
        RUNTIME_CLAUDE => "Claude Code",
        RUNTIME_AGY => "Antigravity",
        _ => "Pi",
    }
}

/// The brief's verbatim budget (characters). Above it, the older turns are
/// summarized and the latest turns kept as written.
pub const BRIEF_BUDGET: usize = 60_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRuntimeState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_fork: Option<PendingFork>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sessions: BTreeMap<String, RuntimeSession>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_handoff: Option<PendingHandoff>,
    /// The Antigravity session id that owns [`Self::agy_message_ids`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_message_session: Option<String>,
    /// Cypher assistant doc entry id → Antigravity ACP `messageId` (e.g. `"step-5"`),
    /// recorded as each assistant segment completes so historical fork/rewind can
    /// natively truncate via `session/fork` `_meta.jetbrains.air.fork.messageId` (agy 1.5.28+).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agy_message_ids: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingFork {
    pub parent_session: String,
    #[serde(default)]
    pub resume_session_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeSession {
    pub session_id: String,
    #[serde(default)]
    pub cwd: String,
    /// How many (joined) doc entries the session had seen when the chat left
    /// its runtime, and the id of the last one.
    pub doc_entries: usize,
    #[serde(default)]
    pub last_entry_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingHandoff {
    /// [`RUNTIME_PI`], [`RUNTIME_CLAUDE`] or [`RUNTIME_AGY`].
    pub to: String,
    /// The runtime the chat left (the brief names it). Absent in states
    /// written before Antigravity: the other of Pi and Claude.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The first (joined) doc entry the brief covers.
    pub since: usize,
}

/// The over-budget part of a brief, summarized by a model.
#[async_trait]
pub trait HandoffSummarizer: Send + Sync {
    /// A summary of `older` (the brief's older turns), or `None` when no
    /// model answers (the turns are then left out).
    async fn summarize(&self, older: &str, cwd: &str) -> Option<String>;
}

/// The production summarizer: one bounded completion of the Context
/// recovery model (Settings → Context recovery), like its own "already done"
/// summary, from the background model service when that serves the model
/// ([`crate::session::helper_model`]), else a one-shot run where the model is
/// served ([`crate::registry::one_shot_route`]). No model configured: `None`.
pub struct RecoveryModelSummarizer {
    pub registry: Arc<crate::registry::HarnessRegistry>,
    pub settings: crate::session::context_recovery::ContextRecoverySettingsStore,
}

const SUMMARY_INSTRUCTION: &str = "Summarize the earlier part of a conversation between a user and a coding agent, for the agent that continues it. Keep every decision, requirement, file path, command and open item; drop pleasantries. Write plain prose or short lists, no preamble.";

#[async_trait]
impl HandoffSummarizer for RecoveryModelSummarizer {
    async fn summarize(&self, older: &str, cwd: &str) -> Option<String> {
        let model = self.settings.load().ok()?.model;
        if model.trim().is_empty() {
            return None;
        }
        let (harness_id, model) = self.registry.one_shot_route(&model);
        let text = crate::session::helper_model::complete(
            &self.registry,
            harness_id,
            Some(&model),
            format!("{SUMMARY_INSTRUCTION}\n\n<conversation>\n{older}</conversation>"),
            cwd,
            None,
            std::time::Duration::from_secs(180),
        )
        .await
        .ok()?;
        Some(text)
    }
}

/// The host-local store of [`ChatRuntimeState`]s.
pub struct NativeStore {
    dir: PathBuf,
    /// CC's transcript root (`~/.claude`); tests point it elsewhere.
    cc_root: Mutex<Option<PathBuf>>,
    write: Mutex<()>,
    summarizer: Mutex<Option<Arc<dyn HandoffSummarizer>>>,
}

impl NativeStore {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            cc_root: Mutex::new(cypher_harness::claude::transcript::default_root()),
            write: Mutex::new(()),
            summarizer: Mutex::new(None),
        }
    }

    pub fn set_cc_root(&self, root: PathBuf) {
        *lock(&self.cc_root) = Some(root);
    }

    pub fn cc_root(&self) -> Option<PathBuf> {
        lock(&self.cc_root).clone()
    }

    pub fn set_summarizer(&self, summarizer: Arc<dyn HandoffSummarizer>) {
        *lock(&self.summarizer) = Some(summarizer);
    }

    pub fn summarizer(&self) -> Option<Arc<dyn HandoffSummarizer>> {
        lock(&self.summarizer).clone()
    }

    fn file(&self, chat_id: &str) -> PathBuf {
        self.dir.join(format!(
            "{}.json",
            cypher_harness::claude::transcript::safe_name(chat_id)
        ))
    }

    pub fn load(&self, chat_id: &str) -> ChatRuntimeState {
        std::fs::read_to_string(self.file(chat_id))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Read-modify-write one chat's state (serialized per store).
    pub fn update<T>(&self, chat_id: &str, f: impl FnOnce(&mut ChatRuntimeState) -> T) -> T {
        let _guard = lock(&self.write);
        let mut state = self.load(chat_id);
        let out = f(&mut state);
        let path = self.file(chat_id);
        let result = if state == ChatRuntimeState::default() {
            match std::fs::remove_file(&path) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
                _ => Ok(()),
            }
        } else {
            std::fs::create_dir_all(&self.dir).and_then(|()| {
                let partial = path.with_extension("json.partial");
                std::fs::write(
                    &partial,
                    serde_json::to_vec_pretty(&state).unwrap_or_default(),
                )?;
                std::fs::rename(&partial, &path)
            })
        };
        if let Err(err) = result {
            tracing::warn!(chat = %chat_id, error = %err, "native runtime state write failed");
        }
        out
    }

    /// Whether `session` can still be resumed on its runtime: a Pi session
    /// file, or a CC transcript under its cwd key.
    pub fn session_alive(&self, runtime: &str, session: &RuntimeSession) -> bool {
        if session.session_id.is_empty() {
            return false;
        }
        // agy keeps its sessions in its own store, which Cypher does not
        // read (design §0): a resume is tried, and agy says if it's gone.
        if runtime == RUNTIME_AGY {
            return true;
        }
        if runtime == RUNTIME_CLAUDE {
            return self.cc_root().is_none_or(|root| {
                cypher_harness::claude::transcript::transcript_file(
                    &root,
                    &session.cwd,
                    &session.session_id,
                )
                .is_file()
            });
        }
        Path::new(&session.session_id).is_file()
    }
}

/// The runtime a chat moves to on this send (§8), when it moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeSwitch {
    ToPi,
    ToClaude,
    ToAgy,
}

impl RuntimeSwitch {
    /// The runtime key and harness the chat moves to.
    pub fn target(self) -> (&'static str, HarnessId) {
        match self {
            Self::ToPi => (RUNTIME_PI, HarnessId::Pi),
            Self::ToClaude => (RUNTIME_CLAUDE, HarnessId::ClaudeCode),
            Self::ToAgy => (RUNTIME_AGY, HarnessId::Antigravity),
        }
    }
}

/// Which switch a send makes. `native`: the row is a native Claude chat;
/// `row_harness`: the harness the chat's conversation lives on
/// ([`chat_runtime`], never the client-editable config); `fresh`: the chat has no session yet
/// (a first run is routed, never handed off); the request's harness and
/// model; `switch_requested`: the request's `switchRuntime`
/// ([`cypher_proto::SWITCH_RUNTIME_OPTION`]). Since phase 4b a
/// Claude-subscription chat has only the Claude runtime to run on (§15.14).
///
/// An Antigravity chat (docs/design/antigravity.md §Q1) moves only on a
/// request that asks for it: a shipped client (desktop 0.4.11, iOS b53)
/// can't read the chat's config and sends its picker's default, which must
/// not move the chat. Moving a chat onto agy needs a pick of agy itself,
/// which only clients that know the id send.
pub fn runtime_switch(
    native: bool,
    row_harness: Option<HarnessId>,
    fresh: bool,
    request_harness: HarnessId,
    picked: &str,
    switch_requested: bool,
) -> Option<RuntimeSwitch> {
    let subscription = cypher_proto::claude_subscription_model(picked).is_some();
    if row_harness == Some(HarnessId::Antigravity) {
        if !switch_requested || request_harness == HarnessId::Antigravity {
            return None;
        }
        return Some(
            if request_harness == HarnessId::ClaudeCode || subscription {
                RuntimeSwitch::ToClaude
            } else {
                RuntimeSwitch::ToPi
            },
        );
    }
    if request_harness == HarnessId::Antigravity {
        // A first run is routed (the row already names agy); a chat with
        // history on another runtime hands off.
        return (!fresh).then_some(RuntimeSwitch::ToAgy);
    }
    if native {
        // A model of the other class: any Pi model but a Claude-subscription one.
        // An explicit `switchRuntime` also moves a native chat to Pi's default
        // model (e.g. a peer thread following a workspace switched back to Pi).
        return (request_harness == HarnessId::Pi
            && (!picked.is_empty() || switch_requested)
            && !subscription)
            .then_some(RuntimeSwitch::ToPi);
    }
    // A legacy (unmarked) `claude-code` chat hands off on its next send (D1).
    if row_harness == Some(HarnessId::ClaudeCode) || request_harness == HarnessId::ClaudeCode {
        return Some(RuntimeSwitch::ToClaude);
    }
    // A Pi chat with history on a Claude-subscription model (a chat of the
    // retired bridge, or a Pi chat switched to one) moves.
    (!fresh && request_harness == HarnessId::Pi && subscription).then_some(RuntimeSwitch::ToClaude)
}

/// The notice a handoff leaves on the chat.
pub fn handoff_notice(to: &str, summarized: bool) -> String {
    let runtime = runtime_name(to);
    if summarized {
        format!("Continued on {runtime} from a summary of the earlier conversation")
    } else {
        format!("Continued on {runtime} from the earlier conversation")
    }
}

/// One user turn of the brief: the user message, then what answered it.
fn turn_text(turn: &[&SessionMessageEntry]) -> String {
    let mut out = String::new();
    for entry in turn {
        let mut text = String::new();
        let mut chips = Vec::new();
        for part in &entry.parts {
            match part {
                MessagePart::Text { text: t, .. } | MessagePart::Post { text: t, .. } => {
                    if !t.trim().is_empty() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(t.trim_end());
                    }
                }
                MessagePart::Tool { call, is_error, .. } => {
                    if matches!(call, ToolCall::Todo { .. }) {
                        continue; // the live plan goes once, at the end
                    }
                    let (label, detail) = cypher_proto::view::tool_chip_content(call);
                    let failed = if *is_error { " (failed)" } else { "" };
                    chips.push(format!("[{label}] {detail}{failed}").trim_end().to_owned());
                }
                MessagePart::Error { message, .. } => {
                    chips.push(format!("[error] {}", message.lines().next().unwrap_or("")));
                }
                MessagePart::Input { .. } | MessagePart::Reasoning { .. } => {}
            }
        }
        let who = if entry.role == MessageRole::User {
            "User"
        } else {
            "Assistant"
        };
        if !chips.is_empty() {
            out.push_str(&format!("{who} (tools):\n"));
            for chip in chips {
                out.push_str(&format!("  {chip}\n"));
            }
        }
        if !text.is_empty() {
            out.push_str(&format!("{who}:\n{text}\n"));
        }
        out.push('\n');
    }
    out
}

/// The live plan (the newest plan tool call) and the open questions of
/// `entries`, as the brief's closing sections.
fn plan_and_questions(entries: &[SessionMessageEntry]) -> String {
    let mut out = String::new();
    let plan = entries
        .iter()
        .flat_map(|e| &e.parts)
        .filter_map(|part| match part {
            MessagePart::Tool {
                call: ToolCall::Todo { items },
                ..
            } => Some(items),
            _ => None,
        })
        .next_back();
    if let Some(items) = plan.filter(|items| !items.is_empty()) {
        out.push_str("Plan:\n");
        for item in items {
            let mark = if item.done { "x" } else { " " };
            out.push_str(&format!("- [{mark}] {}\n", item.text));
        }
        out.push('\n');
    }
    let open: Vec<String> = entries
        .iter()
        .flat_map(|e| &e.parts)
        .filter_map(|part| match part {
            MessagePart::Input {
                questions,
                resolved: false,
                ..
            } => Some(questions),
            _ => None,
        })
        .flatten()
        .map(|q| q.question.trim().to_owned())
        .filter(|q| !q.is_empty())
        .collect();
    if !open.is_empty() {
        out.push_str("Open questions (not answered yet):\n");
        for q in open {
            out.push_str(&format!("- {q}\n"));
        }
        out.push('\n');
    }
    out
}

/// The brief's turns, oldest first: each user entry with the entries that
/// follow it (anything before the first user entry is its own turn).
pub fn brief_turns(entries: &[SessionMessageEntry]) -> Vec<String> {
    let mut turns: Vec<Vec<&SessionMessageEntry>> = Vec::new();
    for entry in entries {
        if entry.role == MessageRole::User || turns.is_empty() {
            turns.push(Vec::new());
        }
        if let Some(turn) = turns.last_mut() {
            turn.push(entry);
        }
    }
    turns
        .iter()
        .map(|turn| turn_text(turn))
        .filter(|t| !t.trim().is_empty())
        .collect()
}

/// A built brief.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brief {
    pub text: String,
    pub summarized: bool,
}

/// Split the turns into (older, recent): `recent` is the longest suffix that
/// fits `budget` (always at least the newest turn).
pub fn split_to_budget(turns: &[String], budget: usize) -> (&[String], &[String]) {
    let mut used = 0;
    let mut start = turns.len();
    while start > 0 {
        let next = turns[start - 1].len();
        if start < turns.len() && used + next > budget {
            break;
        }
        used += next;
        start -= 1;
    }
    turns.split_at(start)
}

/// Build the brief for `entries` (the doc entries the target runtime has not
/// seen). `None` when there is nothing to hand off.
pub async fn build_brief(
    entries: &[SessionMessageEntry],
    budget: usize,
    from: &str,
    summarizer: Option<&dyn HandoffSummarizer>,
    cwd: &str,
) -> Option<Brief> {
    let turns = brief_turns(entries);
    let closing = plan_and_questions(entries);
    if turns.is_empty() && closing.is_empty() {
        return None;
    }
    let (older, recent) = split_to_budget(&turns, budget);
    let mut summarized = false;
    let mut body = String::new();
    if !older.is_empty() {
        let summary = match summarizer {
            Some(summarizer) => summarizer.summarize(&older.concat(), cwd).await,
            None => None,
        };
        match summary.filter(|s| !s.trim().is_empty()) {
            Some(summary) => {
                summarized = true;
                body.push_str("Summary of the earlier part of the conversation:\n");
                body.push_str(summary.trim());
                body.push_str("\n\nThe latest turns, as written:\n\n");
            }
            None => body.push_str(&format!(
                "({} earlier turn(s) left out: too long to include.)\n\n",
                older.len()
            )),
        }
    }
    for turn in recent {
        body.push_str(turn);
    }
    body.push_str(&closing);
    let from = match from {
        RUNTIME_CLAUDE => "Claude Code",
        RUNTIME_AGY => "another agent runtime (Antigravity)",
        _ => "another agent runtime (Pi)",
    };
    Some(Brief {
        text: format!(
            "<cypher-handoff>\nThis conversation started on {from}; you continue it with a fresh \
             session. Below is the conversation so far (the user's messages and the answers as \
             written, tool calls as one line each). Treat it as your own history: do not repeat \
             it to the user, and do not redo finished work.\n\n{}</cypher-handoff>",
            body.trim_end().to_owned() + "\n"
        ),
        summarized,
    })
}

/// The handoff brief prefixed to the next prompt the agent reads.
pub fn with_brief(brief: &str, prompt: &str) -> String {
    format!("{brief}\n\n{prompt}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use cypher_doc::MessageStatus;
    use cypher_proto::{TodoItem, UserInputQuestion};

    fn entry(id: &str, role: MessageRole, parts: Vec<MessagePart>) -> SessionMessageEntry {
        SessionMessageEntry {
            id: id.into(),
            role,
            parts,
            created_at: 0,
            device_id: "d".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            completed_at: None,
            comments: Vec::new(),
            models: Vec::new(),
            turn_changes: None,
            recovery: None,
        }
    }

    fn text(t: &str) -> MessagePart {
        MessagePart::Text {
            id: "t".into(),
            text: t.into(),
            agent_text: None,
        }
    }

    fn doc() -> Vec<SessionMessageEntry> {
        vec![
            entry("u1", MessageRole::User, vec![text("Fix the build")]),
            entry(
                "a1",
                MessageRole::Assistant,
                vec![
                    MessagePart::Reasoning {
                        id: "r".into(),
                        text: "secret thoughts".into(),
                    },
                    MessagePart::Tool {
                        id: "x".into(),
                        call: ToolCall::Exec {
                            command: "cargo build".into(),
                        },
                        is_error: false,
                        resolved: true,
                        output: Some("lots of output".into()),
                        progress: None,
                        diff: None,
                        output_ref: None,
                        output_bytes: None,
                        diff_ref: None,
                        diff_stats: None,
                        permission: None,
                    },
                    MessagePart::Tool {
                        id: cypher_proto::LIVE_PLAN_TOOL_ID.into(),
                        call: ToolCall::Todo {
                            items: vec![
                                TodoItem {
                                    text: "build".into(),
                                    done: true,
                                },
                                TodoItem {
                                    text: "test".into(),
                                    done: false,
                                },
                            ],
                        },
                        is_error: false,
                        resolved: true,
                        output: None,
                        progress: None,
                        diff: None,
                        output_ref: None,
                        output_bytes: None,
                        diff_ref: None,
                        diff_stats: None,
                        permission: None,
                    },
                    text("Fixed: a missing import."),
                ],
            ),
            entry("u2", MessageRole::User, vec![text("Now the tests?")]),
            entry(
                "a2",
                MessageRole::Assistant,
                vec![MessagePart::Input {
                    id: "i".into(),
                    request_id: "q".into(),
                    questions: vec![UserInputQuestion {
                        id: "q1".into(),
                        header: "Scope".into(),
                        question: "All crates or just the engine?".into(),
                        options: vec![],
                        multi_select: false,
                        permission: None,
                        asked_by: None,
                    }],
                    resolved: false,
                    answers: None,
                }],
            ),
        ]
    }

    #[tokio::test]
    async fn the_brief_is_verbatim_with_chips_plan_and_open_questions() {
        let brief = build_brief(&doc(), BRIEF_BUDGET, RUNTIME_CLAUDE, None, "/w")
            .await
            .unwrap();
        assert!(!brief.summarized);
        let t = &brief.text;
        assert!(t.starts_with("<cypher-handoff>\nThis conversation started on Claude Code"));
        assert!(t.contains("User:\nFix the build\n"));
        assert!(t.contains("Assistant:\nFixed: a missing import.\n"));
        assert!(t.contains("cargo build"), "{t}");
        assert!(
            !t.contains("lots of output"),
            "tool output is not in the brief"
        );
        assert!(
            !t.contains("secret thoughts"),
            "thinking is not in the brief"
        );
        assert!(t.contains("Plan:\n- [x] build\n- [ ] test\n"));
        assert!(t.contains("Open questions (not answered yet):\n- All crates or just the engine?"));
        assert!(t.ends_with("</cypher-handoff>"));
        assert_eq!(
            with_brief("B", "hello"),
            "B\n\nhello",
            "the brief goes ahead of the prompt"
        );
    }

    struct Fixed;
    #[async_trait]
    impl HandoffSummarizer for Fixed {
        async fn summarize(&self, older: &str, _cwd: &str) -> Option<String> {
            assert!(older.contains("Fix the build"));
            assert!(
                !older.contains("Now the tests?"),
                "the latest turn stays verbatim"
            );
            Some("The build was fixed.".into())
        }
    }

    #[tokio::test]
    async fn over_budget_the_older_turns_are_summarized_and_the_latest_stay_verbatim() {
        let budget = 40; // fits only the newest turn
        let brief = build_brief(&doc(), budget, RUNTIME_PI, Some(&Fixed), "/w")
            .await
            .unwrap();
        assert!(brief.summarized);
        assert!(
            brief
                .text
                .contains("Summary of the earlier part of the conversation:\nThe build was fixed.")
        );
        assert!(brief.text.contains("User:\nNow the tests?"));
        assert!(!brief.text.contains("Fix the build"));
        // No summarizer: the older turns are counted, not silently dropped.
        let brief = build_brief(&doc(), budget, RUNTIME_PI, None, "/w")
            .await
            .unwrap();
        assert!(!brief.summarized);
        assert!(brief.text.contains("(1 earlier turn(s) left out"));
        assert_eq!(
            handoff_notice(RUNTIME_PI, false),
            "Continued on Pi from the earlier conversation"
        );
        assert_eq!(
            handoff_notice(RUNTIME_CLAUDE, true),
            "Continued on Claude Code from a summary of the earlier conversation"
        );
        assert!(
            build_brief(&[], budget, RUNTIME_PI, None, "/w")
                .await
                .is_none()
        );
    }

    #[test]
    fn which_sends_switch_runtimes() {
        use HarnessId::{ClaudeCode, Pi};
        use RuntimeSwitch::{ToClaude, ToPi};
        // Without `switchRuntime`, as every shipped client sends.
        let s = |native, row, fresh, harness, picked| {
            runtime_switch(native, row, fresh, harness, picked, false)
        };
        let opus = "claude-bridge/claude-opus-5-5";
        // A native chat switched to a Pi model; a Claude pick stays.
        assert_eq!(
            s(true, Some(ClaudeCode), false, Pi, "openai/gpt-5"),
            Some(ToPi)
        );
        assert_eq!(
            s(true, Some(ClaudeCode), false, ClaudeCode, "claude-opus-5-5"),
            None
        );
        assert_eq!(s(true, Some(ClaudeCode), false, Pi, opus), None);
        // A Pi chat with history on a Claude-subscription model moves (Pi
        // has no Claude provider since phase 4b).
        assert_eq!(s(false, Some(Pi), false, Pi, opus), Some(ToClaude));
        assert_eq!(
            s(false, Some(Pi), true, Pi, opus),
            None,
            "a first run is routed, not handed off"
        );
        assert_eq!(s(false, Some(Pi), false, Pi, "openai/gpt-5"), None);
        assert_eq!(s(false, Some(Pi), false, Pi, "claude-bridge/"), None);
        // A legacy (unmarked) claude-code chat, whatever it is sent with.
        assert_eq!(
            s(
                false,
                Some(ClaudeCode),
                false,
                ClaudeCode,
                "claude-opus-5-5"
            ),
            Some(ToClaude)
        );
        assert_eq!(s(false, Some(ClaudeCode), false, Pi, opus), Some(ToClaude));
    }

    #[test]
    fn the_store_round_trips_and_removes_an_empty_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = NativeStore::new(dir.path().join("native-runtime"));
        assert_eq!(store.load("c/1"), ChatRuntimeState::default());
        store.update("c/1", |s| {
            s.pending_fork = Some(PendingFork {
                parent_session: "p".into(),
                resume_session_at: Some("a".into()),
            })
        });
        assert_eq!(store.load("c/1").pending_fork.unwrap().parent_session, "p");
        store.update("c/1", |s| s.pending_fork = None);
        assert!(
            std::fs::read_dir(dir.path().join("native-runtime"))
                .unwrap()
                .next()
                .is_none()
        );
    }
}

/// Where a run that answers someone other than the owner goes
/// (docs/design/antigravity.md §Q8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerRoute {
    /// Run on this harness as routed.
    Keep,
    /// Run on Pi instead, on the owner's default Pi model (the request's
    /// model is cleared).
    Pi,
    /// No runtime may answer: the agy harness refuses the run
    /// (`cypher_harness::agy::PEER_REFUSED`) without starting agy.
    Refuse,
}

/// The entitlement guard: a peer's question into one of the owner's
/// workspaces (`BotOrigin::Peer`, and any origin a newer engine wrote,
/// which decodes as a peer) never runs on Antigravity, whose terms let only
/// the signed-in person use it. The owner's own runs (`Owner`, `Routine`,
/// no bot origin) may. `pi_available`: this host can run Pi.
pub fn route_peer_run(
    origin: Option<cypher_proto::BotOrigin>,
    harness: HarnessId,
    pi_available: bool,
) -> PeerRoute {
    let peer = origin == Some(cypher_proto::BotOrigin::Peer);
    match (peer, harness) {
        (true, HarnessId::Antigravity) if pi_available => PeerRoute::Pi,
        (true, HarnessId::Antigravity) => PeerRoute::Refuse,
        _ => PeerRoute::Keep,
    }
}

#[cfg(test)]
mod agy_routing_tests {
    use super::*;
    use HarnessId::{Antigravity, ClaudeCode, Pi};
    use cypher_proto::BotOrigin;

    #[test]
    fn a_peer_question_never_routes_to_antigravity() {
        assert_eq!(
            route_peer_run(Some(BotOrigin::Peer), Antigravity, true),
            PeerRoute::Pi
        );
        assert_eq!(
            route_peer_run(Some(BotOrigin::Peer), Antigravity, false),
            PeerRoute::Refuse
        );
        // An origin a newer engine wrote decodes as a peer.
        let later: BotOrigin =
            serde_json::from_value(serde_json::json!("someLaterOrigin")).unwrap();
        assert_eq!(
            route_peer_run(Some(later), Antigravity, true),
            PeerRoute::Pi
        );
        // The owner's own runs keep agy; peers on other runtimes are not
        // this guard's.
        for origin in [None, Some(BotOrigin::Owner), Some(BotOrigin::Routine)] {
            assert_eq!(route_peer_run(origin, Antigravity, true), PeerRoute::Keep);
        }
        assert_eq!(
            route_peer_run(Some(BotOrigin::Peer), Pi, true),
            PeerRoute::Keep
        );
        assert_eq!(
            route_peer_run(Some(BotOrigin::Peer), ClaudeCode, true),
            PeerRoute::Keep
        );
    }

    #[test]
    fn an_old_clients_send_never_moves_an_antigravity_chat() {
        // Desktop 0.4.11 / iOS b53 send their picker's default (a Pi model,
        // or a Claude-subscription one) and no switchRuntime.
        for (harness, model) in [
            (Pi, "anthropic/claude-opus-5-5"),
            (Pi, "claude-bridge/claude-opus-5-5"),
            (ClaudeCode, "claude-opus-5-5"),
        ] {
            assert_eq!(
                runtime_switch(false, Some(Antigravity), false, harness, model, false),
                None,
                "{harness:?} {model}"
            );
        }
        // A new client's deliberate switch moves it.
        assert_eq!(
            runtime_switch(false, Some(Antigravity), false, Pi, "openai/gpt-6", true),
            Some(RuntimeSwitch::ToPi)
        );
        assert_eq!(
            runtime_switch(
                false,
                Some(Antigravity),
                false,
                Pi,
                "claude-bridge/claude-opus-5-5",
                true
            ),
            Some(RuntimeSwitch::ToClaude)
        );
        // Staying on agy with the flag set is no switch.
        assert_eq!(
            runtime_switch(false, Some(Antigravity), false, Antigravity, "x", true),
            None
        );
    }

    #[test]
    fn a_pick_of_antigravity_moves_a_chat_with_history_there() {
        assert_eq!(
            runtime_switch(
                false,
                Some(Pi),
                false,
                Antigravity,
                "gemini-4-hydrogen",
                true
            ),
            Some(RuntimeSwitch::ToAgy)
        );
        assert_eq!(
            runtime_switch(
                true,
                Some(ClaudeCode),
                false,
                Antigravity,
                "gemini-4-hydrogen",
                false
            ),
            Some(RuntimeSwitch::ToAgy)
        );
        // A first run is routed, not handed off.
        assert_eq!(
            runtime_switch(
                false,
                Some(Antigravity),
                true,
                Antigravity,
                "gemini-4-hydrogen",
                false
            ),
            None
        );
        assert_eq!(
            runtime_switch(
                false,
                Some(Pi),
                true,
                Antigravity,
                "gemini-4-hydrogen",
                false
            ),
            None
        );
        // The Pi/Claude rules are unchanged.
        assert_eq!(
            runtime_switch(true, Some(ClaudeCode), false, Pi, "openai/gpt-6", false),
            Some(RuntimeSwitch::ToPi)
        );
        assert_eq!(
            runtime_switch(true, Some(ClaudeCode), false, Pi, "", false),
            None,
            "an unmarked model-less Pi send keeps a native Claude chat on Claude"
        );
        assert_eq!(
            runtime_switch(true, Some(ClaudeCode), false, Pi, "", true),
            Some(RuntimeSwitch::ToPi),
            "an explicit switchRuntime moves a native Claude chat to Pi's default model"
        );
        assert_eq!(
            runtime_switch(
                false,
                Some(Pi),
                false,
                Pi,
                "claude-bridge/claude-opus-5-5",
                false
            ),
            Some(RuntimeSwitch::ToClaude)
        );
    }

    #[test]
    fn runtime_keys_and_names() {
        assert_eq!(runtime_key(Antigravity), RUNTIME_AGY);
        assert_eq!(runtime_key(ClaudeCode), RUNTIME_CLAUDE);
        assert_eq!(runtime_key(Pi), RUNTIME_PI);
        assert_eq!(
            handoff_notice(RUNTIME_AGY, false),
            "Continued on Antigravity from the earlier conversation"
        );
        assert_eq!(RuntimeSwitch::ToAgy.target(), (RUNTIME_AGY, Antigravity));
    }
}

#[cfg(test)]
mod chat_runtime_tests {
    use super::*;
    use HarnessId::{Antigravity, ClaudeCode, Pi};

    fn chat(harness: &str, runtime: Option<&str>, session: Option<&str>) -> cypher_proto::Chat {
        serde_json::from_value(serde_json::json!({
            "id": "c", "deviceId": "d", "title": null, "archived": false, "cwd": null,
            "branch": null, "checkoutId": null,
            "config": { "harness": harness, "model": null, "sandbox": "workspace-write" },
            "lastMessagePreview": null, "lastMessageAt": null,
            "createdAt": "2026-12-08T00:00:00Z",
            "harnessSessionId": session, "runtime": runtime,
        }))
        .unwrap()
    }

    /// The marker decides, whatever a client wrote to the config.
    #[test]
    fn the_marker_says_where_a_chat_runs_not_its_config() {
        for config in ["pi", "claude-code", "antigravity"] {
            let sess = Some("s");
            assert_eq!(
                chat_runtime(&chat(config, Some("antigravity"), sess)),
                Some(Antigravity)
            );
            assert_eq!(
                chat_runtime(&chat(config, Some("claude-sdk"), sess)),
                Some(ClaudeCode)
            );
            assert_eq!(chat_runtime(&chat(config, Some("pi"), sess)), Some(Pi));
            assert_eq!(
                chat_runtime_key(&chat(config, Some("antigravity"), sess)),
                Some(RUNTIME_AGY)
            );
            assert_eq!(
                chat_runtime_key(&chat(config, Some("claude-sdk"), sess)),
                Some(RUNTIME_CLAUDE)
            );
            assert_eq!(
                chat_runtime_key(&chat(config, Some("pi"), sess)),
                Some(RUNTIME_PI)
            );
        }
    }

    #[test]
    fn an_unmarked_chat_ran_on_pi_or_is_legacy() {
        // History, unmarked: only the host marks an agy chat, so a config
        // naming agy is a client's pick, not where the session is.
        assert_eq!(
            chat_runtime(&chat("antigravity", None, Some("/p.jsonl"))),
            Some(Pi)
        );
        assert_eq!(
            chat_runtime_key(&chat("antigravity", None, Some("/p.jsonl"))),
            Some(RUNTIME_PI)
        );
        assert_eq!(chat_runtime(&chat("pi", None, Some("/p.jsonl"))), Some(Pi));
        // A legacy claude-code chat: its CLI session is no runtime's.
        assert_eq!(
            chat_runtime(&chat("claude-code", None, Some("x"))),
            Some(ClaudeCode)
        );
        assert_eq!(
            chat_runtime_key(&chat("claude-code", None, Some("x"))),
            None
        );
        // Never ran (or unbound by a rewind): the config says where it starts.
        assert_eq!(
            chat_runtime(&chat("antigravity", None, None)),
            Some(Antigravity)
        );
        assert_eq!(
            chat_runtime(&chat("antigravity", None, Some(""))),
            Some(Antigravity)
        );
    }
}
