//! `/goal` in the engine (docs/design/commands.md §3): a chat's one objective,
//! kept in the chat doc and continued by the engine after every finished turn
//! until a goal tool ends it or a limit stops it. One behaviour for Pi and
//! native Claude chats; replaces `@narumitw/pi-goal` 0.55.0, whose words,
//! limits and prompts this keeps (§3.10 lists every difference).
//!
//! This module is the pure part: the command parser, the transitions, the
//! goal tools' checks, the turn-end rules, the safety fingerprint, the error
//! classifier, the settings and the carry-over of a pi-goal goal. The engine
//! side (doc writes, intents, timers, the typing lease) is
//! `crate::session::engine::goal`.

pub mod prompts;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use cypher_proto::{ChatGoal, GOAL_OBJECTIVE_MAX, GoalOrigin, GoalWait, goal_status};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub use prompts::MIN_GOAL_WAIT_DELAY_MS;

/// pi-goal `MAX_GOAL_ID_LENGTH`.
pub const MAX_GOAL_ID_LENGTH: usize = 128;
const MAX_SUMMARY: usize = 4_000;
const MAX_BLOCKER_REASON: usize = 1_000;
const MAX_BLOCKER_EVIDENCE: usize = 4_000;
const MAX_WAIT_REASON: usize = 1_000;
/// pi-goal `MAX_GOAL_WAIT_DELAY_MS`.
pub const MAX_GOAL_WAIT_DELAY_MS: u64 = 2_147_483_647;
/// pi-goal `USAGE_LIMIT_RETRY_MS`: the usage-limit retry without a reset hint.
pub const USAGE_LIMIT_RETRY_MS: i64 = 15 * 60 * 1000;
/// The typing hold (§3.5): a lease the clients renew every 3 s.
pub const TYPING_LEASE_MS: i64 = 8_000;

/// The goal tools (pi-goal's names).
pub const GOAL_COMPLETE: &str = "goal_complete";
pub const GOAL_BLOCKED: &str = "goal_blocked";
pub const GOAL_WAIT: &str = "goal_wait";

/// Why a turn-end rule created no continuation, or why a goal is held.
pub const REFUSED_HERE: &str = "Goals run in top-level chats.";

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// The host's goal limits (pi-goal `src/settings.ts`; seeded once from
/// `<agent dir>/pi-goal.json`). `None` limit: unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalSettings {
    pub automatic_turns: Option<u32>,
    pub no_progress_turns: Option<u32>,
    pub retry_usage_limits: bool,
}

impl Default for GoalSettings {
    fn default() -> Self {
        Self {
            automatic_turns: Some(25),
            no_progress_turns: Some(3),
            retry_usage_limits: false,
        }
    }
}

/// The engine's settings file in its data dir.
pub const SETTINGS_FILE: &str = "goal-settings.json";

impl GoalSettings {
    /// The host's settings: its file, else pi-goal's (`pi-goal.json` in the
    /// agent dir, read once and copied), else the defaults.
    pub fn load(data_dir: &Path, agent_dir: Option<&Path>) -> Self {
        let path = data_dir.join(SETTINGS_FILE);
        if let Some(settings) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
        {
            return settings;
        }
        let seeded = agent_dir
            .and_then(|dir| std::fs::read_to_string(dir.join("pi-goal.json")).ok())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .map(|value| Self::from_pi_goal(&value))
            .unwrap_or_default();
        // Without the agent dir (an engine before its Runtime is known) the
        // defaults are not written, so pi-goal's file can still seed them.
        if agent_dir.is_some() {
            let _ = seeded.save(&path);
        }
        seeded
    }

    /// pi-goal's `pi-goal.json` (`normalizeGoalSettings`): fields it lacks
    /// keep the defaults; a limit of `null` is unlimited.
    pub fn from_pi_goal(value: &Value) -> Self {
        let defaults = Self::default();
        let limits = value.get("continuationLimits");
        let limit = |key: &str, default: Option<u32>| match limits.and_then(|l| l.get(key)) {
            Some(Value::Null) => None,
            Some(v) => v.as_u64().map(|n| n as u32).or(default),
            None => default,
        };
        Self {
            automatic_turns: limit("automaticTurns", defaults.automatic_turns),
            no_progress_turns: limit("noProgressTurns", defaults.no_progress_turns),
            retry_usage_limits: value
                .get("retryUsageLimits")
                .and_then(Value::as_bool)
                .unwrap_or(defaults.retry_usage_limits),
        }
    }

    pub fn save(&self, path: &PathBuf) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, path)
    }
}

// ---------------------------------------------------------------------------
// Formatting (pi-goal src/accounting.ts, src/runtime.ts)
// ---------------------------------------------------------------------------

/// pi-goal `formatTokenCount`.
pub fn format_token_count(value: u64) -> String {
    fn short(value: u64, unit: u64, suffix: &str) -> String {
        if value.is_multiple_of(unit) {
            format!("{}{suffix}", value / unit)
        } else {
            format!("{:.1}{suffix}", value as f64 / unit as f64)
        }
    }
    if value < 1_000 {
        value.to_string()
    } else if value < 1_000_000 {
        short(value, 1_000, "k")
    } else {
        short(value, 1_000_000, "m")
    }
}

/// pi-goal `formatDuration`.
pub fn format_duration(seconds: u64) -> String {
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    format!("{}h{}m", minutes / 60, minutes % 60)
}

fn format_budget(goal: &ChatGoal) -> String {
    format!(
        "{}/{}",
        format_token_count(goal.tokens_used),
        format_token_count(goal.token_budget.unwrap_or(0))
    )
}

fn automatic_label(goal: &ChatGoal, limit: Option<u32>) -> String {
    match limit {
        None => "automatic Unlimited".into(),
        Some(limit) => format!("automatic {}/{limit}", goal.automatic_responses),
    }
}

