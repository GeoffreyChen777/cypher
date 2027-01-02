//! Tool rows: a tool call's detail (output, script, diff), its wrapped call
//! block, and a diff tool's patch as a renderable file diff.

use std::sync::Arc;

use cypher_proto::ToolCall;
use gpui::SharedString;

/// One tool invocation inside a group row.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolItem {
    pub call: ToolCall,
    pub is_error: bool,
    pub resolved: bool,
    /// Expandable detail: a code-block of output lines, or a real diff
    /// section rendered by the changes pane's component.
    /// Precomputed here because rows are cached by fingerprint — diffing and
    /// tokenizing per paint would run on every scroll frame.
    pub detail: Option<Arc<ToolDetail>>,
    /// Expandable full-invocation block: the complete tool call (whole
    /// command / pattern / URL / input JSON) that the chip header collapses
    /// to one truncated line. Rendered above `detail` in the open card.
    /// Precomputed for the same reason as `detail`.
    pub invocation: Option<Arc<ToolDetail>>,
    /// Sidecar key of the full output (chat2-sync A3) — the doc carries only
    /// a one-line summary; expanding offers a lazy "Show full output" fetch.
    pub output_ref: Option<SharedString>,
    /// Full-output size, for the affordance label ("Show full output (12 KB)").
    pub output_bytes: Option<u64>,
    /// Sidecar key of the full diff (doc carries only per-file stats).
    pub diff_ref: Option<SharedString>,
    /// Nesting under the call that made this one: 0 for a call the model
    /// made, 1 for a call a Pi codemode script made from inside its run
    /// (deeper if that call made calls of its own). See [`nest_tool_calls`].
    pub depth: u8,
    /// How permission control treated the call: the badge on its row. From
    /// the extension's record, or for a call it has no record of (an MCP
    /// tool) from the answered prompt that gated it.
    pub permission: Option<cypher_proto::ToolPermission>,
    /// The same command ran in the sandbox first and was blocked; that
    /// attempt is folded into this row (its output leads the detail).
    pub blocked_first: bool,
    /// Transient live progress line while the tool is unresolved (e.g., an
    /// in-flight `desktop_run` sub-step); cleared when the tool resolves.
    pub progress: Option<SharedString>,
}

/// Live single-line sub-step progress for an in-flight `desktop_run` chip
/// (`None` for resolved calls or other tools).
pub fn desktop_run_live_progress(tool: &ToolItem) -> Option<&str> {
    if tool.resolved
        || cypher_proto::view::desktop_tool_kind(&tool.call)
            != Some(cypher_proto::view::DesktopToolKind::Run)
    {
        return None;
    }
    tool.progress
        .as_deref()
        .map(str::trim)
        .and_then(cypher_proto::view::desktop_safe_progress)
}

/// Live single-line status shown on the right side of a collapsed in-flight
/// tool chip (`desktop_run` sub-step or `wait` elapsed + check count), paired
/// with its test debug selector. Cleared cleanly once the tool resolves.
pub fn tool_live_progress(tool: &ToolItem) -> Option<(&'static str, String)> {
    if let Some(step) = desktop_run_live_progress(tool) {
        return Some(("desktop-run-live-progress", step.to_owned()));
    }
    if !tool.resolved && cypher_proto::view::is_wait_tool(&tool.call) {
        let raw = tool.progress.as_deref()?.trim();
        if raw.is_empty() {
            return None;
        }
        let text = cypher_proto::view::wait_live_progress(raw).unwrap_or_else(|| raw.to_owned());
        return Some(("wait-live-progress", text));
    }
    None
}

