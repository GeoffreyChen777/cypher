//! Tool summaries / chips and the working-indicator flavour (pure).

use gpui::SharedString;

use super::{
    CHIP_GAP, CHIP_HEIGHT, CHIPS_TOP_PAD, DETAIL_SEPARATOR, OUTPUT_BODY_PAD, OUTPUT_LINE_HEIGHT,
    Row, RowKind, ToolDetail, ToolItem, fnv1a, tool_detail,
};

/// The ToolGroup summary line — "Ran 3 commands · edited 2 files".
///
/// The rule lives in `cypher_proto::view` so the terminal viewport reports the
/// same summary; this only adapts the row model's [`ToolItem`] to it.
pub fn tool_group_summary(tools: &[ToolItem]) -> String {
    tools_summary(tools, 0)
}

/// Structured `[icon] count` items for a ToolGroup header.
pub fn tool_group_summary_items(tools: &[ToolItem]) -> Vec<cypher_proto::view::SummaryItem> {
    tools_summary_items(tools, 0)
}

fn as_summary_tools(tools: &[ToolItem]) -> Vec<cypher_proto::view::SummaryTool<'_>> {
    tools
        .iter()
        .map(|t| cypher_proto::view::SummaryTool {
            call: &t.call,
            is_error: t.is_error,
            outcome: t.permission.as_ref().map(|p| p.outcome),
            blocked_first: t.blocked_first,
        })
        .collect()
}

/// A run's summary line over its tools and thoughts, by the shared rule
/// (`protocol/vectors/tool-summary-v1.json`, cypher_proto `run_summary`): a
/// call permission control held back is not a failure, a denied call counts
/// only as denied, and outcomes are counted on their own:
/// "Ran 3 commands · 2 outside the sandbox · 1 denied".
pub fn tools_summary(tools: &[ToolItem], thoughts: usize) -> String {
    cypher_proto::view::run_summary(&as_summary_tools(tools), thoughts)
}

/// Structured `[icon] count` items for a run or tool-group summary header
/// (`protocol/vectors/tool-summary-v1.json`, cypher_proto `run_summary_items`).
pub fn tools_summary_items(
    tools: &[ToolItem],
    thoughts: usize,
) -> Vec<cypher_proto::view::SummaryItem> {
    cypher_proto::view::run_summary_items(&as_summary_tools(tools), thoughts)
}

/// Layout metrics for the compact frameless-capsule summary header (single 26px row).
pub(super) const SUMMARY_ICON_SIZE: f32 = 12.5;
pub(super) const SUMMARY_CLUSTER_ICON_GAP: f32 = 2.0;
pub(super) const SUMMARY_PAIR_GAP: f32 = 4.0;
pub(super) const SUMMARY_PILL_HEIGHT: f32 = 20.0;
pub(super) const SUMMARY_PILL_RADIUS: f32 = 6.0;
pub(super) const SUMMARY_PILL_PX_WITH_COUNT: f32 = 6.5;
pub(super) const SUMMARY_PILL_PX_ICON_ONLY: f32 = 5.0;
pub(super) const SUMMARY_PILL_BG_ALPHA: f32 = 0.055;
pub(super) const SUMMARY_PILL_HOVER_BG_ALPHA: f32 = 0.09;
/// Shared frameless fill alphas for transcript history bars (tool chips,
/// nested thought chips, Question/Permission, Saved to memory) — matches the
/// summary overview capsules so passive history rows share one quiet surface.
pub(super) const CHIP_SURFACE_BG_ALPHA: f32 = SUMMARY_PILL_BG_ALPHA;
pub(super) const CHIP_SURFACE_HOVER_BG_ALPHA: f32 = SUMMARY_PILL_HOVER_BG_ALPHA;
/// Subtle hover wash on an expandable tool chip's header inside its card
/// (composites over `CHIP_SURFACE_BG_ALPHA` to ~`0.088`, matching `0.09`
/// without recoloring an open detail body below).
pub(super) const CHIP_HEADER_HOVER_WASH_ALPHA: f32 = 0.035;
/// Frameless danger wash for `error_chip` (replaces the former 0.05 fill + 0.16 border).
pub(super) const ERROR_CHIP_BG_ALPHA: f32 = 0.09;
pub(super) const SUMMARY_ITEM_GAP: f32 = 5.0;
/// Subtle `·` dot separator width between main capsules and status/permission capsules.
pub(super) const SUMMARY_SEP_W: f32 = 8.0;
/// Chevron box (8px) + gap after chevron (8px) + trailing padding (4px).
pub(super) const SUMMARY_CHEVRON_OVERHEAD: f32 = super::render::CHEVRON_BOX + 8.0 + 4.0;
/// Conservative width per tabular 11.5px digit so a narrow pane folds into `+N`
/// before ever clipping mid-number.
const SUMMARY_DIGIT_W: f32 = 7.5;
const SUMMARY_ITEM_PAD: f32 = 1.0;

