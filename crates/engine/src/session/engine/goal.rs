//! The engine side of `/goal` (docs/design/commands.md §3): the chat doc's
//! goal state, the one continuation intent per chat and when it is sent, the
//! wait timers, the typing lease, the goal tools' RPC, the contract that
//! rides manual messages, and boot recovery. The rules themselves are pure
//! (`crate::goal`); this file reads and writes the doc and schedules.
//!
//! A goal message (kickoff, resume, continuation) is a queued Steer command
//! with author `goal`: the transcript shows a short line ("Goal: continue
//! (#3)") and the runtime gets pi-goal's prompt as the agent prompt. A Steer
//! steers a parked session, or starts the next turn from the chat's config.

use std::time::Duration;

use cypher_doc::{SessionCommandPayload, SessionCommandStatus, command_author};
use cypher_proto::{ChatGoal, GoalOrigin, NoticeLevel};

use super::*;
use crate::goal::{
    self, CommandOutcome, GoalCommand, GoalSettings, IntentKind, ToolReply, TurnEnd, TurnTally,
};

/// The data dir's record that §3.9's carry-over ran on this host.
const CARRY_OVER_MARKER: &str = "goal-carry-over.done";

/// How often a held intent re-checks whether its chat settled.
const HOLD_POLL: Duration = Duration::from_millis(500);
/// Boot: how long an active goal waits for boot recovery to settle the turn
/// the restart cut off (an auto-resumed turn takes the chat first).
const BOOT_GRACE: Duration = Duration::from_secs(3);

/// Host memory of every chat's goal (the doc holds the state itself).
#[derive(Default)]
pub(crate) struct GoalRuntime {
    chats: Mutex<HashMap<String, ChatRuntime>>,
    /// Serializes every read-modify-write of a chat's goal.
    write: Mutex<()>,
    settings: Mutex<GoalSettings>,
    settings_path: OnceLock<std::path::PathBuf>,
    /// Whether this host's Runtime carries the goal tools (§3.9); unset: yes.
    available: OnceLock<Arc<dyn Fn() -> bool + Send + Sync>>,
    shutting_down: AtomicBool,
    poll: OnceLock<Duration>,
    typing_lease: OnceLock<Duration>,
    min_wait_delay: OnceLock<Duration>,
}

#[derive(Default)]
struct ChatRuntime {
    /// Epoch ms the owner's typing lease ends.
    typing_until: i64,
    /// The goal message last queued: its turn is the goal's own.
    goal_message: Option<String>,
    /// The running turn is goal-owned.
    turn_owned: bool,
    scheduler: Option<tokio::task::AbortHandle>,
    timer: Option<tokio::task::AbortHandle>,
}

impl SessionsEngine {
    // ----- wiring -------------------------------------------------------

    /// Load the host's goal limits (`<data dir>/goal-settings.json`, seeded
    /// from pi-goal's `pi-goal.json` in the agent dir).
    pub fn set_goal_settings_dir(
        &self,
        data_dir: &std::path::Path,
        agent_dir: Option<&std::path::Path>,
    ) {
        let goals = &self.inner.goals;
        *lock(&goals.settings) = GoalSettings::load(data_dir, agent_dir);
        let _ = goals.settings_path.set(data_dir.join(goal::SETTINGS_FILE));
    }

    /// The Runtime is known: seed the limits from its agent dir's
    /// `pi-goal.json` unless this host already has its own.
    pub fn seed_goal_settings(&self, agent_dir: &std::path::Path) {
        let goals = &self.inner.goals;
        if let Some(dir) = goals.settings_path.get().and_then(|path| path.parent()) {
            *lock(&goals.settings) = GoalSettings::load(dir, Some(agent_dir));
        }
    }

    /// Decide per call whether the engine runs `/goal` (the active Runtime
    /// carries `extensions/cypher-goal.ts`); an older Runtime keeps pi-goal.
    pub fn set_goal_availability(&self, available: Arc<dyn Fn() -> bool + Send + Sync>) {
        let _ = self.inner.goals.available.set(available);
    }

