//! A run's summary line with what permission control did, from
//! `protocol/vectors/tool-summary-v1.json` (compiled in), so the desktop, the
//! terminal and iOS (`toolGroupSummary`, which carries the same file) count a
//! denied, blocked or escalated call the same way.

use std::sync::LazyLock;

use serde::Deserialize;

use crate::{PermissionOutcome, ToolCall};

const TABLE_JSON: &str = include_str!("../../../../protocol/vectors/tool-summary-v1.json");

#[derive(Deserialize)]
struct Table {
    outcomes: Vec<OutcomeRow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OutcomeRow {
    outcome: PermissionOutcome,
    words: String,
    /// The call also counts under its tool catalogue group (a denied call
    /// did not run, so it does not).
    counts_kind: bool,
    /// Permission control held the call back: an error is not a failure.
    held: bool,
    /// A row that folded a blocked sandboxed attempt counts here too.
    #[serde(default)]
    blocked_first: bool,
}

static TABLE: LazyLock<Table> =
    LazyLock::new(|| serde_json::from_str(TABLE_JSON).expect("tool-summary-v1.json parses"));

/// One call as a run's summary sees it.
#[derive(Debug, Clone, Copy)]
pub struct SummaryTool<'a> {
    pub call: &'a ToolCall,
    pub is_error: bool,
    pub outcome: Option<PermissionOutcome>,
    /// The row folded an earlier attempt of the same command that the
    /// sandbox blocked.
    pub blocked_first: bool,
}

fn row(outcome: Option<PermissionOutcome>) -> Option<&'static OutcomeRow> {
    let outcome = outcome?;
    TABLE.outcomes.iter().find(|r| r.outcome == outcome)
}

/// Whether permission control held the call back (blocked, denied): it did
/// not fail on its own.
pub fn outcome_held(outcome: Option<PermissionOutcome>) -> bool {
    row(outcome).is_some_and(|r| r.held)
}

/// "Ran 3 commands · 2 thoughts · 1 failed · 1 outside the sandbox · 1 denied".
pub fn run_summary(tools: &[SummaryTool<'_>], thoughts: usize) -> String {
    let mut segments = super::tool_chips::kind_segments(
        tools
            .iter()
            .filter(|t| row(t.outcome).is_none_or(|r| r.counts_kind))
            .map(|t| t.call),
    );
    if thoughts > 0 {
        segments.push(super::tool_chips::plural(thoughts, "thought", "thoughts"));
    }
    let failed = tools
        .iter()
        .filter(|t| t.is_error && !outcome_held(t.outcome))
        .count();
    if failed > 0 {
        segments.push(format!("{failed} failed"));
    }
    for r in &TABLE.outcomes {
        let n = tools
            .iter()
            .filter(|t| t.outcome == Some(r.outcome) || (r.blocked_first && t.blocked_first))
            .count();
        if n > 0 {
            segments.push(format!("{n} {}", r.words));
        }
    }
    if segments.is_empty() {
        segments.push(super::tool_chips::plural(tools.len(), "tool", "tools"));
    }
    super::tool_chips::capitalize_joined(&segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTOR: &str = TABLE_JSON;

    #[test]
    fn background_launch_vectors() {
        let v: serde_json::Value = serde_json::from_str(VECTOR).unwrap();
        let cases = v["background"].as_array().unwrap();
        assert!(cases.len() >= 4);
        for case in cases {
            let call: ToolCall = serde_json::from_value(case["call"].clone()).unwrap();
            assert_eq!(
                crate::view::launched_in_background(&call),
                case["started"].as_bool().unwrap(),
                "{}",
                case["name"]
            );
        }
    }

    #[test]
    fn tool_summary_vectors() {
        let v: serde_json::Value = serde_json::from_str(VECTOR).unwrap();
        let cases = v["cases"].as_array().unwrap();
        assert!(cases.len() >= 5);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let calls: Vec<(ToolCall, bool, Option<PermissionOutcome>, bool)> = case["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| {
                    (
                        serde_json::from_value(t["call"].clone()).unwrap(),
                        t["isError"].as_bool().unwrap_or(false),
                        serde_json::from_value(t["outcome"].clone()).ok(),
                        t["blockedFirst"].as_bool().unwrap_or(false),
                    )
                })
                .collect();
            let tools: Vec<SummaryTool<'_>> = calls
                .iter()
                .map(|(call, is_error, outcome, blocked_first)| SummaryTool {
                    call,
                    is_error: *is_error,
                    outcome: *outcome,
                    blocked_first: *blocked_first,
                })
                .collect();
            let thoughts = case["thoughts"].as_u64().unwrap() as usize;
            assert_eq!(
                run_summary(&tools, thoughts),
                case["summary"].as_str().unwrap(),
                "{name}"
            );
        }
    }
}