/// pi-goal `formatStatus`: the goal's one-line state (badge, strip).
pub fn format_status(goal: &ChatGoal, settings: &GoalSettings, now: i64) -> String {
    let limit = settings.automatic_turns;
    let automatic = automatic_label(goal, limit);
    if goal.status == goal_status::COMPLETE {
        return "complete".into();
    }
    if let Some(waiting) = &goal.waiting {
        return format!("waiting {} · {automatic}", one_line(&waiting.reason, 120));
    }
    match goal.status.as_str() {
        goal_status::PAUSED if goal.safety_pause.as_deref() == Some("continuation_limit") => {
            match limit {
                None => format!(
                    "paused · previous automatic limit at {}",
                    goal.automatic_responses
                ),
                Some(limit) if goal.automatic_responses < limit => {
                    format!("paused · automatic {}/{limit}", goal.automatic_responses)
                }
                Some(limit) => format!(
                    "paused · automatic limit {}/{limit}",
                    goal.automatic_responses
                ),
            }
        }
        goal_status::PAUSED => format!("paused · {automatic}"),
        goal_status::BLOCKED => format!("blocked · {automatic}"),
        goal_status::USAGE_LIMITED => format!("usage · {automatic}"),
        goal_status::BUDGET_LIMITED => format!("budget {} · {automatic}", format_budget(goal)),
        goal_status::TIME_LIMITED => format!(
            "time {} · {automatic}",
            format_duration(goal.active_secs_at(now))
        ),
        _ if goal.token_budget.is_some() => format!("active {} · {automatic}", format_budget(goal)),
        _ => format!(
            "active {} · {automatic}",
            format_duration(goal.active_secs_at(now))
        ),
    }
}

/// pi-goal `goalSummary`: `/goal status`'s reply.
pub fn goal_summary(goal: &ChatGoal, settings: &GoalSettings, now: i64) -> String {
    let limit = settings.automatic_turns;
    let mut lines = vec![
        format!("Goal: {}", goal.objective),
        format!(
            "Status: {}",
            if goal.waiting.is_some() {
                "waiting"
            } else {
                &goal.status
            }
        ),
    ];
    if let Some(waiting) = &goal.waiting {
        lines.push(format!("Waiting: {}", one_line(&waiting.reason, 1_000)));
        if let Some(at) = waiting.resume_at
            && let Some(time) = chrono::DateTime::from_timestamp_millis(at)
        {
            lines.push(format!(
                "Resume deadline: {}",
                time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            ));
        }
    }
    lines.push(format!("Iteration: {}", goal.iteration));
    lines.push(match limit {
        None => format!(
            "Automatic work: {} responses · Unlimited",
            goal.automatic_responses
        ),
        Some(limit) => format!(
            "Automatic work: {} of {limit} responses",
            goal.automatic_responses
        ),
    });
    lines.push(format!(
        "Active elapsed: {}",
        format_duration(goal.active_secs_at(now))
    ));
    if let Some(budget) = goal.time_budget_secs {
        lines.push(format!("Time limit: {}", format_duration(budget)));
    }
    lines.push(format!(
        "Tokens: {}",
        if goal.token_budget.is_some() {
            format_budget(goal)
        } else {
            format_token_count(goal.tokens_used)
        }
    ));
    match goal.safety_pause.as_deref() {
        Some("continuation_limit") => lines.push(format!(
            "Safety pause: automatic-work limit reached ({} of {} responses). Progress is saved; resume to continue.",
            goal.automatic_responses,
            limit.map_or("Unlimited".to_owned(), |l| l.to_string())
        )),
        Some(_) => lines.push(
            "Safety pause: no progress. Progress is saved; resume to continue.".into(),
        ),
        None => {}
    }
    if let Some(reason) = &goal.stopped_reason
        && !goal.is_active()
    {
        lines.push(format!("Stopped: {reason}"));
    }
    if let Some(summary) = &goal.summary {
        lines.push(format!("Summary: {summary}"));
    }
    lines.push(format!("Commands: {}", command_hint(goal)));
    lines.join("\n")
}

fn command_hint(goal: &ChatGoal) -> &'static str {
    if goal.is_active() {
        "/goal pause, /goal edit <objective>, /goal clear"
    } else if goal.is_resumable() {
        "/goal resume, /goal edit <objective>, /goal clear"
    } else {
        "/goal <objective>, /goal clear"
    }
}

fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        format!("{}…", flat.chars().take(max).collect::<String>())
    }
}

// ---------------------------------------------------------------------------
// Commands (pi-goal src/command.ts)
// ---------------------------------------------------------------------------

/// A parsed `/goal …`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalCommand {
    Show,
    Pause,
    Resume,
    Clear,
    Edit(GoalSpec),
    Start { spec: GoalSpec, replace: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalSpec {
    pub objective: String,
    pub tokens: Option<u64>,
    pub time_secs: Option<u64>,
}

/// Parse `/goal`'s arguments (pi-goal `parseCommand`, plus `--time D` and
/// `--replace`). `Err`: the reply.
pub fn parse_command(args: &str) -> Result<GoalCommand, String> {
    let tokens = tokenize(args.trim());
    let Some(first) = tokens.first().map(String::as_str) else {
        return Ok(GoalCommand::Show);
    };
    let rest = &tokens[1..];
    let bare = |command: GoalCommand, usage: &str| {
        if rest.is_empty() {
            Ok(command)
        } else {
            Err(format!("Usage: /goal {usage}"))
        }
    };
    match first {
        "pause" => bare(GoalCommand::Pause, "pause"),
        "resume" => bare(GoalCommand::Resume, "resume"),
        "clear" | "stop" => bare(GoalCommand::Clear, "clear"),
        "status" => bare(GoalCommand::Show, "status"),
        "edit" => parse_spec("edit", rest).map(|(spec, _)| GoalCommand::Edit(spec)),
        _ => {
            parse_spec("start", &tokens).map(|(spec, replace)| GoalCommand::Start { spec, replace })
        }
    }
}

fn parse_spec(kind: &str, tokens: &[String]) -> Result<(GoalSpec, bool), String> {
    let usage_prefix = if kind == "start" {
        "/goal".to_owned()
    } else {
        format!("/goal {kind}")
    };
    let mut tokens = tokens.to_vec();
    let mut spec = GoalSpec {
        objective: String::new(),
        tokens: None,
        time_secs: None,
    };
    let mut replace = false;
    loop {
        match tokens.first().map(String::as_str) {
            Some("--tokens") => {
                let Some(raw) = tokens.get(1).cloned() else {
                    return Err(format!(
                        "Usage: {usage_prefix} --tokens 100k <goal_to_complete>"
                    ));
                };
                spec.tokens = Some(
                    parse_token_budget(&raw)
                        .ok_or_else(|| format!("Invalid token budget: {raw}"))?,
                );
                tokens.drain(..2);
            }
            Some("--time") => {
                let Some(raw) = tokens.get(1).cloned() else {
                    return Err(format!(
                        "Usage: {usage_prefix} --time 2h <goal_to_complete>"
                    ));
                };
                spec.time_secs =
                    Some(parse_duration(&raw).ok_or_else(|| format!("Invalid time limit: {raw}"))?);
                tokens.drain(..2);
            }
            Some("--replace") if kind == "start" => {
                replace = true;
                tokens.drain(..1);
            }
            _ => break,
        }
    }
    if tokens.is_empty() {
        return Err(format!("Usage: {usage_prefix} <goal_to_complete>"));
    }
    spec.objective = tokens.join(" ");
    validate_objective(&spec.objective)?;
    Ok((spec, replace))
}

/// pi-goal `validateObjective`.
pub fn validate_objective(objective: &str) -> Result<(), String> {
    let trimmed = objective.trim();
    if trimmed.is_empty() {
        return Err("Usage: /goal <goal_to_complete>".into());
    }
    let len = trimmed.chars().count();
    if len > GOAL_OBJECTIVE_MAX {
        return Err(format!(
            "Goal objective is too long ({len}/{GOAL_OBJECTIVE_MAX} characters). Put long instructions in a file and reference it from /goal instead."
        ));
    }
    Ok(())
}

/// pi-goal `tokenize`: whitespace-split, quotes group.
fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            continue;
        }
        if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// pi-goal `parseTokenBudget`: `100000`, `100k`, `1.5m`.
