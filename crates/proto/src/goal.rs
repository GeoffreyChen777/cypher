//! A chat's goal (docs/design/commands.md §3): one objective the engine keeps
//! the chat's agent working toward until a goal tool ends it or a limit
//! stops it. The host stores it as JSON under the chat doc's `meta` map key
//! `goal` (`SessionDoc::goal`), so every device shows it and it survives an
//! engine restart and a Pi ↔ Claude switch. Older clients never read the key.
//!
//! Words and limits follow `@narumitw/pi-goal` 0.55.0, which this replaces.

use serde::{Deserialize, Serialize};

/// The longest objective (pi-goal `src/command.ts` `MAX_OBJECTIVE_LENGTH`).
pub const GOAL_OBJECTIVE_MAX: usize = 4_000;

/// pi-goal's status words, plus Cypher's `time_limited`.
pub mod goal_status {
    pub const ACTIVE: &str = "active";
    pub const PAUSED: &str = "paused";
    pub const BLOCKED: &str = "blocked";
    pub const USAGE_LIMITED: &str = "usage_limited";
    pub const BUDGET_LIMITED: &str = "budget_limited";
    pub const TIME_LIMITED: &str = "time_limited";
    pub const COMPLETE: &str = "complete";
}

/// Why an active goal is quiet (no continuation until it wakes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalWait {
    /// The model's or the engine's reason, shown as the goal's state.
    pub reason: String,
    /// Absolute epoch ms of the safety wake-up; `None`: quiet until a
    /// message or `/goal resume`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_at: Option<i64>,
    /// `tool` (goal_wait), `provider_error` (a turn failed), `usage_limit`
    /// (a provider usage limit with automatic retry on).
    pub cause: String,
}

/// Who set the goal.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum GoalOrigin {
    #[default]
    Owner,
    /// A plan step's session (`bots/work`).
    #[serde(rename_all = "camelCase")]
    Plan { bot_id: String, work_id: String },
}

/// The goal of one chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatGoal {
    /// Rotates on start, replace, edit and resume from a stop: the goal
    /// tools' stale-turn guard (`goal_id`).
    pub id: String,
    pub objective: String,
    /// See [`goal_status`].
    pub status: String,
    pub started_at: i64,
    pub updated_at: i64,
    /// Continuations sent.
    #[serde(default)]
    pub iteration: u32,
    /// Model responses in goal-owned turns this safety epoch.
    #[serde(default)]
    pub automatic_responses: u32,
    #[serde(default)]
    pub tool_free_repeats: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_free_fingerprint: Option<String>,
    /// `continuation_limit` or `no_progress` while a safety limit holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_pause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<u64>,
    #[serde(default)]
    pub tokens_used: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_budget_secs: Option<u64>,
    /// Active time already counted.
    #[serde(default)]
    pub active_secs: u64,
    /// Epoch ms the running clock started; `None` while not active or
    /// waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<GoalWait>,
    /// Why it stopped (a blocker's reason, a limit, an error).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_reason: Option<String>,
    /// goal_complete's summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The continuation intent waiting to be sent (single flight): its id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<String>,
    #[serde(default)]
    pub set_by: GoalOrigin,
}

impl ChatGoal {
    pub fn is_active(&self) -> bool {
        self.status == goal_status::ACTIVE
    }

    /// Active and not waiting: a finished turn continues it.
    pub fn is_running(&self) -> bool {
        self.is_active() && self.waiting.is_none()
    }

    /// A stopped goal `/goal resume` may continue.
    pub fn is_resumable(&self) -> bool {
        matches!(
            self.status.as_str(),
            goal_status::PAUSED
                | goal_status::BLOCKED
                | goal_status::USAGE_LIMITED
                | goal_status::BUDGET_LIMITED
                | goal_status::TIME_LIMITED
        )
    }

    /// Stopped by something only the owner can settle: a blocker the agent
    /// reported (or the engine's, a context overflow). Such a goal goes to
    /// Needs you ([`crate::SessionAsk::for_goal`]); a pause, a limit or a
    /// usage stop stays in the goal strip.
    pub fn needs_owner(&self) -> bool {
        self.status == goal_status::BLOCKED
    }

    /// Active seconds including the running clock at `now` (epoch ms).
    pub fn active_secs_at(&self, now: i64) -> u64 {
        let running = self
            .active_since
            .map(|since| ((now - since).max(0) / 1000) as u64)
            .unwrap_or(0);
        self.active_secs.saturating_add(running)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_goal_round_trips_in_camel_case_and_tolerates_missing_counters() {
        let goal = ChatGoal {
            id: "g1".into(),
            objective: "ship it".into(),
            status: goal_status::ACTIVE.into(),
            started_at: 1,
            updated_at: 2,
            iteration: 3,
            automatic_responses: 4,
            tool_free_repeats: 0,
            last_tool_free_fingerprint: None,
            safety_pause: None,
            token_budget: Some(100_000),
            tokens_used: 5,
            time_budget_secs: None,
            active_secs: 6,
            active_since: Some(7),
            waiting: Some(GoalWait {
                reason: "CI".into(),
                resume_at: Some(9),
                cause: "tool".into(),
            }),
            stopped_reason: None,
            summary: None,
            pending: None,
            set_by: GoalOrigin::Plan {
                bot_id: "b".into(),
                work_id: "w".into(),
            },
        };
        let json = serde_json::to_value(&goal).unwrap();
        assert_eq!(json["automaticResponses"], 4);
        assert_eq!(json["waiting"]["resumeAt"], 9);
        assert_eq!(json["setBy"]["kind"], "plan");
        assert_eq!(json["setBy"]["botId"], "b");
        assert_eq!(serde_json::from_value::<ChatGoal>(json).unwrap(), goal);
        let minimal: ChatGoal = serde_json::from_str(
            r#"{"id":"g","objective":"o","status":"paused","startedAt":1,"updatedAt":1,"later":true}"#,
        )
        .unwrap();
        assert_eq!(minimal.set_by, GoalOrigin::Owner);
        assert!(minimal.is_resumable());
        assert_eq!(minimal.active_secs_at(10_000), 0);
    }
}