fn digit_count(n: usize) -> usize {
    if n < 10 {
        1
    } else if n < 100 {
        2
    } else if n < 1000 {
        3
    } else {
        n.to_string().len()
    }
}

fn summary_item_width(item: &cypher_proto::view::SummaryItem) -> f32 {
    let n_icons = item.icons.len().max(1);
    let icons_w =
        n_icons as f32 * SUMMARY_ICON_SIZE + (n_icons - 1) as f32 * SUMMARY_CLUSTER_ICON_GAP;
    let show_count = item.count > 1;
    let count_w = if show_count {
        SUMMARY_PAIR_GAP + digit_count(item.count) as f32 * SUMMARY_DIGIT_W
    } else {
        0.0
    };
    let pad_x = if show_count || n_icons > 1 {
        SUMMARY_PILL_PX_WITH_COUNT
    } else {
        SUMMARY_PILL_PX_ICON_ONLY
    };
    icons_w + count_w + pad_x * 2.0 + SUMMARY_ITEM_PAD
}

fn summary_overflow_width(hidden: usize) -> f32 {
    (1 + digit_count(hidden)) as f32 * SUMMARY_DIGIT_W
        + SUMMARY_PILL_PX_WITH_COUNT * 2.0
        + SUMMARY_ITEM_PAD
}

fn summary_prefix_width(items: &[cypher_proto::view::SummaryItem], count: usize) -> f32 {
    let mut width = 0.0;
    for (ix, item) in items.iter().take(count).enumerate() {
        if ix > 0 {
            width += SUMMARY_ITEM_GAP;
            if item.kind.is_status() && !items[ix - 1].kind.is_status() {
                width += SUMMARY_SEP_W + SUMMARY_ITEM_GAP;
            }
        }
        width += summary_item_width(item);
    }
    width
}

/// How many leading summary items fit cleanly within `column_px` on a single
/// 26px row; trailing items beyond the returned count fold into `+N`.
pub(super) fn fit_summary_items(
    items: &[cypher_proto::view::SummaryItem],
    column_px: f32,
) -> usize {
    if items.len() <= 1 {
        return items.len();
    }
    let avail = (column_px - SUMMARY_CHEVRON_OVERHEAD).max(0.0);
    if summary_prefix_width(items, items.len()) <= avail {
        return items.len();
    }
    for k in (1..items.len()).rev() {
        let hidden = items.len() - k;
        let needed =
            summary_prefix_width(items, k) + SUMMARY_ITEM_GAP + summary_overflow_width(hidden);
        if needed <= avail {
            return k;
        }
    }
    1
}

/// Hover tooltip for a narrow header's `+N` overflow badge.
pub(super) fn summary_overflow_tooltip(hidden: &[cypher_proto::view::SummaryItem]) -> String {
    hidden
        .iter()
        .map(|item| item.label.as_str())
        .collect::<Vec<_>>()
        .join(" · ")
}

// `single_line` and the per-kind chip label/detail are shared with the terminal
// viewport (`cypher_proto::view`): a tool must be named identically on every
// surface, and the one-line collapse is needed for the same reason in both (a
// literal newline breaks gpui's ellipsis logic and would be a cursor move in a
// cell grid).
pub use cypher_proto::view::{single_line, tool_chip_content};

/// Analytic expanded-chips height — no measurement needed for the fold tween.
pub fn chips_height(count: usize) -> f32 {
    if count == 0 {
        return 0.0;
    }
    CHIPS_TOP_PAD + count as f32 * CHIP_HEIGHT + (count as f32 - 1.0) * CHIP_GAP
}

/// Height of the frameless local screenshot preview inside an expanded
/// `desktop_screenshot` chip (click to enlarge in the full-size lightbox).
pub const DESKTOP_SCREENSHOT_PREVIEW_HEIGHT: f32 = 132.0;
/// Compact neutral fallback/loading row height when the local screenshot
/// scratch file is missing, expired, or from another device.
pub const DESKTOP_SCREENSHOT_FALLBACK_HEIGHT: f32 = 22.0;
/// Vertical gap between the screenshot preview/fallback row and its metadata
/// summary lines.
pub const DESKTOP_SCREENSHOT_SECTION_GAP: f32 = 8.0;
/// Vertical padding around an expanded `desktop_screenshot` body (`py(10) × 2`).
pub const DESKTOP_SCREENSHOT_BODY_PAD: f32 = 20.0;

