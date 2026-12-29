//! Bounded Accessibility (`AXUIElement`) tree model, pruning/capping, and ephemeral ref table.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::error::{DesktopError, DesktopResult};
use crate::types::Rect;

/// Hard upper bound on ephemeral AX refs (`e1..e150`) issued per snapshot.
pub const MAX_AX_REFS: usize = 150;
/// Default maximum AX tree traversal depth.
pub const DEFAULT_AX_MAX_DEPTH: usize = 12;
/// Hard maximum AX tree traversal depth.
pub const MAX_AX_DEPTH: usize = 24;
/// Default maximum emitted nodes per AX snapshot.
pub const DEFAULT_AX_MAX_NODES: usize = 400;
/// Hard maximum emitted nodes per AX snapshot.
pub const MAX_AX_NODES: usize = 1_000;
/// Maximum Unicode scalar values kept for any single title/label/value string.
pub const MAX_AX_TEXT_CHARS: usize = 256;

const STALE_REF_HISTORY_CAP: usize = 1_024;

/// Bounds and filtering options for `desktop_inspect_ui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AxInspectOptions {
    pub max_depth: usize,
    pub max_nodes: usize,
    pub max_refs: usize,
    pub include_non_interactive: bool,
}

impl Default for AxInspectOptions {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_AX_MAX_DEPTH,
            max_nodes: DEFAULT_AX_MAX_NODES,
            max_refs: MAX_AX_REFS,
            include_non_interactive: true,
        }
    }
}

impl AxInspectOptions {
    /// Return a copy clamped to the crate's hard safety limits.
    pub fn clamped(self) -> Self {
        Self {
            max_depth: self.max_depth.clamp(1, MAX_AX_DEPTH),
            max_nodes: self.max_nodes.clamp(1, MAX_AX_NODES),
            max_refs: self.max_refs.clamp(1, MAX_AX_REFS),
            include_non_interactive: self.include_non_interactive,
        }
    }
}

/// One node in an Accessibility UI tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<String>,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subrole: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Rect>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    /// An embedded button has no general-purpose AX mutation capability.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub press_only: bool,
    /// Opaque handle token linking this node back to a native `AXUIElementRef` in the
    /// active snapshot generation. Populated by the macOS bridge; never exposed to callers.
    #[serde(default, skip_serializing)]
    pub native_token: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<UiNode>,
}

fn default_true() -> bool {
    true
}