pub fn parse_token_budget(value: &str) -> Option<u64> {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(\d+(?:\.\d+)?)([km])?$").unwrap());
    let caps = RE.captures(value.trim())?;
    let amount: f64 = caps[1].parse().ok()?;
    let multiplier = match caps.get(2).map(|m| m.as_str().to_ascii_lowercase()) {
        Some(m) if m == "m" => 1_000_000.0,
        Some(_) => 1_000.0,
        None => 1.0,
    };
    let total = (amount * multiplier).floor();
    (amount > 0.0 && (1.0..9.0e15).contains(&total)).then_some(total as u64)
}

/// `--time`: `90s`, `45m`, `2h`, `1h30m`, `1d`; a bare number is minutes.
pub fn parse_duration(value: &str) -> Option<u64> {
    static PART: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(\d+(?:\.\d+)?)([dhms])").unwrap());
    let value = value.trim();
    if let Ok(minutes) = value.parse::<f64>() {
        return (minutes > 0.0).then_some((minutes * 60.0) as u64);
    }
    let mut total = 0f64;
    let mut consumed = 0;
    for caps in PART.captures_iter(value) {
        let amount: f64 = caps[1].parse().ok()?;
        total += amount
            * match caps[2].to_ascii_lowercase().as_str() {
                "d" => 86_400.0,
                "h" => 3_600.0,
                "m" => 60.0,
                _ => 1.0,
            };
        consumed += caps[0].len();
    }
    (consumed == value.len() && total >= 1.0).then_some(total as u64)
}

// ---------------------------------------------------------------------------
// Transitions
// ---------------------------------------------------------------------------

/// What the engine sends the agent for a goal (§3.3): the kind fixes the
/// prompt and the short visible line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntentKind {
    Start,
    Edit,
    Resume,
    Wake,
    Continue,
}

impl IntentKind {
    pub fn key(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Edit => "edit",
            Self::Resume => "resume",
            Self::Wake => "wake",
            Self::Continue => "continue",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "start" => Self::Start,
            "edit" => Self::Edit,
            "resume" => Self::Resume,
            "wake" => Self::Wake,
            "continue" => Self::Continue,
            _ => return None,
        })
    }
}

/// The intent stored in [`ChatGoal::pending`]: `<kind>:<id>[:<detail>]`
/// (a resume's stopped status; a wake's reason is the goal's former wait).
pub fn intent_marker(kind: IntentKind, id: &str, detail: Option<&str>) -> String {
    match detail {
        Some(detail) => format!("{}:{id}:{detail}", kind.key()),
        None => format!("{}:{id}", kind.key()),
    }
}

/// `(kind, id, detail)` of a [`intent_marker`].
pub fn parse_intent(marker: &str) -> Option<(IntentKind, &str, Option<&str>)> {
    let mut parts = marker.splitn(3, ':');
    let kind = IntentKind::from_key(parts.next()?)?;
    let id = parts.next()?;
    Some((kind, id, parts.next()))
}

/// The visible line of a goal message in the transcript.
pub fn visible_line(kind: IntentKind, goal: &ChatGoal) -> String {
    match kind {
        IntentKind::Start => "Goal: start".into(),
        IntentKind::Edit => "Goal: objective updated".into(),
        IntentKind::Resume => "Goal: resume".into(),
        IntentKind::Wake => "Goal: resume after waiting".into(),
        IntentKind::Continue => format!("Goal: continue (#{})", goal.iteration),
    }
}

/// The prompt the agent gets for `kind` (pi-goal's, §3.3). `marker`: the
/// continuation's intent id; `detail`: a resume's stopped status or a
/// wake's former wait reason.
pub fn intent_prompt(
    kind: IntentKind,
    goal: &ChatGoal,
    marker: &str,
    detail: Option<&str>,
) -> String {
    let view = prompts::PromptGoal::from(goal);
    match kind {
        IntentKind::Start => prompts::build_goal_prompt(&view),
        IntentKind::Edit => prompts::build_objective_updated_prompt(&view),
        IntentKind::Resume => prompts::build_resume_prompt(&view, detail.unwrap_or("paused")),
        IntentKind::Wake => prompts::build_waiting_resume_prompt(&view, detail.unwrap_or("")),
        IntentKind::Continue => prompts::build_continue_prompt(&view, marker),
    }
}

/// Stop or restart the active clock at `now` (pi-goal
/// `checkpointGoalActiveTime`).
pub fn checkpoint_clock(goal: &mut ChatGoal, now: i64, keep_running: bool) {
    goal.active_secs = goal.active_secs_at(now);
    goal.active_since = keep_running.then_some(now);
    goal.updated_at = now;
}

/// The clock runs only while the goal is active and not waiting.
pub fn settle_clock(goal: &mut ChatGoal, now: i64) {
    let running = goal.is_running();
    checkpoint_clock(goal, now, running);
}

