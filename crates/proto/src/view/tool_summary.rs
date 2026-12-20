//! A run's summary line and compact icon-strip items with what permission
//! control did, from `protocol/vectors/tool-summary-v1.json` (compiled in), so
//! the desktop, the terminal and iOS (`toolGroupSummary`, which carries the
//! same file) count a denied, blocked or escalated call the same way.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::{PermissionOutcome, ToolCall};

const TABLE_JSON: &str = include_str!("../../../../protocol/vectors/tool-summary-v1.json");

#[derive(Deserialize)]
struct Table {
    icons: SummaryIcons,
    outcomes: Vec<OutcomeRow>,
}

#[derive(Deserialize)]
struct SummaryIcons {
    thought: String,
    failed: String,
    fallback: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OutcomeRow {
    outcome: PermissionOutcome,
    words: String,
    icon: String,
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

/// What a structured summary-header item represents, so UI can distinguish
/// tool-group and thought counts from failure and permission-outcome badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SummaryItemKind {
    Group,
    Thought,
    Failed,
    Outside,
    Blocked,
    Denied,
}

impl SummaryItemKind {
    /// Whether this item is a status or permission badge (`failed`, `outside`,
    /// `blocked`, `denied`), rather than a tool-group or thought count.
    pub fn is_status(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Outside | Self::Blocked | Self::Denied
        )
    }

    /// The permission outcome for an outcome badge, if any.
    pub fn outcome(self) -> Option<PermissionOutcome> {
        match self {
            Self::Outside => Some(PermissionOutcome::Outside),
            Self::Blocked => Some(PermissionOutcome::Blocked),
            Self::Denied => Some(PermissionOutcome::Denied),
            Self::Group | Self::Thought | Self::Failed => None,
        }
    }

    fn from_outcome(outcome: PermissionOutcome) -> Self {
        match outcome {
            PermissionOutcome::Outside => Self::Outside,
            PermissionOutcome::Blocked => Self::Blocked,
            PermissionOutcome::Denied => Self::Denied,
            // Allowed has no row in tool-summary-v1.json `outcomes`.
            PermissionOutcome::Allowed => Self::Group,
        }
    }
}

/// One compact `[icon] count` entry in a run or tool-group summary header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryItem {
    pub kind: SummaryItemKind,
    /// An `icons` id from `protocol/vectors/tool-display-v1.json`.
    pub icon: String,
    pub count: usize,
    /// Standalone human-readable label for tooltips and accessibility (e.g.
    /// `"Ran 7 commands"`, `"15 thoughts"`, `"1 outside the sandbox"`). When
    /// multiple groups share an icon, their phrases are joined with `" · "`.
    pub label: String,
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