/// Analytic height of an expanded `desktop_screenshot` chip detail.
pub fn desktop_screenshot_detail_height(preview_ready: bool, summary_lines: usize) -> f32 {
    let preview_h = if preview_ready {
        DESKTOP_SCREENSHOT_PREVIEW_HEIGHT
    } else {
        DESKTOP_SCREENSHOT_FALLBACK_HEIGHT
    };
    let meta_h = if summary_lines > 0 {
        DESKTOP_SCREENSHOT_SECTION_GAP + summary_lines as f32 * OUTPUT_LINE_HEIGHT
    } else {
        0.0
    };
    DETAIL_SEPARATOR + DESKTOP_SCREENSHOT_BODY_PAD + preview_h + meta_h
}

/// Analytic height an open detail adds to its chip's card (separator + body),
/// accounting for whether a `desktop_screenshot`'s local thumbnail is loaded.
pub fn chip_detail_height(detail: &ToolDetail, desktop_preview_ready: bool) -> f32 {
    if let ToolDetail::DesktopScreenshot { summary_lines, .. } = detail {
        return desktop_screenshot_detail_height(desktop_preview_ready, summary_lines.len());
    }
    let body = match detail {
        ToolDetail::Output {
            lines,
            truncated_by,
        } => {
            let rows = lines.len() + usize::from(*truncated_by > 0);
            rows as f32 * OUTPUT_LINE_HEIGHT + OUTPUT_BODY_PAD
        }
        ToolDetail::Diff { file, .. } => crate::changes::body_height(file),
        ToolDetail::Stats { stats } => stats.len() as f32 * OUTPUT_LINE_HEIGHT + OUTPUT_BODY_PAD,
        ToolDetail::DesktopScreenshot { .. } => unreachable!(),
    };
    DETAIL_SEPARATOR + body
}

/// Analytic height an open detail adds to its chip's card (separator + body)
/// — output blocks by line count, diff blocks via the changes pane's own
/// [`crate::changes::body_height`]. The chip's own [`CHIP_HEIGHT`] is already
/// counted by [`chips_height`].
pub fn detail_height(detail: &ToolDetail) -> f32 {
    chip_detail_height(detail, false)
}

/// Height of the "Show full output/diff" affordance row appended below an
/// open detail whose full payload lives in the sidecar (chat2-sync A3).
pub const BLOB_AFFORDANCE_HEIGHT: f32 = 24.0;

/// Height of the "Show N earlier tool calls" row that stands in for the chips
/// a group's cap keeps folded (and for the "Show fewer" row once revealed).
pub const OVERFLOW_ROW_HEIGHT: f32 = 26.0;

/// How many leading chips a group folds away: the cap keeps the LAST `limit`
/// calls (the ones the agent just ran), `limit == 0` keeps every call, and a
/// revealed group (`revealed`) hides nothing. The cap is strict — one call
/// over it folds too, so a group never shows more calls than the setting.
pub fn hidden_tool_count(total: usize, limit: u32, revealed: bool) -> usize {
    if revealed || limit == 0 {
        return 0;
    }
    total.saturating_sub(limit as usize)
}

/// Line cap for a FETCHED full output (a defensive ceiling, not a doc cap —
/// the harness bounds outputs at 4KiB, so this is rarely reached).
const FULL_OUTPUT_MAX_LINES: usize = 400;

/// Build the upgraded detail from a fetched sidecar blob. Diff blobs parse
/// the `ToolDiff` JSON through the same pipeline as inline diffs; output
/// blobs render (near-)uncapped — fetching past the summary was the point.
pub(super) fn blob_detail(text: &str, is_diff: bool) -> Option<ToolDetail> {
    if is_diff {
        let diff: cypher_proto::ToolDiff = serde_json::from_str(text).ok()?;
        return tool_detail(None, Some(&diff), None);
    }
    let mut lines: Vec<SharedString> = text
        .lines()
        .map(|l| SharedString::from(l.to_owned()))
        .collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return None;
    }
    let truncated_by = lines.len().saturating_sub(FULL_OUTPUT_MAX_LINES);
    lines.truncate(FULL_OUTPUT_MAX_LINES);
    Some(ToolDetail::Output {
        lines,
        truncated_by,
    })
}