impl UiNode {
    /// Construct a minimal node with the given AX role.
    pub fn new(role: impl Into<String>) -> Self {
        Self {
            ref_id: None,
            role: role.into(),
            subrole: None,
            title: None,
            label: None,
            value: None,
            enabled: true,
            focused: false,
            bounds: None,
            actions: Vec::new(),
            press_only: false,
            native_token: None,
            children: Vec::new(),
        }
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    pub fn with_bounds(mut self, bounds: Rect) -> Self {
        self.bounds = Some(bounds);
        self
    }

    pub fn with_actions<I, S>(mut self, actions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.actions = actions.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_children(mut self, children: Vec<UiNode>) -> Self {
        self.children = children;
        self
    }

    pub fn with_native_token(mut self, token: u64) -> Self {
        self.native_token = Some(token);
        self
    }

    /// True if this node represents a password / secure text entry control.
    pub fn is_secure_field(&self) -> bool {
        self.role == "AXSecureTextField" || self.subrole.as_deref() == Some("AXSecureTextField")
    }

    /// True if this node has an interactive role or exposes a direct AX action.
    pub fn is_interactive(&self) -> bool {
        if self.actions.iter().any(|a| is_interactive_action(a)) {
            return true;
        }
        is_interactive_role(&self.role)
    }

    fn has_meaningful_text(&self) -> bool {
        self.title.is_some() || self.label.is_some() || self.value.is_some()
    }
}

/// Complete pruned Accessibility tree snapshot returned by `desktop_inspect_ui`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiTreeSnapshot {
    pub generation: u64,
    pub pid: u32,
    pub window_id: Option<u32>,
    pub bundle_id: Option<String>,
    pub app_name: String,
    pub root: UiNode,
    pub node_count: usize,
    pub ref_count: usize,
    pub truncated: bool,
}

impl UiTreeSnapshot {
    /// Render a compact indented outline suitable for model consumption.
    pub fn format_compact(&self) -> String {
        let mut out = String::new();
        write_node_outline(&self.root, 0, &mut out);
        out
    }
}

fn write_node_outline(node: &UiNode, indent: usize, out: &mut String) {
    for _ in 0..indent {
        out.push_str("  ");
    }
    if let Some(ref_id) = &node.ref_id {
        out.push('[');
        out.push_str(ref_id);
        out.push_str("] ");
    }
    out.push_str(&node.role);
    if let Some(title) = &node.title {
        out.push_str(" \"");
        out.push_str(title);
        out.push('"');
    } else if let Some(label) = &node.label {
        out.push_str(" (");
        out.push_str(label);
        out.push(')');
    }
    if let Some(value) = &node.value {
        out.push_str(" val=\"");
        out.push_str(value);
        out.push('"');
    }
    if node.focused {
        out.push_str(" *focused*");
    }
    if !node.enabled {
        out.push_str(" [disabled]");
    }
    if node.press_only && node.ref_id.is_some() {
        out.push_str(" [ax_press only]");
    }
    out.push('\n');
    for child in &node.children {
        write_node_outline(child, indent + 1, out);
    }
}

/// One entry in [`UiRefTable`] mapping an ephemeral ref (`e1..e150`) to its target metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiRefEntry {
    pub ref_id: String,
    pub generation: u64,
    pub pid: u32,
    pub window_id: Option<u32>,
    pub bundle_id: Option<String>,
    pub role: String,
    pub title: Option<String>,
    pub bounds: Option<Rect>,
    pub actions: Vec<String>,
    #[serde(default)]
    pub press_only: bool,
    #[serde(skip)]
    pub native_token: Option<u64>,
}

/// Generation-tracked table of ephemeral AX refs (`e1..e150`).
///
/// Replacing or invalidating the table retires all earlier refs so accidental reuse
/// yields [`DesktopError::StaleRef`] rather than targeting a wrong element.
#[derive(Debug, Clone, Default)]
pub struct UiRefTable {
    generation: u64,
    pid: Option<u32>,
    window_id: Option<u32>,
    entries: HashMap<String, UiRefEntry>,
    stale_refs: HashSet<String>,
}

impl UiRefTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub const fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub const fn window_id(&self) -> Option<u32> {
        self.window_id
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> impl Iterator<Item = &UiRefEntry> {
        self.entries.values()
    }

    /// Replace the active ref set with a new snapshot generation.
    pub fn replace(
        &mut self,
        generation: u64,
        pid: u32,
        window_id: Option<u32>,
        entries: Vec<UiRefEntry>,
    ) {
        self.retire_active_refs();
        self.generation = generation;
        self.pid = Some(pid);
        self.window_id = window_id;
        for entry in entries {
            self.stale_refs.remove(&entry.ref_id);
            self.entries.insert(entry.ref_id.clone(), entry);
        }
    }

    /// Invalidate all active refs (for example on window switch, turn end, or Esc abort).
    pub fn invalidate(&mut self) -> u64 {
        self.retire_active_refs();
        self.generation = self.generation.saturating_add(1);
        self.pid = None;
        self.window_id = None;
        self.generation
    }

    /// Resolve a ref against the current active snapshot.
    pub fn resolve(&self, ref_id: &str) -> DesktopResult<&UiRefEntry> {
        self.resolve_with_generation(ref_id, None)
    }