    /// Tests: how often a held intent re-checks.
    pub fn set_goal_poll(&self, poll: Duration) {
        let _ = self.inner.goals.poll.set(poll);
    }

    /// Tests: override the owner typing lease duration (production default:
    /// [`goal::TYPING_LEASE_MS`]).
    pub fn set_goal_typing_lease(&self, lease: Duration) {
        let _ = self.inner.goals.typing_lease.set(lease);
    }

    /// Tests: override the minimum `goal_wait` clamp (production default:
    /// [`goal::MIN_GOAL_WAIT_DELAY_MS`]).
    pub fn set_goal_min_wait_delay(&self, delay: Duration) {
        let _ = self.inner.goals.min_wait_delay.set(delay);
    }

    pub fn goals_available(&self) -> bool {
        self.inner.goals.available.get().is_none_or(|f| f())
    }

    pub fn goal_settings(&self) -> GoalSettings {
        *lock(&self.inner.goals.settings)
    }

    pub fn set_goal_settings(&self, settings: GoalSettings) -> Result<(), EngineError> {
        *lock(&self.inner.goals.settings) = settings;
        if let Some(path) = self.inner.goals.settings_path.get() {
            settings.save(path)?;
        }
        Ok(())
    }

    /// The chat's goal, as its doc holds it. A read: a closed chat's stored
    /// doc answers without opening it (and joining its room).
    pub fn chat_goal(&self, chat_id: &str) -> Option<ChatGoal> {
        self.peek_doc(chat_id, |doc| doc.goal()).flatten()
    }

