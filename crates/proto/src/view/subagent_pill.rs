//! The subagent pill above the composer (desktop `subagents::trigger_label`,
//! iOS `SubagentCounts.compact`): one glyph for the most pressing state, then
//! every state the chat's subagents are in, so a failed run beside a finished
//! one reads "1 failed · 1 done", not "1 failed" (round 6 N2). Shared by both
//! clients through protocol/vectors/subagent-pill-v1.json.

/// How many of a chat's subagents are in each state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubagentPillCounts {
    pub running: usize,
    pub starting: usize,
    pub stale: usize,
    pub done: usize,
    pub failed: usize,
}

/// The pill's glyph: the most pressing state present (running, then
/// starting, stale, failed; all settled: done).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentPillLead {
    Running,
    Starting,
    Stale,
    Failed,
    Done,
}

impl SubagentPillLead {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Starting => "starting",
            Self::Stale => "stale",
            Self::Failed => "failed",
            Self::Done => "done",
        }
    }
}

/// The states in the order the pill names them, with their words.
const ORDER: [(SubagentPillLead, &str); 5] = [
    (SubagentPillLead::Running, "running"),
    (SubagentPillLead::Starting, "starting"),
    (SubagentPillLead::Stale, "stale"),
    (SubagentPillLead::Failed, "failed"),
    (SubagentPillLead::Done, "done"),
];

impl SubagentPillCounts {
    fn of(&self, state: SubagentPillLead) -> usize {
        match state {
            SubagentPillLead::Running => self.running,
            SubagentPillLead::Starting => self.starting,
            SubagentPillLead::Stale => self.stale,
            SubagentPillLead::Failed => self.failed,
            SubagentPillLead::Done => self.done,
        }
    }

    pub fn total(&self) -> usize {
        ORDER.iter().map(|(state, _)| self.of(*state)).sum()
    }
}

/// The pill's lead state and its words. Every state present is named, in a
/// fixed order ("2 running · 1 failed · 3 done"); a chat whose subagents all
/// finished says how many by the catalogue's `subagent` group ("1
/// subagent", "5 subagents").
pub fn subagent_pill(counts: &SubagentPillCounts) -> (SubagentPillLead, String) {
    let lead = ORDER
        .iter()
        .map(|(state, _)| *state)
        .find(|state| *state != SubagentPillLead::Done && counts.of(*state) > 0)
        .unwrap_or(SubagentPillLead::Done);
    if lead == SubagentPillLead::Done {
        let words = super::group_count("subagent", counts.done)
            .unwrap_or_else(|| format!("{} subagents", counts.done));
        return (lead, words);
    }
    let words = ORDER
        .iter()
        .filter(|(state, _)| counts.of(*state) > 0)
        .map(|(state, word)| format!("{} {word}", counts.of(*state)))
        .collect::<Vec<_>>()
        .join(" · ");
    (lead, words)
}