/// A chip's expandable detail payload.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolDetail {
    /// Command/tool output as a code block: verbatim lines (indentation
    /// intact), capped at [`OUTPUT_DETAIL_MAX_LINES`] with a counted tail.
    Output {
        lines: Vec<SharedString>,
        truncated_by: usize,
    },
    /// A file diff, in the changes pane's model: hunks with 3 lines of
    /// context, dual line numbers, and (for recognized languages) syntax
    /// tokens — rendered by `changes::render_file_body`.
    Diff {
        file: Arc<crate::changes::FileDiff>,
        old_text: Option<Arc<str>>,
        new_text: Option<Arc<str>>,
    },
    /// Per-file `+N −N` stat rows — what the thin doc keeps of an edit
    /// (chat2-sync A1). The full diff upgrades this to [`ToolDetail::Diff`]
    /// via the sidecar fetch.
    Stats {
        stats: Arc<Vec<cypher_doc::ToolDiffStat>>,
    },
    /// Local-only `desktop_screenshot` metadata plus an optional local scratch
    /// file path (`screenshotPath`, never synced to `ChatRoom`).
    DesktopScreenshot {
        screenshot_path: Option<SharedString>,
        summary_lines: Vec<SharedString>,
    },
}

/// Max verbatim output lines per chip before the counted tail row.
pub const OUTPUT_DETAIL_MAX_LINES: usize = 24;

/// Max lines of a codemode script's invocation block. The script is the
/// whole point of the call and the doc keeps it (capped at
/// [`cypher_doc::CODEMODE_SCRIPT_MAX_CHARS`]), so it gets more room
/// than a command's echo before the counted tail.
pub const SCRIPT_DETAIL_MAX_LINES: usize = 80;

/// Max diff lines an inline tool-diff detail renders — the detail is one
/// stacked element inside its transcript row, so it must stay bounded
/// (~600 lines ≈ 12.6k px, several screens of context before the cut).
pub const DIFF_DETAIL_MAX_LINES: usize = 600;

/// Per-line height of an output detail block (diff blocks use the changes
/// pane's own [`crate::changes::DIFF_LINE_HEIGHT`]).
pub const OUTPUT_LINE_HEIGHT: f32 = 18.0;

/// Vertical padding of an output detail body (py(6) × 2).
pub(in crate::transcript) const OUTPUT_BODY_PAD: f32 = 12.0;

/// The hairline between an expanded chip's header row and its detail body.
pub(in crate::transcript) const DETAIL_SEPARATOR: f32 = 1.0;

/// Build a tool part's expandable detail, enriching Computer Use `desktop_*`
/// JSON outputs into concise neutral summaries (and a local-only screenshot
/// preview payload for `desktop_screenshot`).
pub fn tool_detail_for_call(
    call: &ToolCall,
    is_error: bool,
    output: Option<&str>,
    diff: Option<&cypher_proto::ToolDiff>,
    diff_stats: Option<&[cypher_doc::ToolDiffStat]>,
) -> Option<ToolDetail> {
    if let Some(kind) = cypher_proto::view::desktop_tool_kind(call) {
        let output = output?;
        if let Some(detail) = desktop_tool_detail(kind, call, output) {
            return Some(detail);
        }
        return tool_detail(
            Some(if is_error {
                "Desktop operation failed"
            } else {
                "Desktop operation finished"
            }),
            None,
            None,
        );
    }
    tool_detail(output, diff, diff_stats)
}

fn desktop_tool_detail(
    kind: cypher_proto::view::DesktopToolKind,
    call: &ToolCall,
    output: &str,
) -> Option<ToolDetail> {
    use cypher_proto::view::DesktopToolKind;
    let value: serde_json::Value = serde_json::from_str(output.trim()).ok()?;
    let had_preview =
        value.get("finalScreenshotPath").is_some() || value.get("screenshotPath").is_some();
    let value = cypher_proto::view::desktop_safe_output(&value);
    let obj = value.as_object()?;
    let detail = match kind {
        DesktopToolKind::Screenshot => desktop_screenshot_detail(call, obj),
        DesktopToolKind::Windows => desktop_windows_detail(obj),
        DesktopToolKind::InspectUi => desktop_inspect_ui_detail(obj),
        DesktopToolKind::Act => desktop_act_detail(obj),
        DesktopToolKind::Run => desktop_run_detail(obj),
    };
    if let Some(path) = obj
        .get("screenshotPath")
        .and_then(serde_json::Value::as_str)
        && !matches!(kind, DesktopToolKind::Screenshot | DesktopToolKind::Run)
    {
        let summary_lines = match detail {
            Some(ToolDetail::Output { lines, .. }) => lines,
            _ => Vec::new(),
        };
        return Some(ToolDetail::DesktopScreenshot {
            screenshot_path: Some(path.to_string().into()),
            summary_lines,
        });
    }
    if had_preview && kind == DesktopToolKind::Run && obj.get("screenshotPath").is_none() {
        let summary_lines = match detail {
            Some(ToolDetail::Output { lines, .. }) => lines,
            _ => Vec::new(),
        };
        return Some(ToolDetail::DesktopScreenshot {
            screenshot_path: None,
            summary_lines,
        });
    }
    detail
}