/// A new goal id (pi-goal `nextGoalInstance`).
pub fn rotate_id(goal: &mut ChatGoal) {
    goal.id = new_goal_id();
}

pub fn new_goal_id() -> String {
    format!("goal-{}", uuid::Uuid::new_v4().simple())
}

/// pi-goal `resetGoalSafetyEpoch`.
pub fn reset_safety_epoch(goal: &mut ChatGoal) {
    goal.automatic_responses = 0;
    goal.tool_free_repeats = 0;
    goal.last_tool_free_fingerprint = None;
    goal.safety_pause = None;
}

pub fn new_goal(spec: &GoalSpec, now: i64, origin: GoalOrigin) -> ChatGoal {
    ChatGoal {
        id: new_goal_id(),
        objective: spec.objective.trim().to_owned(),
        status: goal_status::ACTIVE.into(),
        started_at: now,
        updated_at: now,
        iteration: 0,
        automatic_responses: 0,
        tool_free_repeats: 0,
        last_tool_free_fingerprint: None,
        safety_pause: None,
        token_budget: spec.tokens,
        tokens_used: 0,
        time_budget_secs: spec.time_secs,
        active_secs: 0,
        active_since: Some(now),
        waiting: None,
        stopped_reason: None,
        summary: None,
        pending: None,
        set_by: origin,
    }
}

/// pi-goal `editedGoalStatus`.
fn edited_status(status: &str) -> &str {
    match status {
        goal_status::PAUSED | goal_status::BLOCKED | goal_status::USAGE_LIMITED => status,
        _ => goal_status::ACTIVE,
    }
}

/// What a `/goal` command (or `SetChatGoal`) did.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandOutcome {
    /// The goal after the command; `None` after a clear.
    pub goal: Option<ChatGoal>,
    /// The doc must be written.
    pub changed: bool,
    pub reply: String,
    pub warning: bool,
    /// The intent to send once the chat settles.
    pub intent: Option<(IntentKind, Option<String>)>,
    /// Interrupt the running turn (`/goal pause`).
    pub interrupt: bool,
}

impl CommandOutcome {
    fn reply(goal: Option<ChatGoal>, reply: impl Into<String>, warning: bool) -> Self {
        Self {
            goal,
            changed: false,
            reply: reply.into(),
            warning,
            intent: None,
            interrupt: false,
        }
    }
}

/// An objective as the sentence a reply quotes: its own closing `.`, `!`,
/// `?` or `…` kept, else a `.` added (no "verify it.." when the owner ended
/// the objective with a period).
fn sentence(objective: &str) -> String {
    let objective = objective.trim_end();
    if objective.ends_with(['.', '!', '?', '…']) {
        objective.to_owned()
    } else {
        format!("{objective}.")
    }
}