    /// Resolve a ref, optionally asserting that it came from `expected_generation`.
    pub fn resolve_with_generation(
        &self,
        ref_id: &str,
        expected_generation: Option<u64>,
    ) -> DesktopResult<&UiRefEntry> {
        let key = ref_id.trim();
        if key.is_empty() {
            return Err(DesktopError::InvalidArgument {
                detail: "ref_id must not be empty".to_string(),
            });
        }
        if let Some(expected) = expected_generation
            && expected != self.generation
        {
            return Err(DesktopError::StaleRef {
                ref_id: key.to_string(),
                detail: format!(
                    "ref belonged to snapshot generation {expected}, current generation is {}",
                    self.generation
                ),
            });
        }
        if let Some(entry) = self.entries.get(key) {
            return Ok(entry);
        }
        if self.stale_refs.contains(key) {
            return Err(DesktopError::StaleRef {
                ref_id: key.to_string(),
                detail: format!(
                    "ref was invalidated; re-run desktop_inspect_ui (current generation {})",
                    self.generation
                ),
            });
        }
        Err(DesktopError::UnknownRef {
            ref_id: key.to_string(),
        })
    }

    fn retire_active_refs(&mut self) {
        if self.stale_refs.len() > STALE_REF_HISTORY_CAP {
            self.stale_refs.clear();
        }
        for key in self.entries.keys() {
            self.stale_refs.insert(key.clone());
        }
        self.entries.clear();
    }
}

/// Output of [`prune_and_cap_tree`].
#[derive(Debug, Clone)]
pub struct PrunedUiTree {
    pub root: UiNode,
    pub refs: Vec<UiRefEntry>,
    pub node_count: usize,
    pub ref_count: usize,
    pub truncated: bool,
}

/// Prune empty layout wrappers, redact secure text fields, truncate long strings,
/// enforce depth/node/ref caps, and assign sequential refs `e1..e{max_refs}`.
pub fn prune_and_cap_tree(
    raw_root: UiNode,
    generation: u64,
    pid: u32,
    window_id: Option<u32>,
    bundle_id: Option<&str>,
    options: &AxInspectOptions,
) -> PrunedUiTree {
    let opts = options.clamped();
    let mut state = PruneState {
        opts,
        truncated: false,
    };

    // Pass 1: sanitize, redact, enforce depth cap, and prune/collapse empty layout wrappers.
    let cleaned_root = clean_node(raw_root, 0, true, &mut state).unwrap_or_else(|| {
        let mut fallback = UiNode::new("AXWindow");
        fallback.enabled = true;
        fallback
    });

    // Pass 2: enforce `max_nodes` and assign sequential refs `e1..e{max_refs}` in pre-order.
    let mut emitter = EmitState {
        opts,
        generation,
        pid,
        window_id,
        bundle_id: bundle_id.map(str::to_string),
        node_count: 0,
        ref_count: 0,
        truncated: state.truncated,
        refs: Vec::new(),
    };
    let final_root =
        emit_bounded(cleaned_root, &mut emitter).unwrap_or_else(|| UiNode::new("AXWindow"));

    PrunedUiTree {
        root: final_root,
        refs: emitter.refs,
        node_count: emitter.node_count,
        ref_count: emitter.ref_count,
        truncated: emitter.truncated,
    }
}

struct PruneState {
    opts: AxInspectOptions,
    truncated: bool,
}

struct EmitState {
    opts: AxInspectOptions,
    generation: u64,
    pid: u32,
    window_id: Option<u32>,
    bundle_id: Option<String>,
    node_count: usize,
    ref_count: usize,
    truncated: bool,
    refs: Vec<UiRefEntry>,
}