/// Structured `[icon] count` items for a run or tool-group summary header,
/// preserving exact counting semantics from `tool-summary-v1.json` and
/// collapsing duplicate icon ids in first-seen order (summing counts and
/// joining tooltip labels with `" · "`).
pub fn run_summary_items(tools: &[SummaryTool<'_>], thoughts: usize) -> Vec<SummaryItem> {
    struct Pending {
        kind: SummaryItemKind,
        icon: &'static str,
        count: usize,
        phrases: Vec<String>,
    }

    let push_or_merge = |list: &mut Vec<Pending>,
                         kind: SummaryItemKind,
                         icon: &'static str,
                         count: usize,
                         phrase: String| {
        if let Some(existing) = list.iter_mut().find(|item| item.icon == icon) {
            existing.count += count;
            existing.phrases.push(phrase);
        } else {
            list.push(Pending {
                kind,
                icon,
                count,
                phrases: vec![phrase],
            });
        }
    };

    let counts = super::tool_chips::group_counts(
        tools
            .iter()
            .filter(|t| row(t.outcome).is_none_or(|r| r.counts_kind))
            .map(|t| t.call),
    );
    let mut pending: Vec<Pending> = Vec::new();
    for group in &super::tool_catalogue().groups {
        let Some(&n) = counts.get(group.id.as_str()) else {
            continue;
        };
        if n == 0 {
            continue;
        }
        let words = if n == 1 {
            group.one.clone()
        } else {
            group.many.replace("{n}", &n.to_string())
        };
        push_or_merge(
            &mut pending,
            SummaryItemKind::Group,
            group.icon.as_str(),
            n,
            format!("{} {words}", group.verb),
        );
    }
    if thoughts > 0 {
        push_or_merge(
            &mut pending,
            SummaryItemKind::Thought,
            TABLE.icons.thought.as_str(),
            thoughts,
            super::tool_chips::plural(thoughts, "thought", "thoughts"),
        );
    }
    let failed = tools
        .iter()
        .filter(|t| t.is_error && !outcome_held(t.outcome))
        .count();
    if failed > 0 {
        push_or_merge(
            &mut pending,
            SummaryItemKind::Failed,
            TABLE.icons.failed.as_str(),
            failed,
            format!("{failed} failed"),
        );
    }
    for r in &TABLE.outcomes {
        let n = tools
            .iter()
            .filter(|t| t.outcome == Some(r.outcome) || (r.blocked_first && t.blocked_first))
            .count();
        if n > 0 {
            push_or_merge(
                &mut pending,
                SummaryItemKind::from_outcome(r.outcome),
                r.icon.as_str(),
                n,
                format!("{n} {}", r.words),
            );
        }
    }
    if pending.is_empty() {
        push_or_merge(
            &mut pending,
            SummaryItemKind::Group,
            TABLE.icons.fallback.as_str(),
            tools.len(),
            super::tool_chips::plural(tools.len(), "tool", "tools"),
        );
    }
    pending
        .into_iter()
        .map(|item| SummaryItem {
            kind: item.kind,
            icon: item.icon.to_owned(),
            count: item.count,
            label: super::tool_chips::capitalize_joined(&item.phrases),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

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
        let catalogue = crate::view::tool_catalogue();
        let all_icon_ids: HashSet<&str> = catalogue.icons.iter().map(|i| i.id.as_str()).collect();

        // Every summary icon id exists in tool-display-v1.json, and all
        // distinct summary icon ids (groups + thought/failed/fallback +
        // outcomes) map 1-to-1 to both desktop SVGs and iOS SF Symbols so
        // desktop and iOS never render duplicate glyphs in one header.
        let mut summary_icons: Vec<&str> =
            catalogue.groups.iter().map(|g| g.icon.as_str()).collect();
        summary_icons.push(TABLE.icons.thought.as_str());
        summary_icons.push(TABLE.icons.failed.as_str());
        summary_icons.push(TABLE.icons.fallback.as_str());
        for outcome in &TABLE.outcomes {
            summary_icons.push(outcome.icon.as_str());
        }
        let mut by_desktop: HashMap<&str, &str> = HashMap::new();
        let mut by_sf: HashMap<&str, &str> = HashMap::new();
        for id in summary_icons {
            assert!(
                all_icon_ids.contains(id),
                "summary icon `{id}` is missing from tool-display-v1.json `icons`"
            );
            let resolved = crate::view::tool_icon(id);
            if let Some(prev) = by_desktop.insert(resolved.desktop.as_str(), id) {
                assert_eq!(
                    prev, id,
                    "summary icons `{prev}` and `{id}` collide on desktop SVG `{}`",
                    resolved.desktop
                );
            }
            if let Some(prev) = by_sf.insert(resolved.sf_symbol.as_str(), id) {
                assert_eq!(
                    prev, id,
                    "summary icons `{prev}` and `{id}` collide on SF Symbol `{}`",
                    resolved.sf_symbol
                );
            }
        }

        let v: serde_json::Value = serde_json::from_str(VECTOR).unwrap();
        let cases = v["cases"].as_array().unwrap();
        assert!(cases.len() >= 9);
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
            let items = run_summary_items(&tools, thoughts);
            let expected: Vec<SummaryItem> = serde_json::from_value(case["items"].clone())
                .unwrap_or_else(|err| panic!("{name}: items parse: {err}"));
            assert_eq!(items, expected, "{name}: items");
            let mut seen_ids = HashSet::new();
            let mut seen_desktops = HashSet::new();
            let mut seen_sfs = HashSet::new();
            for item in &items {
                assert!(
                    seen_ids.insert(item.icon.as_str()),
                    "{name}: duplicate icon id {}",
                    item.icon
                );
                let resolved = crate::view::tool_icon(&item.icon);
                assert!(
                    seen_desktops.insert(resolved.desktop.as_str()),
                    "{name}: duplicate desktop SVG {}",
                    resolved.desktop
                );
                assert!(
                    seen_sfs.insert(resolved.sf_symbol.as_str()),
                    "{name}: duplicate SF Symbol {}",
                    resolved.sf_symbol
                );
            }
        }
    }

    #[test]
    fn empty_summary_items_falls_back_to_tools_icon() {
        assert_eq!(
            run_summary_items(&[], 0),
            vec![SummaryItem {
                kind: SummaryItemKind::Group,
                icon: "tool".into(),
                count: 0,
                label: "0 tools".into(),
            }]
        );
    }
}