/// Apply a `/goal` command to the chat's goal at `now`.
pub fn apply_command(
    current: Option<ChatGoal>,
    command: GoalCommand,
    settings: &GoalSettings,
    origin: GoalOrigin,
    now: i64,
) -> CommandOutcome {
    use goal_status::*;
    let limit_note = |verb: &str| match settings.automatic_turns {
        None => format!(
            "Automatic work is Unlimited; tool loops may consume substantial tokens and provider cost. {verb}"
        ),
        Some(limit) => format!("Automatic work pauses after {limit} responses; {verb}"),
    };
    match command {
        GoalCommand::Show => match &current {
            None => CommandOutcome::reply(
                None,
                "Usage: /goal <objective>\nNo goal is currently set.",
                false,
            ),
            Some(goal) => {
                let text = goal_summary(goal, settings, now);
                CommandOutcome::reply(current, text, false)
            }
        },
        GoalCommand::Pause => match current {
            None => CommandOutcome::reply(None, "No active goal.", false),
            Some(goal) if !goal.is_active() => {
                let text = format!("Goal is {}; only active goals can be paused.", goal.status);
                CommandOutcome::reply(Some(goal), text, true)
            }
            Some(mut goal) => {
                goal.status = PAUSED.into();
                goal.waiting = None;
                goal.pending = None;
                goal.stopped_reason = Some("Paused by you".into());
                settle_clock(&mut goal, now);
                let reply = format!("Goal paused: {}", goal.objective);
                CommandOutcome {
                    goal: Some(goal),
                    changed: true,
                    reply,
                    warning: false,
                    intent: None,
                    interrupt: true,
                }
            }
        },
        GoalCommand::Resume => match current {
            None => CommandOutcome::reply(None, "No active goal.", false),
            Some(mut goal) if goal.is_active() && goal.waiting.is_some() => {
                let reason = goal.waiting.take().map(|w| w.reason).unwrap_or_default();
                settle_clock(&mut goal, now);
                let reply = format!("Goal resumed from waiting: {}", goal.objective);
                CommandOutcome {
                    goal: Some(goal),
                    changed: true,
                    reply,
                    warning: false,
                    intent: Some((IntentKind::Wake, Some(reason))),
                    interrupt: false,
                }
            }
            Some(goal) if !goal.is_resumable() => {
                let text = format!(
                    "Goal is {}; only paused, blocked, usage-limited, budget-limited or time-limited goals can be resumed.",
                    goal.status
                );
                CommandOutcome::reply(Some(goal), text, true)
            }
            Some(goal)
                if goal
                    .token_budget
                    .is_some_and(|budget| goal.tokens_used >= budget) =>
            {
                let text = format!(
                    "Goal token budget is still reached: {}",
                    format_budget(&goal)
                );
                CommandOutcome::reply(Some(goal), text, true)
            }
            Some(goal)
                if goal
                    .time_budget_secs
                    .is_some_and(|budget| goal.active_secs_at(now) >= budget) =>
            {
                let text = format!(
                    "Goal time limit is still reached: {}. Raise it with /goal edit --time …",
                    format_duration(goal.active_secs_at(now))
                );
                CommandOutcome::reply(Some(goal), text, true)
            }
            Some(mut goal) => {
                let stopped = goal.status.clone();
                rotate_id(&mut goal);
                goal.status = ACTIVE.into();
                goal.stopped_reason = None;
                goal.pending = None;
                reset_safety_epoch(&mut goal);
                settle_clock(&mut goal, now);
                let reply = format!(
                    "Goal resumed from {}: {} {}",
                    prompts::stopped_status_label(&stopped),
                    sentence(&goal.objective),
                    match settings.automatic_turns {
                        None => "Automatic work remains Unlimited; goal progress and cumulative usage are preserved.".to_owned(),
                        Some(limit) => format!("The automatic-work counter resets to 0 of {limit}; goal progress and cumulative usage are preserved."),
                    }
                );
                CommandOutcome {
                    goal: Some(goal),
                    changed: true,
                    reply,
                    warning: false,
                    intent: Some((IntentKind::Resume, Some(stopped))),
                    interrupt: false,
                }
            }
        },
        GoalCommand::Clear => match current {
            None => CommandOutcome::reply(None, "No active goal.", false),
            Some(goal) => CommandOutcome {
                reply: format!("Goal cleared: {}", goal.objective),
                goal: None,
                changed: true,
                warning: true,
                intent: None,
                interrupt: false,
            },
        },
        GoalCommand::Edit(spec) => match current {
            None => CommandOutcome::reply(
                None,
                "No active goal. Use /goal <objective> to start one.",
                true,
            ),
            Some(goal)
                if goal.status == BUDGET_LIMITED
                    && spec
                        .tokens
                        .or(goal.token_budget)
                        .is_some_and(|budget| budget <= goal.tokens_used) =>
            {
                let text = format!(
                    "Goal token budget is still reached: {}. Raise the budget above current usage before editing.",
                    format_budget(&goal)
                );
                CommandOutcome::reply(Some(goal), text, true)
            }
            Some(mut goal) => {
                let previous = goal.status.clone();
                rotate_id(&mut goal);
                goal.objective = spec.objective.trim().to_owned();
                if spec.tokens.is_some() {
                    goal.token_budget = spec.tokens;
                }
                if spec.time_secs.is_some() {
                    goal.time_budget_secs = spec.time_secs;
                }
                goal.waiting = None;
                goal.pending = None;
                goal.summary = None;
                goal.status = edited_status(&previous).to_owned();
                let active = goal.is_active();
                if active {
                    goal.stopped_reason = None;
                    reset_safety_epoch(&mut goal);
                }
                settle_clock(&mut goal, now);
                let reply = format!("Goal updated: {}", goal.objective);
                CommandOutcome {
                    goal: Some(goal),
                    changed: true,
                    reply,
                    warning: false,
                    intent: active.then_some((IntentKind::Edit, None)),
                    interrupt: false,
                }
            }
        },
        GoalCommand::Start { spec, replace } => {
            let unfinished = current.as_ref().filter(|goal| goal.status != COMPLETE);
            if let Some(existing) = unfinished
                && !replace
            {
                let text = format!(
                    "A goal is unfinished: {} Use /goal edit <objective>, /goal clear, or /goal --replace <objective>.",
                    sentence(&existing.objective)
                );
                return CommandOutcome::reply(current, text, true);
            }
            let replaced = unfinished.is_some();
            let goal = new_goal(&spec, now, origin);
            let budget = goal
                .token_budget
                .map(|b| {
                    format!(
                        "Token budget: {} cumulative; the final model call may exceed it. ",
                        format_token_count(b)
                    )
                })
                .unwrap_or_default();
            let reply = format!(
                "{}: {} {budget}{}",
                if replaced {
                    "Goal replaced"
                } else {
                    "Goal started"
                },
                sentence(&goal.objective),
                limit_note("the goal strip shows its progress.")
            );
            CommandOutcome {
                goal: Some(goal),
                changed: true,
                reply,
                warning: settings.automatic_turns.is_none(),
                intent: Some((IntentKind::Start, None)),
                interrupt: false,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Turn end (§3.5, §3.6)
// ---------------------------------------------------------------------------

/// What a finished turn did, as the run task tallied it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnTally {
    /// Assistant messages completed.
    pub messages: u32,
    pub tokens: u64,
    /// A tool was called.
    pub tool_called: bool,
    /// The visible assistant text (bounded).
    pub text: String,
}

/// How a turn ended, for the goal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnEnd {
    Completed,
    Interrupted,
    Errored(Option<String>),
}

/// What the turn's end did to the goal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TurnOutcome {
    pub changed: bool,
    /// Create a continuation.
    pub continue_goal: bool,
    /// Tell the owner (the session row's notice).
    pub notice: Option<String>,
}

/// Apply a finished turn to `goal` (`owned`: the turn was the goal's own).
pub fn on_turn_end(
    goal: &mut ChatGoal,
    end: &TurnEnd,
    tally: &TurnTally,
    owned: bool,
    settings: &GoalSettings,
    now: i64,
) -> TurnOutcome {
    use goal_status::*;
    let mut out = TurnOutcome::default();
    if !goal.is_active() {
        return out;
    }
    out.changed = true;
    goal.tokens_used = goal.tokens_used.saturating_add(tally.tokens);
    goal.updated_at = now;
    match end {
        TurnEnd::Interrupted => {
            goal.status = PAUSED.into();
            goal.waiting = None;
            goal.pending = None;
            goal.stopped_reason = Some("The turn was stopped".into());
            settle_clock(goal, now);
            out.notice = Some(format!("Goal paused: {}", goal.objective));
            return out;
        }
        TurnEnd::Errored(error) => {
            let detail = error.as_deref().map(|e| one_line(e, 160));
            let with = |prefix: &str| match &detail {
                Some(d) => format!("{prefix}: {d}"),
                None => prefix.to_owned(),
            };
            goal.pending = None;
            if error.as_deref().is_some_and(is_usage_limit_error) {
                if settings.retry_usage_limits {
                    goal.waiting = Some(GoalWait {
                        reason: with("Provider usage limit"),
                        resume_at: Some(now + USAGE_LIMIT_RETRY_MS),
                        cause: "usage_limit".into(),
                    });
                    out.notice = Some(
                        "Goal waiting after provider usage limit; it retries in 15 minutes. Pause or clear the goal to stop it."
                            .into(),
                    );
                } else {
                    goal.status = USAGE_LIMITED.into();
                    goal.stopped_reason = Some(with("Provider usage limit"));
                    out.notice = Some(format!("Goal stopped at a usage limit: {}", goal.objective));
                }
            } else if error.as_deref().is_some_and(is_context_overflow) {
                goal.status = BLOCKED.into();
                goal.stopped_reason = Some(with("Context overflow"));
                out.notice = Some(
                    "Goal blocked: the conversation no longer fits the model's context.".into(),
                );
            } else if goal.waiting.is_none() {
                goal.waiting = Some(GoalWait {
                    reason: with("Provider error"),
                    resume_at: None,
                    cause: "provider_error".into(),
                });
                out.notice = Some(format!(
                    "Goal waiting after a provider error{}. Send a message or resume the goal to continue.",
                    detail.map(|d| format!(": {d}")).unwrap_or_default()
                ));
            }
            settle_clock(goal, now);
            return out;
        }
        TurnEnd::Completed => {}
    }
    if owned {
        goal.automatic_responses = goal.automatic_responses.saturating_add(tally.messages);
        if tally.tool_called {
            goal.tool_free_repeats = 0;
            goal.last_tool_free_fingerprint = None;
        } else {
            let fingerprint = fingerprint(&tally.text);
            goal.tool_free_repeats =
                if goal.last_tool_free_fingerprint.as_deref() == Some(fingerprint.as_str()) {
                    goal.tool_free_repeats.saturating_add(1)
                } else {
                    1
                };
            goal.last_tool_free_fingerprint = Some(fingerprint);
        }
    }
    if goal.waiting.is_some() {
        settle_clock(goal, now);
        return out;
    }
    if let Some(stop) = limit_hit(goal, settings, now) {
        out.notice = Some(stop);
        settle_clock(goal, now);
        return out;
    }
    out.continue_goal = true;
    out
}

/// Stop `goal` at the first limit it has passed; the notice when one did.
pub fn limit_hit(goal: &mut ChatGoal, settings: &GoalSettings, now: i64) -> Option<String> {
    use goal_status::*;
    if let Some(budget) = goal.token_budget
        && goal.tokens_used >= budget
    {
        goal.status = BUDGET_LIMITED.into();
        goal.stopped_reason = Some(format!("token budget reached ({})", format_budget(goal)));
        goal.pending = None;
        return Some(format!(
            "Goal token budget reached: {}",
            format_budget(goal)
        ));
    }
    if let Some(budget) = goal.time_budget_secs
        && goal.active_secs_at(now) >= budget
    {
        goal.status = TIME_LIMITED.into();
        goal.stopped_reason = Some(format!("time limit reached ({})", format_duration(budget)));
        goal.pending = None;
        return Some(format!(
            "Goal time limit reached: {}",
            format_duration(budget)
        ));
    }
    if let Some(limit) = settings.automatic_turns
        && goal.automatic_responses >= limit
    {
        goal.status = PAUSED.into();
        goal.safety_pause = Some("continuation_limit".into());
        goal.stopped_reason = Some(format!(
            "continuation_limit ({} of {limit} automatic model responses; {} tokens)",
            goal.automatic_responses,
            format_token_count(goal.tokens_used)
        ));
        goal.pending = None;
        return Some(format!(
            "Automatic-work limit reached: {} of {limit} responses. Goal progress is saved with {} cumulative tokens. Resume the goal to continue.",
            goal.automatic_responses,
            format_token_count(goal.tokens_used)
        ));
    }
    if let Some(limit) = settings.no_progress_turns
        && goal.tool_free_repeats >= limit
    {
        goal.status = PAUSED.into();
        goal.safety_pause = Some("no_progress".into());
        goal.stopped_reason = Some(format!(
            "no_progress (no progress across {} automatic runs)",
            goal.tool_free_repeats
        ));
        goal.pending = None;
        return Some(
            "Goal paused: no progress across repeated automatic turns. Resume the goal to continue."
                .into(),
        );
    }
    None
}

/// A non-goal message reached the chat (§3.5): it wakes a waiting goal,
/// supersedes a pending continuation and, when a person wrote it, starts a
/// new safety epoch. Returns whether the goal changed.
pub fn on_input(goal: &mut ChatGoal, by_person: bool, now: i64) -> bool {
    if !goal.is_active() {
        return false;
    }
    let mut changed = goal.pending.take().is_some();
    if goal.waiting.take().is_some() {
        changed = true;
    }
    if by_person
        && (goal.automatic_responses != 0
            || goal.tool_free_repeats != 0
            || goal.safety_pause.is_some())
    {
        reset_safety_epoch(goal);
        changed = true;
    }
    if changed {
        settle_clock(goal, now);
    }
    changed
}

// ---------------------------------------------------------------------------
// Tools (pi-goal src/tools.ts)
// ---------------------------------------------------------------------------

/// A goal tool's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolReply {
    pub text: String,
    /// The call took effect (Pi ends the turn: `terminate`).
    pub accepted: bool,
}