    /// Read a chat's doc without opening it ([`crate::host::DocHost::peek`]):
    /// `None` when there is no doc host, nothing stored, or the read failed.
    fn peek_doc<T>(
        &self,
        chat_id: &str,
        read: impl FnOnce(&cypher_doc::SessionDoc) -> T,
    ) -> Option<T> {
        let host = self.inner.doc_host()?;
        match host.peek(chat_id, read) {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(chat = %chat_id, error = %err, "chat doc unreadable");
                None
            }
        }
    }

    /// `PiSessionModes.goal` for shipped badges: `{status, text}`.
    pub fn goal_badge(&self, chat_id: &str) -> Option<crate::pi::session_modes::PiGoal> {
        let goal = self.chat_goal(chat_id)?;
        Some(crate::pi::session_modes::PiGoal {
            status: goal.status,
            text: goal.objective,
        })
    }

    // ----- commands -----------------------------------------------------

    /// Why `chat_id` may not have a goal, if it may not (§3.2).
    fn goal_refusal(&self, chat_id: &str) -> Option<&'static str> {
        if self.is_ephemeral(chat_id) {
            return Some(goal::REFUSED_HERE);
        }
        let chat = self.inner.workspace()?.chat(chat_id).ok().flatten()?;
        let bot_thread = chat.bot.as_ref().is_some_and(|bot| bot.is_bot_thread());
        (chat.is_child() || bot_thread || chat.is_memory_pass()).then_some(goal::REFUSED_HERE)
    }

    /// `/goal …` typed in a chat (an engine-run row, §3.2): the reply.
    pub(super) fn goal_command(&self, chat_id: &str, args: &str) -> (String, NoticeLevel) {
        match goal::parse_command(args) {
            Err(usage) => (usage, NoticeLevel::Warning),
            Ok(command) => match self.run_goal_command(chat_id, command, GoalOrigin::Owner) {
                Ok(out) => (
                    out.reply,
                    if out.warning {
                        NoticeLevel::Warning
                    } else {
                        NoticeLevel::Info
                    },
                ),
                Err(err) => (err.to_string(), NoticeLevel::Warning),
            },
        }
    }

    /// `SetChatGoal` (buttons, plans) and `/goal`: apply `command`, write
    /// the doc, queue its intent, interrupt for a pause.
    pub fn run_goal_command(
        &self,
        chat_id: &str,
        command: GoalCommand,
        origin: GoalOrigin,
    ) -> Result<CommandOutcome, EngineError> {
        self.apply_goal_command(chat_id, command, origin, true)
    }

    /// The owner answers a blocked goal (its Needs you card, §14.5): it
    /// resumes as `/goal resume` would (the same checks and reply), but its
    /// next message is the owner's answer instead of pi-goal's resume
    /// prompt. The answer is the owner's own message, so it carries the
    /// resumed goal's contract (§3.3), and the goal continues after its
    /// turn. A blank answer is a plain resume.
    pub fn answer_goal(&self, chat_id: &str, answer: &str) -> Result<CommandOutcome, EngineError> {
        let answer = answer.trim();
        if answer.is_empty() {
            return self.run_goal_command(chat_id, GoalCommand::Resume, GoalOrigin::Owner);
        }
        let host = self
            .inner
            .doc_host()
            .ok_or_else(|| EngineError::Other("no doc host".into()))?;
        let out =
            self.apply_goal_command(chat_id, GoalCommand::Resume, GoalOrigin::Owner, false)?;
        if out.changed && out.goal.as_ref().is_some_and(ChatGoal::is_active) {
            host.queue_command(
                chat_id,
                SessionCommandPayload::Steer {
                    prompt: answer.to_owned(),
                    message_id: Some(new_id()),
                    agent_prompt: None,
                },
            )?;
        }
        Ok(out)
    }

    /// [`Self::run_goal_command`]; `send_intent: false` leaves the command's
    /// own goal message unsent (the caller sends the next message).
    fn apply_goal_command(
        &self,
        chat_id: &str,
        command: GoalCommand,
        origin: GoalOrigin,
        send_intent: bool,
    ) -> Result<CommandOutcome, EngineError> {
        if let Some(refusal) = self.goal_refusal(chat_id) {
            return Err(EngineError::Other(refusal.into()));
        }
        let settings = self.goal_settings();
        let handle = self.doc_handle(chat_id)?;
        let out = {
            let _write = lock(&self.inner.goals.write);
            let current = handle.doc().goal();
            let mut out = goal::apply_command(current, command, &settings, origin, now_ms());
            if !send_intent {
                out.intent = None;
            }
            if let (Some(goal), Some((kind, detail))) = (out.goal.as_mut(), out.intent.as_ref()) {
                goal.pending = Some(goal::intent_marker(*kind, &new_id(), detail.as_deref()));
            }
            if out.changed {
                handle.doc().set_goal(out.goal.as_ref())?;
            }
            out
        };
        if out.changed {
            self.flush_goal(chat_id);
            self.rearm_goal(chat_id, out.goal.as_ref());
        }
        if out.interrupt {
            let sessions = self.clone();
            let chat = chat_id.to_owned();
            tokio::spawn(async move {
                if let Err(err) = sessions.interrupt(&chat).await {
                    tracing::warn!(chat = %chat, error = %err, "/goal pause interrupt failed");
                }
            });
        }
        Ok(out)
    }

    // ----- what the chat's messages do ----------------------------------

    /// A message reaches the chat through its command ledger (§3.5). A goal
    /// message's turn is the goal's own; any other wakes a waiting goal,
    /// supersedes a pending intent and, when a person sent it, resets the
    /// safety epoch. Table commands (`/goal pause`, `/compact`) are neither.
    pub(crate) fn goal_note_message(
        &self,
        chat_id: &str,
        prompt: &str,
        message_id: Option<&str>,
        author: Option<&str>,
    ) {
        let is_goal = author == Some(command_author::GOAL);
        {
            let mut chats = lock(&self.inner.goals.chats);
            let chat = chats.entry(chat_id.to_owned()).or_default();
            if is_goal {
                chat.turn_owned =
                    message_id.is_some() && chat.goal_message.as_deref() == message_id;
                return;
            }
            if crate::commands::command_of(prompt).is_some() {
                return;
            }
            chat.turn_owned = false;
        }
        let Ok(handle) = self.doc_handle(chat_id) else {
            return;
        };
        let changed = {
            let _write = lock(&self.inner.goals.write);
            let Some(mut current) = handle.doc().goal() else {
                return;
            };
            if !goal::on_input(&mut current, author.is_none(), now_ms()) {
                return;
            }
            handle.doc().set_goal(Some(&current)).ok().map(|_| current)
        };
        if let Some(current) = changed {
            self.flush_goal(chat_id);
            self.rearm_goal(chat_id, Some(&current));
        }
    }

    /// The goal contract a non-goal message carries ahead of its text
    /// (§3.3), and the marker the doc keeps once it is sent.
    pub(crate) fn goal_contract_for(&self, chat_id: &str, prompt: &str) -> Option<String> {
        if crate::commands::command_of(prompt).is_some() || prompt.trim_start().starts_with('/') {
            return None;
        }
        let handle = self.doc_handle(chat_id).ok()?;
        let (contract, marker) = goal::contract_for_message(
            handle.doc().goal().as_ref(),
            handle.doc().goal_contract().as_deref(),
        )?;
        if let Err(err) = handle.doc().set_goal_contract(&marker) {
            tracing::warn!(chat = %chat_id, error = %err, "goal contract marker write failed");
        }
        Some(contract)
    }

    /// A person stopped the chat's turn: an active goal pauses (§3.6).
    pub(crate) fn goal_on_stop(&self, chat_id: &str) {
        self.update_goal(chat_id, |current| {
            if !current.is_active() {
                return false;
            }
            current.status = cypher_proto::goal_status::PAUSED.into();
            current.waiting = None;
            current.pending = None;
            current.stopped_reason = Some("Stopped by you".into());
            goal::settle_clock(current, now_ms());
            true
        });
    }

    /// The runtime compacted the context: the contract is stale (§3.7).
    pub(crate) fn goal_compacted(&self, chat_id: &str) {
        if let Ok(handle) = self.doc_handle(chat_id)
            && handle.doc().goal_contract().is_some()
            && let Err(err) = handle.doc().set_goal_contract(goal::CONTRACT_STALE)
        {
            tracing::warn!(chat = %chat_id, error = %err, "goal contract stale mark failed");
        }
    }

    /// The owner is typing in the chat's composer (`NoteComposing`).
    pub fn note_composing(&self, chat_id: &str) {
        let lease_ms = self
            .inner
            .goals
            .typing_lease
            .get()
            .map(|d| d.as_millis() as i64)
            .unwrap_or(goal::TYPING_LEASE_MS);
        lock(&self.inner.goals.chats)
            .entry(chat_id.to_owned())
            .or_default()
            .typing_until = now_ms() + lease_ms;
    }

    // ----- tools --------------------------------------------------------

    /// `GoalTool {chatId, tool, args}` from a run's goal tool (§3.4).
    pub fn goal_tool(
        &self,
        chat_id: &str,
        tool: &str,
        args: &serde_json::Value,
    ) -> Result<ToolReply, EngineError> {
        let handle = self.doc_handle(chat_id)?;
        let min_wait_ms = self
            .inner
            .goals
            .min_wait_delay
            .get()
            .map(|d| d.as_millis() as u64)
            .unwrap_or(goal::MIN_GOAL_WAIT_DELAY_MS);
        let (reply, after) = {
            let _write = lock(&self.inner.goals.write);
            let mut current = handle.doc().goal();
            let reply =
                goal::apply_tool_with_min_wait(current.as_mut(), tool, args, now_ms(), min_wait_ms);
            if reply.accepted {
                handle.doc().set_goal(current.as_ref())?;
            }
            (reply, current)
        };
        if reply.accepted {
            self.flush_goal(chat_id);
            self.rearm_goal(chat_id, after.as_ref());
            if let Some(goal) = &after {
                let notice = match tool {
                    goal::GOAL_COMPLETE => Some(format!("Goal complete: {}", goal.objective)),
                    goal::GOAL_BLOCKED => goal
                        .stopped_reason
                        .as_ref()
                        .map(|r| format!("Goal blocked: {r}")),
                    _ => None,
                };
                if let Some(text) = notice {
                    self.inner.set_notice(chat_id, NoticeLevel::Info, &text);
                }
            }
        }
        Ok(reply)
    }

    // ----- turn end -----------------------------------------------------

    /// A turn of `chat_id` ended (the run task's Done, §3.5/§3.6).
    pub(crate) fn goal_turn_end(
        &self,
        chat_id: &str,
        end: TurnEnd,
        tally: &TurnTally,
        streamed: bool,
    ) {
        let goals = &self.inner.goals;
        if goals.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        // An interrupt of a parked session (the idle reaper, a model switch)
        // ended no turn.
        if end == TurnEnd::Interrupted && !streamed {
            return;
        }
        let owned = std::mem::take(
            &mut lock(&goals.chats)
                .entry(chat_id.to_owned())
                .or_default()
                .turn_owned,
        );
        let Ok(handle) = self.doc_handle(chat_id) else {
            return;
        };
        let settings = self.goal_settings();
        let (outcome, after) = {
            let _write = lock(&goals.write);
            let Some(mut current) = handle.doc().goal() else {
                return;
            };
            let mut outcome =
                goal::on_turn_end(&mut current, &end, tally, owned, &settings, now_ms());
            if outcome.continue_goal {
                if current.pending.is_none() {
                    current.pending =
                        Some(goal::intent_marker(IntentKind::Continue, &new_id(), None));
                }
            } else if !outcome.changed {
                return;
            }
            if let Err(err) = handle.doc().set_goal(Some(&current)) {
                tracing::warn!(chat = %chat_id, error = %err, "goal write failed");
                outcome.continue_goal = false;
            }
            (outcome, current)
        };
        self.flush_goal(chat_id);
        if let Some(text) = &outcome.notice {
            self.inner.set_notice(chat_id, NoticeLevel::Info, text);
        }
        self.rearm_goal(chat_id, Some(&after));
    }

    // ----- scheduling ---------------------------------------------------

    /// Match the chat's timers to its goal: a pending intent is held until
    /// the chat settles; a wait with a deadline gets a timer.
    fn rearm_goal(&self, chat_id: &str, current: Option<&ChatGoal>) {
        let pending = current.and_then(|g| g.pending.clone());
        let deadline = current
            .filter(|g| g.is_active())
            .and_then(|g| g.waiting.as_ref())
            .and_then(|w| w.resume_at);
        let mut chats = lock(&self.inner.goals.chats);
        let chat = chats.entry(chat_id.to_owned()).or_default();
        if let Some(old) = chat.scheduler.take() {
            old.abort();
        }
        if let Some(old) = chat.timer.take() {
            old.abort();
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if let Some(marker) = pending {
            let sessions = self.clone();
            let chat_id = chat_id.to_owned();
            chat.scheduler = Some(
                runtime
                    .spawn(async move { sessions.hold_and_send(&chat_id, &marker, None).await })
                    .abort_handle(),
            );
        } else if let Some(at) = deadline {
            let sessions = self.clone();
            let chat_id = chat_id.to_owned();
            chat.timer = Some(
                runtime
                    .spawn(async move {
                        let wait = (at - now_ms()).max(0) as u64;
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        sessions.wait_due(&chat_id, at).await;
                    })
                    .abort_handle(),
            );
        }
    }

    /// A wait's deadline passed: one continuation (pi-goal README
    /// "External waiting").
    async fn wait_due(&self, chat_id: &str, at: i64) {
        let Ok(handle) = self.doc_handle(chat_id) else {
            return;
        };
        let marker = {
            let _write = lock(&self.inner.goals.write);
            let Some(mut current) = handle.doc().goal() else {
                return;
            };
            if !current.is_active()
                || current.waiting.as_ref().and_then(|w| w.resume_at) != Some(at)
            {
                return;
            }
            current.waiting = None;
            let marker = goal::intent_marker(IntentKind::Continue, &new_id(), None);
            current.pending = Some(marker.clone());
            goal::settle_clock(&mut current, now_ms());
            if handle.doc().set_goal(Some(&current)).is_err() {
                return;
            }
            marker
        };
        self.flush_goal(chat_id);
        // Not through `rearm_goal`: this task is the chat's timer, and the
        // scheduler it would start is this same hold.
        lock(&self.inner.goals.chats)
            .entry(chat_id.to_owned())
            .or_default()
            .timer = None;
        self.hold_and_send(chat_id, &marker, Some(at)).await;
    }

    /// Wait until the chat settles (§3.5), then send the intent once.
    /// `deadline`: the wait it came from, restored if sending fails twice.
    async fn hold_and_send(&self, chat_id: &str, marker: &str, deadline: Option<i64>) {
        let poll = self.inner.goals.poll.get().copied().unwrap_or(HOLD_POLL);
        loop {
            match self.intent_state(chat_id, marker) {
                IntentState::Gone => return,
                IntentState::Held => tokio::time::sleep(poll).await,
                IntentState::Ready => break,
            }
        }
        for attempt in 0..2 {
            match self.send_intent(chat_id, marker) {
                Ok(()) => return,
                Err(err) if attempt == 0 => {
                    tracing::warn!(chat = %chat_id, error = %err, "goal message failed; retrying once");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Err(err) => {
                    tracing::warn!(chat = %chat_id, error = %err, "goal message failed again; the goal waits");
                    self.update_goal(chat_id, |current| {
                        if current.pending.as_deref() != Some(marker) {
                            return false;
                        }
                        current.pending = None;
                        current.waiting = Some(cypher_proto::GoalWait {
                            reason: format!("The goal's next message couldn't be sent: {err}"),
                            resume_at: None,
                            cause: if deadline.is_some() {
                                "tool"
                            } else {
                                "provider_error"
                            }
                            .into(),
                        });
                        goal::settle_clock(current, now_ms());
                        true
                    });
                }
            }
        }
    }

    fn intent_state(&self, chat_id: &str, marker: &str) -> IntentState {
        let Ok(handle) = self.doc_handle(chat_id) else {
            return IntentState::Gone;
        };
        match handle.doc().goal() {
            Some(current) if current.pending.as_deref() == Some(marker) && current.is_running() => {
            }
            _ => return IntentState::Gone,
        }
        if self.goal_refusal(chat_id).is_some() {
            return IntentState::Gone;
        }
        let working = lock(&self.inner.statuses)
            .get(chat_id)
            .is_some_and(|session| is_active(session.status));
        let typing = lock(&self.inner.goals.chats)
            .get(chat_id)
            .is_some_and(|chat| chat.typing_until > now_ms());
        let queued = handle.doc().read_commands().is_ok_and(|commands| {
            commands.iter().any(|c| {
                c.status == SessionCommandStatus::Pending
                    && matches!(
                        c.payload,
                        SessionCommandPayload::Run { .. } | SessionCommandPayload::Steer { .. }
                    )
            })
        });
        let asking = self
            .open_questions(chat_id)
            .is_ok_and(|questions| !questions.is_empty());
        let elsewhere = self.inner.workspace().is_some_and(|ws| {
            ws.chat(chat_id)
                .ok()
                .flatten()
                .is_some_and(|chat| chat.archived || chat.device_id != self.inner.device_id)
        });
        if working || typing || queued || asking || elsewhere {
            IntentState::Held
        } else {
            IntentState::Ready
        }
    }

    /// Queue the goal message for `marker` (pending cleared in the same
    /// write as the iteration it sends).
    fn send_intent(&self, chat_id: &str, marker: &str) -> Result<(), EngineError> {
        let Some((kind, intent_id, detail)) = goal::parse_intent(marker) else {
            return Ok(());
        };
        let host = self
            .inner
            .doc_host()
            .ok_or_else(|| EngineError::Other("no doc host".into()))?;
        let handle = self.doc_handle(chat_id)?;
        let (visible, prompt) = {
            let _write = lock(&self.inner.goals.write);
            let Some(mut current) = handle.doc().goal() else {
                return Ok(());
            };
            if current.pending.as_deref() != Some(marker) || !current.is_running() {
                return Ok(());
            }
            if kind == IntentKind::Continue {
                current.iteration += 1;
            }
            let prompt = goal::intent_prompt(kind, &current, intent_id, detail);
            let visible = goal::visible_line(kind, &current);
            current.pending = None;
            current.updated_at = now_ms();
            handle.doc().set_goal(Some(&current))?;
            handle
                .doc()
                .set_goal_contract(&goal::active_contract_marker(&current))?;
            (visible, prompt)
        };
        let message_id = new_id();
        lock(&self.inner.goals.chats)
            .entry(chat_id.to_owned())
            .or_default()
            .goal_message = Some(message_id.clone());
        let queued = host.queue_agent_command(
            chat_id,
            SessionCommandPayload::Steer {
                prompt: visible,
                message_id: Some(message_id),
                agent_prompt: Some(prompt),
            },
            command_author::GOAL,
        );
        if let Err(err) = queued {
            // Put the intent back for the retry.
            let _write = lock(&self.inner.goals.write);
            if let Some(mut current) = handle.doc().goal() {
                current.pending = Some(marker.to_owned());
                if kind == IntentKind::Continue {
                    current.iteration = current.iteration.saturating_sub(1);
                }
                let _ = handle.doc().set_goal(Some(&current));
            }
            return Err(err);
        }
        Ok(())
    }

    fn update_goal(&self, chat_id: &str, change: impl FnOnce(&mut ChatGoal) -> bool) {
        let Ok(handle) = self.doc_handle(chat_id) else {
            return;
        };
        let after = {
            let _write = lock(&self.inner.goals.write);
            let Some(mut current) = handle.doc().goal() else {
                return;
            };
            if !change(&mut current) {
                return;
            }
            if let Err(err) = handle.doc().set_goal(Some(&current)) {
                tracing::warn!(chat = %chat_id, error = %err, "goal write failed");
                return;
            }
            current
        };
        self.flush_goal(chat_id);
        self.rearm_goal(chat_id, Some(&after));
    }

    fn flush_goal(&self, chat_id: &str) {
        self.sync_goal_ask(chat_id);
        if let Some(host) = self.inner.doc_host() {
            host.flush_chat_sync(chat_id);
        }
    }

    /// The chat's session row says whether its goal waits on the owner
    /// (a blocked goal is an ask, §14.5): Needs you on every client and the
    /// phone's push read it there, as they read a question.
    pub(crate) fn sync_goal_ask(&self, chat_id: &str) {
        let ask = self
            .doc_handle(chat_id)
            .ok()
            .and_then(|handle| handle.doc().goal())
            .as_ref()
            .and_then(cypher_proto::SessionAsk::for_goal);
        self.inner.set_goal_ask(chat_id, ask);
    }

    // ----- restart ------------------------------------------------------

    /// Boot (§3.7): every hosted chat's goal picks up where it was. Waits
    /// rearm their absolute deadline; an active goal whose turn the restart
    /// cut off continues once (after boot recovery settled that turn).
    /// Returns the goals rearmed.
    ///
    /// Every hosted chat is only peeked at: opening one joins its room, and
    /// opening them all at boot dialed one socket per chat at once (0.4.11:
    /// 233 chats ran the app out of open files). Only a chat with a goal is
    /// opened.
    pub fn recover_goals(&self) -> usize {
        let Some(ws) = self.inner.workspace() else {
            return 0;
        };
        let Ok(chats) = ws.read_chats() else {
            return 0;
        };
        let mut rearmed = 0;
        for chat in chats {
            if chat.device_id != self.inner.device_id || chat.archived {
                continue;
            }
            if self.peek_doc(&chat.id, |doc| doc.goal().is_some()) != Some(true) {
                continue;
            }
            let Ok(handle) = self.doc_handle(&chat.id) else {
                continue;
            };
            let Some(mut current) = handle.doc().goal() else {
                continue;
            };
            // A goal still blocked waits on the owner again (§14.5).
            self.inner
                .set_goal_ask(&chat.id, cypher_proto::SessionAsk::for_goal(&current));
            let now = now_ms();
            let mut changed = false;
            if current.is_running() {
                // Offline time never counts.
                current.active_since = Some(now);
                if current.pending.is_none() {
                    current.pending =
                        Some(goal::intent_marker(IntentKind::Continue, &new_id(), None));
                }
                changed = true;
            } else if current.active_since.is_some() {
                current.active_since = None;
                changed = true;
            }
            if changed && handle.doc().set_goal(Some(&current)).is_err() {
                continue;
            }
            rearmed += 1;
            if current.pending.is_some() {
                let sessions = self.clone();
                let chat_id = chat.id.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(BOOT_GRACE).await;
                    let current = sessions.chat_goal(&chat_id);
                    sessions.rearm_goal(&chat_id, current.as_ref());
                });
            } else {
                self.rearm_goal(&chat.id, Some(&current));
            }
        }
        rearmed
    }

    /// §3.9, once per host, on the first start whose Runtime has the goal
    /// tools: every hosted chat with no goal of its own whose Pi session's
    /// last pi-goal `goal-state` is unfinished gets it carried over as
    /// paused (objective and token budget; counters reset, a new id), with
    /// a notice. Nothing resumes on its own. A marker file in the data dir
    /// records that the scan ran. Returns the goals carried. Blocking.
    pub fn carry_over_pi_goals(&self) -> usize {
        if !self.goals_available() {
            return 0;
        }
        let Some(marker) = self
            .inner
            .goals
            .settings_path
            .get()
            .and_then(|path| path.parent())
            .map(|dir| dir.join(CARRY_OVER_MARKER))
        else {
            return 0;
        };
        if marker.exists() {
            return 0;
        }
        let Some(chats) = self.inner.workspace().and_then(|ws| ws.read_chats().ok()) else {
            return 0;
        };
        let mut carried = 0;
        for chat in chats {
            if chat.device_id != self.inner.device_id {
                continue;
            }
            // Peeked, not opened (see `recover_goals`): `carry_over` opens
            // only the chat it carries a goal into. A chat with no stored
            // doc has no goal either.
            if self
                .peek_doc(&chat.id, |doc| {
                    doc.goal().is_some() || doc.goal_contract().is_some()
                })
                .unwrap_or(false)
            {
                continue;
            }
            if self.carry_over(&chat).is_some() {
                carried += 1;
            }
        }
        if let Err(err) = std::fs::write(&marker, b"pi-goal goals carried over\n") {
            tracing::warn!(error = %err, "goal carry-over marker write failed");
        }
        carried
    }

    /// One chat's carry-over (§3.9).
    fn carry_over(&self, chat: &cypher_proto::Chat) -> Option<ChatGoal> {
        if chat.config.as_ref().map(|c| c.harness) != Some(HarnessId::Pi)
            && !chat.is_claude_native()
        {
            return None;
        }
        if self.goal_refusal(&chat.id).is_some() {
            return None;
        }
        // A chat moved to the native runtime keeps the Pi session it left
        // (`native-runtime/<chat>.json`); Pi names a session by its file.
        let file = self.pi_session_file(&chat.id).or_else(|| {
            let state = self.native_store()?.load(&chat.id);
            let session = state.sessions.get(crate::session::native::RUNTIME_PI)?;
            let path = std::path::PathBuf::from(&session.session_id);
            (path.is_absolute() && path.extension().is_some_and(|ext| ext == "jsonl"))
                .then_some(path)
        })?;
        let carried = goal::carry_over_pi_goal(&file, now_ms())?;
        let handle = self.doc_handle(&chat.id).ok()?;
        handle.doc().set_goal(Some(&carried)).ok()?;
        // The Pi session still holds pi-goal's active contract: the next
        // message carries the inactive one (§3.3).
        let _ = handle.doc().set_goal_contract(goal::CONTRACT_STALE);
        self.flush_goal(&chat.id);
        self.inner.set_notice(
            &chat.id,
            NoticeLevel::Info,
            "Goal carried over; resume to continue",
        );
        tracing::info!(chat = %chat.id, "pi-goal goal carried over as paused");
        Some(carried)
    }

    /// Engine shutdown: the runs it interrupts are not the goals' stops.
    pub(crate) fn goal_shutting_down(&self) {
        self.inner.goals.shutting_down.store(true, Ordering::SeqCst);
    }
}

enum IntentState {
    Gone,
    Held,
    Ready,
}