fn desktop_run_detail(obj: &serde_json::Map<String, serde_json::Value>) -> Option<ToolDetail> {
    let screenshot_path = obj
        .get("finalScreenshotPath")
        .or_else(|| obj.get("final_screenshot_path"))
        .or_else(|| obj.get("screenshotPath"))
        .or_else(|| obj.get("screenshot_path"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| SharedString::from(s.to_owned()));
    let steps = obj.get("steps").and_then(serde_json::Value::as_u64);
    let max_steps = obj
        .get("maxSteps")
        .or_else(|| obj.get("max_steps"))
        .and_then(serde_json::Value::as_u64);
    let aborted = obj
        .get("aborted")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let limit_reached = obj
        .get("limitReached")
        .or_else(|| obj.get("limit_reached"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    let mut meta = Vec::new();
    if aborted {
        meta.push("Aborted".to_owned());
    } else if limit_reached {
        meta.push("Step limit reached".to_owned());
    }
    if let Some(s) = steps {
        match max_steps {
            Some(max) => meta.push(format!("{s}/{max} steps")),
            None if s == 1 => meta.push("1 step".to_owned()),
            None => meta.push(format!("{s} steps")),
        }
    }
    let mut lines: Vec<SharedString> = Vec::new();
    if !meta.is_empty() {
        lines.push(SharedString::from(meta.join(" · ")));
    }
    if let Some(path) = screenshot_path {
        lines.truncate(OUTPUT_DETAIL_MAX_LINES);
        return Some(ToolDetail::DesktopScreenshot {
            screenshot_path: Some(path),
            summary_lines: lines,
        });
    }
    if lines.is_empty() {
        return None;
    }
    let truncated_by = lines.len().saturating_sub(OUTPUT_DETAIL_MAX_LINES);
    lines.truncate(OUTPUT_DETAIL_MAX_LINES);
    Some(ToolDetail::Output {
        lines,
        truncated_by,
    })
}

fn desktop_screenshot_detail(
    call: &ToolCall,
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Option<ToolDetail> {
    let screenshot_path = obj
        .get("screenshotPath")
        .or_else(|| obj.get("screenshot_path"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| SharedString::from(s.to_owned()));

    let coord = obj
        .get("coordinateSpace")
        .or_else(|| obj.get("coordinate_space"))
        .and_then(serde_json::Value::as_object);
    let image_w = coord
        .and_then(|c| c.get("imageWidth").or_else(|| c.get("image_width")))
        .and_then(serde_json::Value::as_u64);
    let image_h = coord
        .and_then(|c| c.get("imageHeight").or_else(|| c.get("image_height")))
        .and_then(serde_json::Value::as_u64);
    let bytes_len = obj
        .get("bytesLen")
        .or_else(|| obj.get("bytes_len"))
        .and_then(serde_json::Value::as_u64);
    let window_id = obj
        .get("windowId")
        .or_else(|| obj.get("window_id"))
        .and_then(serde_json::Value::as_u64);
    let display_id = obj
        .get("displayId")
        .or_else(|| obj.get("display_id"))
        .and_then(serde_json::Value::as_u64);
    let excluded = obj
        .get("excludedWindowCount")
        .or_else(|| obj.get("excluded_window_count"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);

    // Confirm this JSON looks like a desktop_screenshot payload.
    if screenshot_path.is_none()
        && image_w.is_none()
        && bytes_len.is_none()
        && window_id.is_none()
        && display_id.is_none()
    {
        return None;
    }

    // Avoid repeating a window/display id that the chip header already displays.
    let header_has_target = !cypher_proto::view::tool_chip_content(call).1.is_empty();
    let mut parts: Vec<String> = Vec::new();
    if !header_has_target {
        if let Some(id) = window_id {
            parts.push(format!("Window #{id}"));
        } else if let Some(id) = display_id {
            parts.push(format!("Display #{id}"));
        }
    }
    if let (Some(w), Some(h)) = (image_w, image_h) {
        parts.push(format!("{w}×{h} px"));
    }
    if let Some(bytes) = bytes_len {
        parts.push(format_desktop_bytes(bytes));
    }
    if excluded > 0 {
        parts.push(if excluded == 1 {
            "1 blocked window excluded".to_owned()
        } else {
            format!("{excluded} blocked windows excluded")
        });
    }
    let summary_lines = if parts.is_empty() {
        Vec::new()
    } else {
        vec![SharedString::from(parts.join(" · "))]
    };

    Some(ToolDetail::DesktopScreenshot {
        screenshot_path,
        summary_lines,
    })
}

fn desktop_windows_detail(obj: &serde_json::Map<String, serde_json::Value>) -> Option<ToolDetail> {
    if obj.get("deliveryRoute").and_then(serde_json::Value::as_str) == Some("isolated_chrome") {
        return Some(ToolDetail::Output {
            lines: vec![SharedString::from(
                if obj.get("closed").and_then(serde_json::Value::as_bool) == Some(true) {
                    "Isolated Chrome closed"
                } else {
                    "Isolated Chrome · offline page · no existing login"
                },
            )],
            truncated_by: 0,
        });
    }
    if obj.contains_key("launched") {
        let mut lines = vec![SharedString::from(
            if obj.get("launched").and_then(serde_json::Value::as_bool) == Some(true) {
                "Launched application"
            } else {
                "Attached to application"
            },
        )];
        if let Some(win) = obj.get("window").and_then(format_window_summary) {
            lines.push(win.into());
        }
        if let Some(count) = obj.get("nodeCount").and_then(serde_json::Value::as_u64) {
            lines.push(format!("Observed {count} nodes").into());
        }
        return Some(ToolDetail::Output {
            lines,
            truncated_by: 0,
        });
    }
    if let Some(windows) = obj.get("windows").and_then(serde_json::Value::as_array) {
        let mut lines: Vec<SharedString> = Vec::new();
        let count = windows.len();
        let header = match count {
            0 => "No visible windows".to_owned(),
            1 => "1 visible window".to_owned(),
            n => format!("{n} visible windows"),
        };
        lines.push(SharedString::from(header));
        let max_windows = OUTPUT_DETAIL_MAX_LINES.saturating_sub(1);
        for win in windows.iter().take(max_windows) {
            if let Some(line) = format_window_summary(win) {
                lines.push(SharedString::from(line));
            }
        }
        let truncated_by = count.saturating_sub(max_windows);
        return Some(ToolDetail::Output {
            lines,
            truncated_by,
        });
    }
    if let Some(focused) = obj.get("focused")
        && let Some(summary) = format_window_summary(focused)
    {
        return Some(ToolDetail::Output {
            lines: vec![SharedString::from(format!("Focused {summary}"))],
            truncated_by: 0,
        });
    }
    None
}

fn format_window_summary(value: &serde_json::Value) -> Option<String> {
    let map = value.as_object()?;
    let id = map
        .get("windowId")
        .or_else(|| map.get("window_id"))
        .and_then(serde_json::Value::as_u64)?;
    let focused = map
        .get("isFocused")
        .or_else(|| map.get("is_focused"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let mut line = format!("Window #{id}");
    if focused {
        line.push_str(" · focused");
    }
    Some(line)
}

fn desktop_inspect_ui_detail(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Option<ToolDetail> {
    let node_count = obj
        .get("nodeCount")
        .or_else(|| obj.get("node_count"))
        .and_then(serde_json::Value::as_u64);
    let ref_count = obj
        .get("refCount")
        .or_else(|| obj.get("ref_count"))
        .and_then(serde_json::Value::as_u64);
    if node_count.is_none() && ref_count.is_none() {
        return None;
    }
    let mut header_parts: Vec<String> = Vec::new();
    if let Some(nodes) = node_count {
        header_parts.push(if nodes == 1 {
            "1 node".to_owned()
        } else {
            format!("{nodes} nodes")
        });
    }
    if let Some(refs) = ref_count {
        header_parts.push(if refs == 1 {
            "1 ref".to_owned()
        } else {
            format!("{refs} refs")
        });
    }
    if obj
        .get("truncated")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        header_parts.push("truncated".to_owned());
    }
    let mut lines: Vec<SharedString> = Vec::new();
    if !header_parts.is_empty() {
        lines.push(SharedString::from(header_parts.join(" · ")));
    }
    let truncated_by = lines.len().saturating_sub(OUTPUT_DETAIL_MAX_LINES);
    lines.truncate(OUTPUT_DETAIL_MAX_LINES);
    Some(ToolDetail::Output {
        lines,
        truncated_by,
    })
}

fn desktop_act_detail(obj: &serde_json::Map<String, serde_json::Value>) -> Option<ToolDetail> {
    let completed = obj.get("completed")?.as_array()?;
    let mut lines: Vec<SharedString> = Vec::new();
    if completed.is_empty() {
        lines.push(SharedString::from("No actions executed"));
    } else {
        for (ix, step) in completed.iter().enumerate() {
            let map = step.as_object();
            let kind = map
                .and_then(|m| m.get("actionKind").or_else(|| m.get("action_kind")))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("action");
            let label = format!("{}. {kind}", ix + 1);
            lines.push(SharedString::from(label));
        }
    }
    let truncated_by = lines.len().saturating_sub(OUTPUT_DETAIL_MAX_LINES);
    lines.truncate(OUTPUT_DETAIL_MAX_LINES);
    Some(ToolDetail::Output {
        lines,
        truncated_by,
    })
}

fn format_desktop_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Build a tool part's expandable detail. A diff wins over raw output (it is
/// the more structured record of the same action); post-strip docs carry diff
/// STATS instead of inline diff text, which win the same way.
pub fn tool_detail(
    output: Option<&str>,
    diff: Option<&cypher_proto::ToolDiff>,
    diff_stats: Option<&[cypher_doc::ToolDiffStat]>,
) -> Option<ToolDetail> {
    if let Some(diff) = diff {
        let mut file = diff_to_file(diff);
        if file.hunks.is_empty() {
            return None;
        }
        // A transcript diff renders as one stacked element inside its row —
        // cap it so a whole-file rewrite (or fetched full-diff blob) can't
        // build tens of thousands of elements per frame. The changes pane
        // has no such cap; it virtualizes per line.
        crate::changes::truncate_file_lines(&mut file, DIFF_DETAIL_MAX_LINES);
        return Some(ToolDetail::Diff {
            file: Arc::new(file),
            old_text: diff.old_text.as_deref().map(Arc::from),
            new_text: Some(Arc::from(diff.new_text.as_str())),
        });
    }
    if let Some(stats) = diff_stats.filter(|s| !s.is_empty()) {
        return Some(ToolDetail::Stats {
            stats: Arc::new(stats.to_vec()),
        });
    }
    let output = output?;
    let mut lines: Vec<SharedString> = output
        .lines()
        .map(|l| SharedString::from(l.to_owned()))
        .collect();
    // Trim trailing blank output lines so the block hugs its content.
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return None;
    }
    let truncated_by = lines.len().saturating_sub(OUTPUT_DETAIL_MAX_LINES);
    lines.truncate(OUTPUT_DETAIL_MAX_LINES);
    Some(ToolDetail::Output {
        lines,
        truncated_by,
    })
}

/// Columns at which an invocation line soft-wraps into continuation lines.
/// The wrap is char-counted, not measured — block heights must be analytic —
/// so the budget is sized to fit the narrowest useful transcript pane.
pub const CALL_WRAP_COLS: usize = 80;

/// Soft-wrap one raw line into [`CALL_WRAP_COLS`]-char chunks so a long
/// single-line command stays fully readable instead of ellipsizing.
fn wrap_cols(line: &str, cols: usize) -> Vec<SharedString> {
    if line.chars().count() <= cols {
        return vec![SharedString::from(line.to_owned())];
    }
    line.chars()
        .collect::<Vec<_>>()
        .chunks(cols)
        .map(|chunk| SharedString::from(chunk.iter().collect::<String>()))
        .collect()
}

/// An MCP or extension call's kept input as readable lines (cypher_proto
/// `shown_lines`, the catalogue's `keep` column): `Label: value`, a value of
/// several lines (a list, a long task) under its `Label:` line indented, or
/// the catalogue's calm line when the call kept nothing. A line the chip
/// header already shows whole is not repeated; `None` when that was all of
/// them (the header said it all).
fn kept_text(call: &ToolCall) -> Option<String> {
    if let Some(kind) = cypher_proto::view::desktop_tool_kind(call) {
        return desktop_kept_text(kind, call);
    }
    if cypher_proto::view::kept_lines(call).is_empty() {
        return Some(cypher_proto::view::kept_none_line().to_owned());
    }
    let lines = cypher_proto::view::shown_lines(call, header_whole(call));
    if lines.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for line in lines {
        if line.text.contains('\n') {
            out.push(format!("{}:", line.label));
            out.extend(line.text.lines().map(|text| format!("  {text}")));
        } else {
            out.push(format!("{}: {}", line.label, line.text));
        }
    }
    Some(out.join("\n"))
}

/// Non-redundant invocation lines for Computer Use desktop tools: skip fields
/// that the single-line chip header already states (`action`, `windowId`,
/// `displayId`, or a single `desktop_act` action name).
fn desktop_kept_text(kind: cypher_proto::view::DesktopToolKind, call: &ToolCall) -> Option<String> {
    use cypher_proto::view::DesktopToolKind;
    let safe = cypher_doc::sanitize_tool_call(call);
    if kind == DesktopToolKind::Act
        && let ToolCall::Unknown {
            input: Some(input), ..
        } = &safe
    {
        let actions = input["actions"].as_array()?;
        return (actions.len() > 1).then(|| {
            actions
                .iter()
                .enumerate()
                .map(|(i, a)| format!("{}. {}", i + 1, a["type"].as_str().unwrap_or("action")))
                .collect::<Vec<_>>()
                .join("\n")
        });
    }
    let lines = cypher_proto::view::kept_lines(&safe);
    let filtered: Vec<_> = lines
        .into_iter()
        .filter(|line| match kind {
            DesktopToolKind::Windows => !matches!(line.label.as_str(), "Action" | "Window"),
            DesktopToolKind::InspectUi => line.label.as_str() != "Window",
            DesktopToolKind::Screenshot => !matches!(line.label.as_str(), "Window" | "Display"),
            DesktopToolKind::Act => {
                // Header already names a single action; only expand when a
                // multi-action batch was collapsed to `"N actions"`.
                line.text.contains('\n')
            }
            DesktopToolKind::Run => !matches!(line.label.as_str(), "App" | "Goal"),
        })
        .collect();
    if filtered.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for line in filtered {
        if line.text.contains('\n') {
            out.push(format!("{}:", line.label));
            out.extend(line.text.lines().map(|text| format!("  {text}")));
        } else {
            out.push(format!("{}: {}", line.label, line.text));
        }
    }
    Some(out.join("\n"))
}

/// Whether the desktop chip header shows its detail whole. Rows are built
/// (and cached, with analytic heights) independent of the pane's width, so
/// the desktop decides by its width class's char budget in the shared table
/// (`kept.headerChars.desktop`), not by measuring; iOS measures its own.
fn header_whole(call: &ToolCall) -> bool {
    let rules = &cypher_proto::view::tool_catalogue().kept;
    cypher_proto::view::header_whole(call, rules.header_chars(cypher_proto::view::DESKTOP_HEADER))
}

/// Build a chip's full-invocation block — the complete tool call the header
/// truncates to one line: the whole command, pattern, or URL, todo items one
/// per line, a script as its code, an MCP or extension call as the labelled
/// fields the doc keeps of it. A value the chip header already shows whole
/// (cypher_proto `header_shows`: a short one-line command, an edit's path)
/// is not repeated, so such a call has no block. Reuses the output
/// code-block payload so rendering and height stay one implementation.
pub fn call_block(call: &ToolCall) -> Option<ToolDetail> {
    let text: String = match call {
        // A script reads as the code it is, not as its JSON-escaped input.
        ToolCall::Unknown { .. } if cypher_proto::view::codemode_script(call).is_some() => {
            cypher_proto::view::codemode_script(call)
                .unwrap_or_default()
                .to_owned()
        }
        ToolCall::Mcp { .. } | ToolCall::Unknown { .. } => kept_text(call)?,
        // A typed call: its typed fields, the shared rule iOS draws too.
        typed => cypher_proto::view::typed_text(typed)?,
    };
    if cypher_proto::view::header_shows(call, text.trim(), header_whole(call)) {
        return None;
    }
    // Blank lines around the invocation are formatting, not content (a
    // model's script routinely opens with a newline).
    let mut lines: Vec<SharedString> = text
        .lines()
        .skip_while(|l| l.trim().is_empty())
        .flat_map(|l| wrap_cols(l, CALL_WRAP_COLS))
        .collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return None;
    }
    let max_lines = if cypher_proto::view::codemode_script(call).is_some() {
        SCRIPT_DETAIL_MAX_LINES
    } else {
        OUTPUT_DETAIL_MAX_LINES
    };
    let truncated_by = lines.len().saturating_sub(max_lines);
    lines.truncate(max_lines);
    Some(ToolDetail::Output {
        lines,
        truncated_by,
    })
}

/// Reduce an inline [`cypher_proto::ToolDiff`] to the changes pane's
/// [`crate::changes::FileDiff`]: hunks grouped with 3 context lines, dual
/// 1-based line numbers, unified-diff hunk headers, and add/del counts.
pub fn diff_to_file(diff: &cypher_proto::ToolDiff) -> crate::changes::FileDiff {
    use crate::changes::{DiffLine, FileDiff, FileStatus, Hunk, LineKind};
    let old = diff.old_text.as_deref().unwrap_or("");
    let text_diff = similar::TextDiff::from_lines(old, &diff.new_text);
    let mut hunks = Vec::new();
    let (mut additions, mut deletions) = (0u32, 0u32);
    let mut max_line = 0u32;
    for group in text_diff.grouped_ops(3) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        let old_range = first.old_range().start..last.old_range().end;
        let new_range = first.new_range().start..last.new_range().end;
        let header = format!(
            "@@ -{},{} +{},{} @@",
            old_range.start + 1,
            old_range.len(),
            new_range.start + 1,
            new_range.len(),
        );
        let mut lines = Vec::new();
        for op in &group {
            for change in text_diff.iter_changes(op) {
                let kind = match change.tag() {
                    similar::ChangeTag::Delete => {
                        deletions += 1;
                        LineKind::Del
                    }
                    similar::ChangeTag::Insert => {
                        additions += 1;
                        LineKind::Add
                    }
                    similar::ChangeTag::Equal => LineKind::Context,
                };
                let old_no = change.old_index().map(|n| n as u32 + 1);
                let new_no = change.new_index().map(|n| n as u32 + 1);
                max_line = max_line.max(old_no.unwrap_or(0)).max(new_no.unwrap_or(0));
                lines.push(DiffLine {
                    kind,
                    old_no,
                    new_no,
                    text: change.value().trim_end_matches('\n').to_owned(),
                });
            }
        }
        hunks.push(Hunk { header, lines });
    }
    FileDiff {
        path: diff.path.clone(),
        old_path: None,
        status: if diff.old_text.is_none() {
            FileStatus::Added
        } else {
            FileStatus::Modified
        },
        binary: false,
        notices: Vec::new(),
        hunks,
        additions,
        deletions,
        max_line,
    }
}