/// Check and apply a goal tool call to the chat's goal (pi-goal's checks,
/// in its order). The goal is changed only when the call is accepted.
pub fn apply_tool(goal: Option<&mut ChatGoal>, tool: &str, args: &Value, now: i64) -> ToolReply {
    apply_tool_with_min_wait(goal, tool, args, now, MIN_GOAL_WAIT_DELAY_MS)
}

pub(crate) fn apply_tool_with_min_wait(
    goal: Option<&mut ChatGoal>,
    tool: &str,
    args: &Value,
    now: i64,
    min_wait_delay_ms: u64,
) -> ToolReply {
    let text_arg = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned()
    };
    let goal_id = text_arg("goal_id");
    let reject = |prefix: &str, reason: &str| ToolReply {
        text: format!("{prefix}{reason}."),
        accepted: false,
    };
    match tool {
        GOAL_COMPLETE => {
            let prefix = "Goal completion rejected: ";
            let Some(goal) = goal else {
                return reject(prefix, "no active goal");
            };
            if let Some(reason) = id_rejection(goal, &goal_id) {
                return reject(prefix, reason);
            }
            if !goal.is_active() {
                return reject(prefix, &format!("goal is {}, not active", goal.status));
            }
            let summary = text_arg("summary");
            let reason = if summary.is_empty() {
                Some("summary is empty")
            } else if summary.chars().count() > MAX_SUMMARY {
                Some("summary is too long")
            } else if is_contradictory_summary(&summary) {
                Some("summary says the goal is not complete")
            } else {
                None
            };
            if let Some(reason) = reason {
                return reject(prefix, reason);
            }
            goal.status = goal_status::COMPLETE.into();
            goal.summary = Some(summary.clone());
            goal.waiting = None;
            goal.pending = None;
            goal.stopped_reason = None;
            settle_clock(goal, now);
            ToolReply {
                text: format!("Goal complete: {summary}"),
                accepted: true,
            }
        }
        GOAL_BLOCKED => {
            let prefix = "goal_blocked rejected: ";
            let Some(goal) = goal else {
                return reject(prefix, "no active goal");
            };
            if let Some(reason) = id_rejection(goal, &goal_id) {
                return reject(prefix, reason);
            }
            if !goal.is_active() {
                return reject(prefix, &format!("goal is {}, not active", goal.status));
            }
            let reason = text_arg("reason");
            let evidence = text_arg("evidence");
            if reason.is_empty() {
                return reject(prefix, "reason is empty");
            }
            if reason.chars().count() > MAX_BLOCKER_REASON {
                return reject(prefix, "reason is too long");
            }
            if evidence.is_empty() {
                return reject(prefix, "evidence is empty");
            }
            if evidence.chars().count() > MAX_BLOCKER_EVIDENCE {
                return reject(prefix, "evidence is too long");
            }
            let repeated = match args.get("repeated_turns") {
                Some(v) if v.is_i64() || v.is_u64() => v.as_i64(),
                Some(v) => v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64),
                None => None,
            };
            let Some(repeated) = repeated else {
                return reject(prefix, "repeated_turns must be a whole number");
            };
            if repeated < 3 {
                return reject(prefix, "repeated_turns must be at least 3");
            }
            goal.status = goal_status::BLOCKED.into();
            goal.stopped_reason = Some(reason.clone());
            goal.waiting = None;
            goal.pending = None;
            settle_clock(goal, now);
            ToolReply {
                text: format!("Goal blocked: {reason}"),
                accepted: true,
            }
        }
        GOAL_WAIT => {
            let prefix = "goal_wait rejected: ";
            let Some(goal) = goal else {
                return reject(prefix, "no active goal");
            };
            if let Some(reason) = id_rejection(goal, &goal_id) {
                return reject(prefix, reason);
            }
            if !goal.is_active() {
                return reject(prefix, &format!("goal is {}, not active", goal.status));
            }
            if goal.waiting.is_some() {
                return reject(prefix, "goal is already waiting");
            }
            let reason = text_arg("reason");
            if reason.is_empty() {
                return reject(prefix, "reason is empty");
            }
            if reason.chars().count() > MAX_WAIT_REASON {
                return reject(prefix, "reason is too long");
            }
            let requested = match args.get("resume_after_ms") {
                None | Some(Value::Null) => None,
                Some(value) => match value.as_u64() {
                    Some(ms) if (1..=MAX_GOAL_WAIT_DELAY_MS).contains(&ms) => Some(ms),
                    _ => {
                        return reject(
                            prefix,
                            &format!(
                                "resume_after_ms must be a whole number from 1 to {MAX_GOAL_WAIT_DELAY_MS}"
                            ),
                        );
                    }
                },
            };
            let effective = requested.map(|ms| ms.max(min_wait_delay_ms));
            goal.waiting = Some(GoalWait {
                reason: reason.clone(),
                resume_at: effective.map(|ms| now + ms as i64),
                cause: "tool".into(),
            });
            goal.pending = None;
            settle_clock(goal, now);
            let text = match (requested, effective) {
                (Some(requested), Some(effective)) if requested != effective => format!(
                    "Goal waiting: {reason}\nRequested resume_after_ms {requested} was clamped to {effective}."
                ),
                _ => format!("Goal waiting: {reason}"),
            };
            ToolReply {
                text,
                accepted: true,
            }
        }
        other => reject(
            "Goal tool rejected: ",
            &format!("{other} is not a goal tool"),
        ),
    }
}