fn clean_node(
    mut node: UiNode,
    depth: usize,
    is_root: bool,
    state: &mut PruneState,
) -> Option<UiNode> {
    node.ref_id = None;
    node.title = sanitize_text(node.title);
    node.label = sanitize_text(node.label);
    if node.is_secure_field() {
        node.value = None;
    } else {
        node.value = sanitize_text(node.value);
    }

    // Deduplicate actions while preserving order.
    let mut seen_actions = HashSet::new();
    node.actions.retain(|a| seen_actions.insert(a.clone()));

    let raw_children = std::mem::take(&mut node.children);
    if depth >= state.opts.max_depth {
        if !raw_children.is_empty() {
            state.truncated = true;
        }
    } else {
        for child in raw_children {
            if let Some(cleaned) = clean_node(child, depth + 1, false, state) {
                node.children.push(cleaned);
            }
        }
    }

    if is_root {
        return Some(node);
    }

    let interactive = node.is_interactive();
    let has_text = node.has_meaningful_text();
    let is_wrapper = is_collapsible_container_role(&node.role);

    if !interactive && !has_text && !node.focused {
        if node.children.is_empty() {
            // Empty decorative / structural leaf — drop it.
            return None;
        }
        if is_wrapper && node.children.len() == 1 {
            // Single-child anonymous wrapper — lift the child to avoid burning depth.
            return node.children.pop();
        }
    }

    if !state.opts.include_non_interactive
        && !interactive
        && !node.focused
        && node.children.is_empty()
    {
        return None;
    }

    Some(node)
}

fn emit_bounded(mut node: UiNode, state: &mut EmitState) -> Option<UiNode> {
    if state.node_count >= state.opts.max_nodes {
        state.truncated = true;
        return None;
    }
    state.node_count += 1;

    // Native token 0 denotes an observation-only node (embedded renderer or
    // protected field). None is also used by non-native backends.
    let should_ref = node.is_interactive() && node.native_token != Some(0);
    if should_ref {
        if state.ref_count < state.opts.max_refs {
            state.ref_count += 1;
            let ref_id = format!("e{}", state.ref_count);
            node.ref_id = Some(ref_id.clone());
            state.refs.push(UiRefEntry {
                ref_id,
                generation: state.generation,
                pid: state.pid,
                window_id: state.window_id,
                bundle_id: state.bundle_id.clone(),
                role: node.role.clone(),
                title: node.title.clone().or_else(|| node.label.clone()),
                bounds: node.bounds,
                actions: node.actions.clone(),
                press_only: node.press_only,
                native_token: node.native_token,
            });
        } else {
            state.truncated = true;
        }
    }

    let children = std::mem::take(&mut node.children);
    for child in children {
        if state.node_count >= state.opts.max_nodes {
            state.truncated = true;
            break;
        }
        if let Some(emitted) = emit_bounded(child, state) {
            node.children.push(emitted);
        }
    }

    Some(node)
}

fn sanitize_text(raw: Option<String>) -> Option<String> {
    let text = raw?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut chars = trimmed.chars();
    let prefix: String = chars.by_ref().take(MAX_AX_TEXT_CHARS).collect();
    if chars.next().is_some() {
        let mut truncated: String = prefix
            .chars()
            .take(MAX_AX_TEXT_CHARS.saturating_sub(1))
            .collect();
        truncated.push('…');
        Some(truncated)
    } else {
        Some(prefix)
    }
}

fn is_interactive_action(action: &str) -> bool {
    matches!(
        action,
        "AXPress"
            | "AXConfirm"
            | "AXPick"
            | "AXShowMenu"
            | "AXIncrement"
            | "AXDecrement"
            | "AXCancel"
            | "AXRaise"
    )
}

fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "AXButton"
            | "AXLink"
            | "AXTextField"
            | "AXTextArea"
            | "AXSecureTextField"
            | "AXSearchField"
            | "AXCheckBox"
            | "AXRadioButton"
            | "AXPopUpButton"
            | "AXComboBox"
            | "AXMenuItem"
            | "AXMenuButton"
            | "AXMenuBarItem"
            | "AXTab"
            | "AXSlider"
            | "AXIncrementor"
            | "AXSwitch"
            | "AXDisclosureTriangle"
            | "AXColorWell"
            | "AXDateField"
    )
}

fn is_collapsible_container_role(role: &str) -> bool {
    matches!(
        role,
        "AXGroup"
            | "AXSplitGroup"
            | "AXScrollArea"
            | "AXLayoutArea"
            | "AXLayoutItem"
            | "AXUnknown"
            | "AXGenericElement"
    )
}