/// Compact byte size for the fetch affordance label ("812 B", "12 KB").
pub(super) fn format_kb(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

// ---------------------------------------------------------------------------
// Working indicator flavour (pure; rendered by the shell strip)
// ---------------------------------------------------------------------------

/// Rotating flavour vocabulary (20 words / 7s, seeded per chat).
pub const FLAVOUR_WORDS: [&str; 20] = [
    "Thinking",
    "Pondering",
    "Scheming",
    "Brewing",
    "Weaving",
    "Tinkering",
    "Musing",
    "Composing",
    "Sifting",
    "Untangling",
    "Distilling",
    "Sketching",
    "Plotting",
    "Riffing",
    "Combobulating",
    "Percolating",
    "Marinating",
    "Noodling",
    "Puzzling",
    "Conjuring",
];
pub const FLAVOUR_ROTATE_SECS: i64 = 7;

/// The flavour word for a seed at an elapsed time.
pub fn flavour_word(seed: u64, elapsed_secs: i64) -> &'static str {
    let step = (elapsed_secs.max(0) / FLAVOUR_ROTATE_SECS) as u64;
    FLAVOUR_WORDS[((seed.wrapping_add(step)) % FLAVOUR_WORDS.len() as u64) as usize]
}

/// A stable per-chat seed.
pub fn flavour_seed(chat_id: &str) -> u64 {
    fnv1a(chat_id.as_bytes())
}

/// The working trailer's "Sending…" bridge: true while an in-flight send is
/// fresher than the session row's turn start — the row still carries the
/// PREVIOUS turn (or none), so a timer would count the send round-trip and
/// restart when the turn actually begins.
pub fn sending_bridge(
    send_started: Option<chrono::DateTime<chrono::Utc>>,
    turn_started: Option<chrono::DateTime<chrono::Utc>>,
) -> bool {
    match (send_started, turn_started) {
        (Some(send), Some(turn)) => turn <= send,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// "1m 32s"-style elapsed formatting.
pub fn format_elapsed(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

/// A throughput reading older than this has stopped describing the stream:
/// the host publishes only while deltas arrive, so a stalled provider leaves
/// the last rate standing.
const THROUGHPUT_STALE_MS: i64 = 3_000;

/// The working trailer's throughput tail: `↓ 3.4k tokens · 52 tok/s`. The
/// live rate shows only while fresh; otherwise (a tool running, a stalled or
/// bursty stream, another device's seconds-old copy) the last finished
/// message's average stands in, and before there is one just the count.
/// Nothing at all before the turn's first output token.
pub fn throughput_label(
    throughput: &cypher_proto::Throughput,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    let fresh = now
        .signed_duration_since(throughput.sampled_at)
        .num_milliseconds()
        <= THROUGHPUT_STALE_MS;
    let rate = throughput
        .tokens_per_second
        .filter(|_| fresh)
        .or(throughput.average_tokens_per_second);
    if throughput.output_tokens == 0 && rate.is_none() {
        return None;
    }
    let tokens = crate::composer::context_ring::format_tokens(throughput.output_tokens);
    Some(match rate {
        Some(rate) => format!("↓ {tokens} tokens · {rate} tok/s"),
        None => format!("↓ {tokens} tokens"),
    })
}

/// Turns shorter than this carry no work rule: the label is a record of time
/// spent, and sub-second work reads as noise ("Worked for 0s").
const WORKED_MIN_SECS: i64 = 1;

/// The settled turn's "Worked for …" label, from the entry's own span
/// (`createdAt` → `completedAt`, the latter stamped when the segment reached a
/// terminal status). `None` while a turn is still open, on entries written
/// before the stamp existed, on a clock that ran backwards, and on turns under
/// [`WORKED_MIN_SECS`].
pub fn worked_label(created_at: i64, completed_at: Option<i64>) -> Option<SharedString> {
    let secs = completed_at?.checked_sub(created_at)?.div_euclid(1000);
    (secs >= WORKED_MIN_SECS)
        .then(|| SharedString::from(format!("Worked for {}", format_elapsed(secs))))
}

/// Where the work rule goes: the start of the entry's TRAILING run of answer
/// text. `None` when the turn ended on a tool/chip (no answer to separate) or
/// never left the text (a plain reply is not a work log).
pub(super) fn worked_rule_at(rows: &[Row]) -> Option<usize> {
    let is_md = |r: &Row| {
        matches!(
            r.kind,
            RowKind::Markdown { .. } | RowKind::LiveMarkdown { .. }
        )
    };
    if !rows.last().is_some_and(is_md) {
        return None;
    }
    let at = rows.iter().rposition(|r| !is_md(r))? + 1;
    // Thinking is work done before the answer, but a reply that only thought
    // first is still a plain reply, not a work log.
    let is_thought = |r: &Row| {
        matches!(
            r.kind,
            RowKind::Thought { .. } | RowKind::ThoughtBlock { .. }
        )
    };
    rows[..at].iter().any(|r| !is_thought(r)).then_some(at)
}
