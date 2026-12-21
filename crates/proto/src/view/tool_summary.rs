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

/// Maximum number of distinct top tool-category icons shown inside the
/// combined `Tools` cluster capsule.
pub const SUMMARY_CLUSTER_MAX_ICONS: usize = 3;

/// What a structured summary-header capsule represents, so UI can distinguish
/// tool-cluster and thought capsules from failure and permission-outcome
/// capsules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SummaryItemKind {
    Tools,
    Thought,
    Failed,
    Outside,
    Blocked,
    Denied,
}

impl SummaryItemKind {
    /// Whether this item is a status or permission badge (`failed`, `outside`,
    /// `blocked`, `denied`), rather than a tool-cluster or thought capsule.
    pub fn is_status(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Outside | Self::Blocked | Self::Denied
        )
    }

    /// The permission outcome for an outcome capsule, if any.
    pub fn outcome(self) -> Option<PermissionOutcome> {
        match self {
            Self::Outside => Some(PermissionOutcome::Outside),
            Self::Blocked => Some(PermissionOutcome::Blocked),
            Self::Denied => Some(PermissionOutcome::Denied),
            Self::Tools | Self::Thought | Self::Failed => None,
        }
    }

    fn from_outcome(outcome: PermissionOutcome) -> Self {
        match outcome {
            PermissionOutcome::Outside => Self::Outside,
            PermissionOutcome::Blocked => Self::Blocked,
            PermissionOutcome::Denied => Self::Denied,
            // Allowed has no row in tool-summary-v1.json `outcomes`.
            PermissionOutcome::Allowed => Self::Tools,
        }
    }
}

/// One compact frameless capsule in a run or tool-group summary header.
///
/// A `Tools` capsule carries up to [`SUMMARY_CLUSTER_MAX_ICONS`] top
/// tool-category icon ids (ranked by summed count descending, tie-broken by
/// catalogue order) plus the total counted tool calls; all other kinds carry a
/// single icon. UI hides the numeral when `count == 1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryItem {
    pub kind: SummaryItemKind,
    /// Canonical `icons` ids from `protocol/vectors/tool-display-v1.json`
    /// (`1..=3` for `Tools`, `1` for all other kinds).
    pub icons: Vec<String>,
    pub count: usize,
    /// Standalone human-readable label for tooltips and accessibility (e.g.
    /// `"Ran 7 commands and 6 scripts · edited 1 file"`, `"15 thoughts"`,
    /// `"1 outside the sandbox"`).
    pub label: String,
}

fn row(outcome: Option<PermissionOutcome>) -> Option<&'static OutcomeRow> {
    let outcome = outcome?;
    TABLE.outcomes.iter().find(|r| r.outcome == outcome)
}

/// Canonical icon id for thought capsules (`protocol/vectors/tool-summary-v1.json`).
pub fn thought_icon_id() -> &'static str {
    &TABLE.icons.thought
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