/// pi-goal `goalIdRejectionReason`.
fn id_rejection(goal: &ChatGoal, requested: &str) -> Option<&'static str> {
    if requested.is_empty() {
        Some("missing goal_id")
    } else if requested.chars().count() > MAX_GOAL_ID_LENGTH {
        Some("goal_id is too long")
    } else if requested != goal.id {
        Some("goal_id does not match the active goal")
    } else {
        None
    }
}

/// pi-goal `isContradictoryCompletionSummary` (its lookbehind written out:
/// "could not complete" is no contradiction).
pub fn is_contradictory_summary(summary: &str) -> bool {
    static NOT_DONE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(\bcould\s)?\bnot\s+(?:yet\s+)?(?:complete|completed|done|finished)\b")
            .unwrap()
    });
    static OTHERS: LazyLock<[Regex; 2]> = LazyLock::new(|| {
        [
            Regex::new(r"(?i)\bstill\s+(?:incomplete|failing|failing\s+tests?|fails?)\b").unwrap(),
            Regex::new(r"(?i)\btests?\s+(?:still\s+)?fail(?:ing)?\b").unwrap(),
        ]
    });
    NOT_DONE
        .captures_iter(summary)
        .any(|caps| caps.get(1).is_none())
        || OTHERS.iter().any(|re| re.is_match(summary))
}

// ---------------------------------------------------------------------------
// Errors (pi-goal src/errors.ts, pi-ai utils/overflow.js)
// ---------------------------------------------------------------------------

/// pi-goal `USAGE_LIMIT_GOAL_ERROR_PATTERNS`, plus Claude Code's own usage
/// limit wording (the driver's errored `result`).
pub fn is_usage_limit_error(message: &str) -> bool {
    static PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r"(?i)usage[_\s-]*(?:limit|cap)|chatgpt.{0,32}usage",
            r"(?i)quota.{0,32}(?:reached|exceeded|exhausted|depleted)|(?:reached|exceeded|exhausted|depleted).{0,32}quota",
            r"(?i)insufficient[_\s-]*(?:quota|credits?)|out of credits|out of budget|available balance|payment required",
            r"(?i)(?:credit|balance).{0,32}(?:low|exhausted|depleted)|billing",
            // Claude Code: "Claude AI usage limit reached|…", "You've hit your limit · resets 5pm".
            r"(?i)hit your (?:\w+ )?limit|rate[_\s-]*limit.{0,32}(?:reached|exceeded)",
        ]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect()
    });
    PATTERNS.iter().any(|re| re.is_match(message))
}

/// pi-ai `isContextOverflow`'s error patterns (`OVERFLOW_PATTERNS`, minus
/// its non-overflow exclusions).
pub fn is_context_overflow(message: &str) -> bool {
    static PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r"prompt (?:is )?too long",
            r"prompt exceeds max length",
            r"request_too_large",
            r"input is too long for requested model",
            r"exceeds the context window",
            r"exceeds (?:the )?(?:model'?s )?maximum context length(?: of [\d,]+ tokens?|\s*\([\d,]+\))",
            r"context window exceeded",
            r"input token count.*exceeds the maximum",
            r"maximum prompt length is \d+",
            r"reduce the length of the messages",
            r"maximum context length is \d+ tokens",
            r"exceeds (?:the )?maximum allowed input length of [\d,]+ tokens?",
            r"input \(\d+ tokens\) is longer than the model'?s context length \(\d+ tokens\)",
            r"exceeds the limit of \d+",
            r"exceeds the available context size",
            r"greater than the context length",
            r"context window exceeds limit",
            r"exceeded model token limit",
            r"too large for model with \d+ maximum context length",
            r"prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?",
            r"model_context_window_exceeded",
            r"prompt too long; exceeded (?:max )?context length",
            r"range of input length should be",
            r"context[_ ]length[_ ]exceeded",
            r"too many tokens",
            r"token limit exceeded",
            r"^(?:[\w -]+ API error \(413\):|413(?:\s|:|$))",
        ]
        .iter()
        .map(|p| Regex::new(&format!("(?i){p}")).unwrap())
        .collect()
    });
    static NOT: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            r"(?i)^(Throttling error|Service unavailable):",
            r"(?i)rate limit",
            r"(?i)too many requests",
        ]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect()
    });
    !NOT.iter().any(|re| re.is_match(message)) && PATTERNS.iter().any(|re| re.is_match(message))
}

// ---------------------------------------------------------------------------
// Safety fingerprint (pi-goal src/safety.ts)
// ---------------------------------------------------------------------------

/// pi-goal `normalizeVisibleAssistantOutput` (without NFKC: no Unicode
/// normalization crate in the engine; lowercase, collapsed whitespace and
/// control/format characters dropped as there).
pub fn normalize_output(text: &str) -> String {
    let lowered = text.to_lowercase();
    let collapsed = lowered.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned: String = collapsed
        .chars()
        .filter(|c| !c.is_control() && !is_format_char(*c))
        .collect();
    let trimmed = cleaned.trim().to_owned();
    if trimmed
        .chars()
        .all(|c| c.is_whitespace() || is_punctuation(c))
    {
        String::new()
    } else {
        trimmed
    }
}

fn is_format_char(c: char) -> bool {
    matches!(c, '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}')
}

fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(
            c,
            '…' | '—' | '–' | '。' | '，' | '、' | '！' | '？' | '：' | '；'
        )
}

/// pi-goal `fingerprintVisibleAssistantOutput`.
pub fn fingerprint(text: &str) -> String {
    let digest = Sha256::digest(normalize_output(text).as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Contract (§3.3)
// ---------------------------------------------------------------------------

/// The doc's contract marker for the active contract of `goal`.
pub fn active_contract_marker(goal: &ChatGoal) -> String {
    let digest = Sha256::digest(prompts::active_contract(&goal.into()).as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("active:{hex}")
}

pub const CONTRACT_INACTIVE: &str = "inactive";
pub const CONTRACT_STALE: &str = "stale";

/// The contract a manual message must carry ahead of its text, and the
/// marker to store once it is sent; `None`: the agent has the current one.
pub fn contract_for_message(
    goal: Option<&ChatGoal>,
    stored: Option<&str>,
) -> Option<(String, String)> {
    match goal.filter(|goal| goal.is_active()) {
        Some(goal) => {
            let marker = active_contract_marker(goal);
            (stored != Some(marker.as_str()))
                .then(|| (prompts::active_contract(&goal.into()), marker))
        }
        None => matches!(stored, Some(s) if s.starts_with("active:") || s == CONTRACT_STALE).then(
            || {
                (
                    prompts::INACTIVE_CONTRACT.to_owned(),
                    CONTRACT_INACTIVE.to_owned(),
                )
            },
        ),
    }
}

/// `contract` ahead of a message's text (a hidden block the agent reads).
pub fn with_contract(contract: &str, text: &str) -> String {
    format!("<goal_contract>\n{contract}\n</goal_contract>\n\n{text}")
}

// ---------------------------------------------------------------------------
// Chats that had a pi-goal goal (§3.9)
// ---------------------------------------------------------------------------

/// The goal a Pi session file's last pi-goal `goal-state` entry leaves
/// unfinished, carried over as `paused` (counters reset, a new id); `None`
/// for no entry, a cleared or complete goal, or a legacy queue state.
pub fn carry_over_pi_goal(session_file: &Path, now: i64) -> Option<ChatGoal> {
    let text = std::fs::read_to_string(session_file).ok()?;
    let mut last: Option<Value> = None;
    for line in text.lines() {
        if !line.contains("\"customType\":\"goal-state\"") {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry.get("type").and_then(Value::as_str) == Some("custom")
            && entry.get("customType").and_then(Value::as_str) == Some("goal-state")
        {
            last = entry.get("data").cloned();
        }
    }
    let data = last?;
    // A legacy queue (pi-goal's `queue`/`pendingAction`, or a `queued` goal)
    // is not carried, as pi-goal itself no longer runs it.
    if data.get("queue").is_some() || data.get("pendingAction").is_some() {
        return None;
    }
    let goal = data.get("goal")?;
    let status = goal.get("status")?.as_str()?;
    if matches!(status, "complete" | "queued") {
        return None;
    }
    let objective = goal.get("text")?.as_str()?.trim();
    if objective.is_empty() || objective.chars().count() > GOAL_OBJECTIVE_MAX {
        return None;
    }
    let mut carried = new_goal(
        &GoalSpec {
            objective: objective.to_owned(),
            tokens: goal
                .get("tokenBudget")
                .and_then(Value::as_u64)
                .filter(|b| *b > 0),
            time_secs: None,
        },
        now,
        GoalOrigin::Owner,
    );
    carried.status = goal_status::PAUSED.into();
    carried.active_since = None;
    carried.stopped_reason = Some("Carried over from the previous goal extension".into());
    Some(carried)
}

#[cfg(test)]
mod tests;