/// Structured capsule items for a run or tool-group summary header, preserving
/// exact counting semantics from `tool-summary-v1.json`:
///
/// 1. All counted tool groups merge by canonical icon and collapse into one
///    `Tools` cluster capsule carrying up to [`SUMMARY_CLUSTER_MAX_ICONS`]
///    top icons (count desc, tie-broken by first-seen catalogue order) and the
///    total counted calls.
/// 2. Followed by individual `Thought`, `Failed`, and `outcomes` (`Outside`,
///    `Blocked`, `Denied`) capsules when non-zero.
/// 3. Falls back to a single `Tools` capsule (`icons.fallback`, `"{n} tools"`)
///    only when nothing else emitted.
pub fn run_summary_items(tools: &[SummaryTool<'_>], thoughts: usize) -> Vec<SummaryItem> {
    let counted_calls: Vec<&ToolCall> = tools
        .iter()
        .filter(|t| row(t.outcome).is_none_or(|r| r.counts_kind))
        .map(|t| t.call)
        .collect();
    let counts = super::tool_chips::group_counts(counted_calls.iter().copied());

    // Aggregate counted tool groups by canonical icon id so groups sharing an
    // icon sum before top-K ranking.
    let mut icon_buckets: Vec<(&'static str, usize, usize)> = Vec::new();
    let mut total_tools = 0usize;
    for (group_ix, group) in super::tool_catalogue().groups.iter().enumerate() {
        let Some(&n) = counts.get(group.id.as_str()) else {
            continue;
        };
        if n == 0 {
            continue;
        }
        total_tools += n;
        let icon = group.icon.as_str();
        if let Some(existing) = icon_buckets.iter_mut().find(|(id, _, _)| *id == icon) {
            existing.1 += n;
        } else {
            icon_buckets.push((icon, n, group_ix));
        }
    }

    let mut items: Vec<SummaryItem> = Vec::new();
    if total_tools > 0 {
        icon_buckets.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
        let top_icons: Vec<String> = icon_buckets
            .into_iter()
            .take(SUMMARY_CLUSTER_MAX_ICONS)
            .map(|(icon, _, _)| icon.to_owned())
            .collect();
        let segments = super::tool_chips::kind_segments(counted_calls.into_iter());
        items.push(SummaryItem {
            kind: SummaryItemKind::Tools,
            icons: top_icons,
            count: total_tools,
            label: super::tool_chips::capitalize_joined(&segments),
        });
    }
    if thoughts > 0 {
        items.push(SummaryItem {
            kind: SummaryItemKind::Thought,
            icons: vec![TABLE.icons.thought.clone()],
            count: thoughts,
            label: super::tool_chips::plural(thoughts, "thought", "thoughts"),
        });
    }
    let failed = tools
        .iter()
        .filter(|t| t.is_error && !outcome_held(t.outcome))
        .count();
    if failed > 0 {
        items.push(SummaryItem {
            kind: SummaryItemKind::Failed,
            icons: vec![TABLE.icons.failed.clone()],
            count: failed,
            label: format!("{failed} failed"),
        });
    }
    for r in &TABLE.outcomes {
        let n = tools
            .iter()
            .filter(|t| t.outcome == Some(r.outcome) || (r.blocked_first && t.blocked_first))
            .count();
        if n > 0 {
            items.push(SummaryItem {
                kind: SummaryItemKind::from_outcome(r.outcome),
                icons: vec![r.icon.clone()],
                count: n,
                label: format!("{n} {}", r.words),
            });
        }
    }
    if items.is_empty() {
        items.push(SummaryItem {
            kind: SummaryItemKind::Tools,
            icons: vec![TABLE.icons.fallback.clone()],
            count: tools.len(),
            label: super::tool_chips::plural(tools.len(), "tool", "tools"),
        });
    }
    items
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
        assert_eq!(thought_icon_id(), TABLE.icons.thought.as_str());
        summary_icons.push(thought_icon_id());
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
                assert!(!item.icons.is_empty(), "{name}: empty icons");
                if item.kind == SummaryItemKind::Tools {
                    assert!(
                        item.icons.len() <= SUMMARY_CLUSTER_MAX_ICONS,
                        "{name}: cluster exceeded max icons"
                    );
                } else {
                    assert_eq!(
                        item.icons.len(),
                        1,
                        "{name}: non-tools item must have 1 icon"
                    );
                }
                for icon_id in &item.icons {
                    assert!(
                        seen_ids.insert(icon_id.as_str()),
                        "{name}: duplicate icon id {icon_id}"
                    );
                    let resolved = crate::view::tool_icon(icon_id);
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
    }

    #[test]
    fn empty_summary_items_falls_back_to_tools_icon() {
        assert_eq!(
            run_summary_items(&[], 0),
            vec![SummaryItem {
                kind: SummaryItemKind::Tools,
                icons: vec!["tool".into()],
                count: 0,
                label: "0 tools".into(),
            }]
        );
    }
}
