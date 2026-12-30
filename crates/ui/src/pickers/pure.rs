//! Pure helpers: the draft config, default resolution, labels + traits
//! summary, folder-browser navigation and the model/harness catalog hygiene.

use super::*;

/// Everything a new chat is configured with before the first send. The folder
/// and device come from the selected SPACE — the draft only carries the git
/// extras (ref + checkout kind) and the run config.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DraftConfig {
    pub harness: Option<HarnessId>,
    pub model: Option<String>,
    pub reasoning: Option<ReasoningLevel>,
    /// option id → choice id (only non-defaults are meaningful).
    pub model_options: serde_json::Map<String, serde_json::Value>,
    /// The picked ref (base branch in NewWorktree mode; a worktree's branch
    /// when reusing one). `None` = the repo's current branch.
    pub branch: Option<String>,
    /// Where the new session runs (the t3code env-mode).
    pub checkout: CheckoutKind,
    /// The new chat's permission level; `None` is the default
    /// (`WorkspaceWrite`, the "Standard" level).
    pub sandbox: Option<SandboxLevel>,
    /// Per-session Computer Use override for a new chat (`None` = inherit
    /// `ComposerDefaults::computer_use`, then default Follow chat).
    pub computer_use: Option<ChatComputerUseConfig>,
}

/// Where a new session runs (t3code's env-mode: `local | worktree`). "Current
/// worktree" is NOT a third mode — it's `Local` when the picked ref is already
/// materialized as a worktree (the session reuses that checkout's path).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CheckoutKind {
    /// The space's own folder — or the picked ref's existing worktree.
    #[default]
    Local,
    /// A fresh isolated worktree created off the picked base ref on send.
    NewWorktree,
}

/// The resolved on-send checkout action (composer consumes this — see
/// [`Pickers::checkout_plan`]).
#[derive(Debug, Clone, PartialEq)]
pub enum CheckoutPlan {
    /// Run in the space folder as-is. `branch` is the checkout's branch (the
    /// picked or current ref), carried onto `createChat` so the session names
    /// it from the first frame; `None` = refs never loaded.
    CurrentCheckout { branch: Option<String> },
    /// Reuse the picked ref's existing worktree (a cwd override; no git).
    /// `branch` is optional — a detached worktree has no branch to name the
    /// session from.
    ReuseWorktree {
        path: String,
        branch: Option<String>,
    },
    /// `CreateWorktree` off `base` on send (cypher mints a `cypher/<name>`
    /// branch). `base: None` = refs never loaded — send falls back to the
    /// space folder rather than failing.
    NewWorktree { base: Option<String> },
}

/// A Picker-owned, space-scoped checkout target pinned programmatically — the
/// sidebar's hover add buttons. Authoritative WITHOUT the refs list (a new
/// session lands in this checkout even before ListRefs ever loads), and only
/// applies to the new-session canvas of its own space: the state observer
/// clears it on any project/chat change, and the pickers clear it on any
/// explicit user ref/checkout pick.
pub(super) struct PinnedCheckout {
    /// Space id this pin belongs to (checked against the canvas's selection
    /// before it may apply — it never leaks onto another project).
    pub(super) space: String,
    /// The checkout to target: an existing worktree path or the project's
    /// ordinary/current checkout.
    pub(super) plan: CheckoutPlan,
}

/// The fully-resolved run configuration the composer sends: concrete harness,
/// model and reasoning (never a "default" passthrough once the catalog is
/// loaded), plus the explicit non-default option picks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedRunConfig {
    pub harness: Option<HarnessId>,
    pub model: Option<String>,
    pub reasoning: Option<ReasoningLevel>,
    pub model_options: serde_json::Map<String, serde_json::Value>,
    /// The chat's permission level (`None` reads as `WorkspaceWrite`).
    pub sandbox: Option<SandboxLevel>,
    /// Per-session Computer Use selection carried onto `createChat` for
    /// eligible local chats (`None` = default Follow chat or ineligible host).
    pub computer_use: Option<ChatComputerUseConfig>,
}

impl ResolvedRunConfig {
    /// The `ChatConfig` recorded on `Mutate createChat` (needs a known harness).
    pub fn chat_config(&self) -> Option<ChatConfig> {
        Some(ChatConfig {
            harness: self.harness?,
            model: self.model.clone(),
            reasoning: self.reasoning,
            model_options: self.model_options.clone(),
            sandbox: self.sandbox_level(),
            computer_use: self.computer_use.clone(),
        })
    }

    pub fn sandbox_level(&self) -> SandboxLevel {
        self.sandbox.unwrap_or(SandboxLevel::WorkspaceWrite)
    }
}

/// One permission level a chat can run at, as `/permissions` offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionLevel {
    pub level: SandboxLevel,
    /// What `/permissions <value>` takes.
    pub value: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

/// The permission levels, strictest first. Edit project is the default.
pub const PERMISSION_LEVELS: [PermissionLevel; 3] = [
    PermissionLevel {
        level: SandboxLevel::ReadOnly,
        value: "ask",
        label: "Ask before edits",
        description: "Reads freely; every change needs your OK",
    },
    PermissionLevel {
        level: SandboxLevel::WorkspaceWrite,
        value: "project",
        label: "Edit project",
        description: "Edits this project; asks before touching anything else",
    },
    PermissionLevel {
        level: SandboxLevel::DangerFullAccess,
        value: "full",
        label: "Full access",
        description: "No sandbox or review; only the riskiest actions still ask",
    },
];

pub fn permission_level(level: SandboxLevel) -> &'static PermissionLevel {
    PERMISSION_LEVELS
        .iter()
        .find(|candidate| candidate.level == level)
        .unwrap_or(&PERMISSION_LEVELS[1])
}

// ---------------------------------------------------------------------------
// Pure: default resolution (no "Default" placeholders — a concrete pick always)
// ---------------------------------------------------------------------------

/// The harness's default model: the first catalog row (both curated catalogs
/// lead with the flagship — zeron's `pickDefaultModel` Opus preference maps to
/// the same row here).
pub fn default_model(models: &[Model]) -> Option<&Model> {
    models.first()
}

/// A model's default reasoning: X-High when the ladder offers it (zeron
/// `DEFAULT_REASONING = "xhigh"`), else High, else the ladder's first entry.
/// `None` only for ladder-less models (e.g. Haiku's thinking toggle instead).
pub fn default_reasoning(ladder: &[ReasoningLevel]) -> Option<ReasoningLevel> {
    // The recommended default is High (user-corrected — not X-High globally);
    // fall to Medium then the ladder's first entry for shorter ladders.
    if ladder.contains(&ReasoningLevel::High) {
        return Some(ReasoningLevel::High);
    }
    if ladder.contains(&ReasoningLevel::Medium) {
        return Some(ReasoningLevel::Medium);
    }
    ladder.first().copied()
}

/// Clamp a picked/remembered level to what the model actually offers: keep it
/// when the ladder lists it, else fall to the model's default (never a stale
/// or foreign level — zeron use-run-config.ts's derived-model discipline).
pub fn clamp_reasoning(
    level: Option<ReasoningLevel>,
    ladder: &[ReasoningLevel],
) -> Option<ReasoningLevel> {
    match level {
        Some(level) if ladder.contains(&level) => Some(level),
        _ => default_reasoning(ladder),
    }
}

// ---------------------------------------------------------------------------
// Pure: labels + traits summary
// ---------------------------------------------------------------------------

pub fn reasoning_label(level: ReasoningLevel) -> &'static str {
    match level {
        ReasoningLevel::Minimal => "Minimal",
        ReasoningLevel::Low => "Low",
        ReasoningLevel::Medium => "Medium",
        ReasoningLevel::High => "High",
        ReasoningLevel::XHigh => "X-High",
        ReasoningLevel::Max => "Max",
        ReasoningLevel::Ultra => "Ultra",
        ReasoningLevel::Ultracode => "Ultracode",
        ReasoningLevel::Ultrathink => "Ultrathink",
    }
}

/// The TraitsPicker trigger summary: the effective reasoning level plus every
/// model option's effective choice — the explicit pick when one is saved and
/// still offered, else the option's default — joined with " · " ("High · 1M ·
/// Fast", Cursor's "Agent · Balance"). Defaults are spelled out rather than
/// hidden so the run's configuration reads without opening the popover; `None`
/// only when the model has nothing to describe (no ladder, no options).
#[cfg(test)]
pub fn traits_summary(
    model: Option<&Model>,
    reasoning: Option<ReasoningLevel>,
    selections: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(level) = reasoning {
        parts.push(reasoning_label(level).to_string());
    }
    if let Some(model) = model {
        for option in &model.options {
            let choice_id = selections
                .get(&option.id)
                .and_then(|v| v.as_str())
                .filter(|id| option.choices.iter().any(|c| c.id == *id))
                .unwrap_or(&option.default_choice);
            if let Some(choice) = option.choices.iter().find(|c| c.id == choice_id) {
                parts.push(choice.label.clone());
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

/// Identify a binary toggle-style `ModelOption` (2 choices where one is a
/// baseline/off value like `Normal`, `Standard`, `Off`, `Disabled`, `None`,
/// `False`, or `200K`) and return `(off_choice, on_choice)`.
///
/// Peer binary options (such as `Agent` / `Plan`) and multi-choice options
/// return `None` so callers render each choice as its own compact pill.
pub(crate) fn binary_toggle_option(
    option: &cypher_proto::ModelOption,
) -> Option<(
    &cypher_proto::ModelOptionChoice,
    &cypher_proto::ModelOptionChoice,
)> {
    if option.choices.len() != 2 {
        return None;
    }
    let is_baseline = |c: &cypher_proto::ModelOptionChoice| {
        let id = c.id.trim().to_ascii_lowercase();
        let label = c.label.trim().to_ascii_lowercase();
        matches!(
            id.as_str(),
            "normal" | "standard" | "off" | "none" | "disabled" | "default" | "false" | "200k"
        ) || matches!(
            label.as_str(),
            "normal" | "standard" | "off" | "none" | "disabled" | "default" | "false" | "200k"
        )
    };
    let a = &option.choices[0];
    let b = &option.choices[1];
    match (is_baseline(a), is_baseline(b)) {
        (true, false) => Some((a, b)),
        (false, true) => Some((b, a)),
        _ => None,
    }
}

/// Concise label shown on a binary toggle pill (`Fast`, `1M`, or the option's
/// own label when the `on` choice is a generic `"On"` / `"Enabled"`).
pub(crate) fn binary_toggle_pill_label<'a>(
    option: &'a cypher_proto::ModelOption,
    on_choice: &'a cypher_proto::ModelOptionChoice,
) -> &'a str {
    let lower = on_choice.label.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "on" | "enabled" | "true" | "yes") {
        option.label.as_str()
    } else {
        on_choice.label.as_str()
    }
}

/// Concise muted suffix rendered inside the unified composer model chip
/// (e.g., `"High"` or `"High · Fast"` or `"High · 1M · Fast"`): shows the
/// effective reasoning level plus any active non-baseline option picks without
/// cluttering the chip with inactive default labels like `"Normal"` / `"Standard"`.
pub fn model_chip_traits_suffix(
    model: Option<&Model>,
    reasoning: Option<ReasoningLevel>,
    selections: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(level) = reasoning {
        parts.push(reasoning_label(level).to_string());
    }
    if let Some(model) = model {
        for option in &model.options {
            let choice_id = selections
                .get(&option.id)
                .and_then(|v| v.as_str())
                .filter(|id| option.choices.iter().any(|c| c.id == *id))
                .unwrap_or(&option.default_choice);
            if let Some((_off, on)) = binary_toggle_option(option) {
                if choice_id == on.id {
                    parts.push(binary_toggle_pill_label(option, on).to_string());
                }
            } else if choice_id != option.default_choice
                && let Some(choice) = option.choices.iter().find(|c| c.id == choice_id)
            {
                parts.push(choice.label.clone());
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

/// Whether any trait departs from its default — the trigger brightens only
/// then, so a customized run still stands out now that the summary always
/// names the effective choices.
#[cfg(test)]
pub fn traits_customized(
    model: Option<&Model>,
    reasoning: Option<ReasoningLevel>,
    ladder: &[ReasoningLevel],
    selections: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    if reasoning != default_reasoning(ladder) {
        return true;
    }
    model.is_some_and(|model| {
        model.options.iter().any(|option| {
            selections
                .get(&option.id)
                .and_then(|v| v.as_str())
                .is_some_and(|id| {
                    id != option.default_choice && option.choices.iter().any(|c| c.id == id)
                })
        })
    })
}

// ---------------------------------------------------------------------------
// Pure: folder-browser navigation (used by the shell's add-space flow)
// ---------------------------------------------------------------------------

/// Parent of an absolute path; `None` at the filesystem root.
pub fn parent_path(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return None; // was "/" (or empty)
    }
    match trimmed.rfind('/') {
        Some(0) => Some("/".to_string()),
        Some(at) => Some(trimmed[..at].to_string()),
        None => None,
    }
}

/// Join a listing path and an entry name.
pub fn child_path(base: &str, name: &str) -> String {
    if base.ends_with('/') {
        format!("{base}{name}")
    } else {
        format!("{base}/{name}")
    }
}

/// Byte length of `name`'s prefix matching `query`, compared char-for-char
/// case-insensitively; `None` when `query` isn't a prefix of `name`. The
/// length indexes into `name` (not `query`) so the completion suffix keeps
/// the folder's real casing: `("Documents", "doc") → Some(3)` → `"uments"`.
pub fn completion_prefix_len(name: &str, query: &str) -> Option<usize> {
    let mut len = 0;
    let mut name_chars = name.chars();
    for qc in query.chars() {
        let nc = name_chars.next()?;
        if !nc.to_lowercase().eq(qc.to_lowercase()) {
            return None;
        }
        len += nc.len_utf8();
    }
    Some(len)
}

/// Resolve a typed path segment against folder `names` (slash-descend):
/// exact match first — case-SENSITIVE before case-insensitive, so `GitHub/`
/// picks a `GitHub` sibling over `github` — then a unique case-insensitive
/// prefix. Ambiguity resolves to `None`: the slash stays in the query.
pub fn segment_target(names: &[&str], query: &str) -> Option<usize> {
    if let Some(ix) = names.iter().position(|n| *n == query) {
        return Some(ix);
    }
    if let Some(ix) = names
        .iter()
        .position(|n| completion_prefix_len(n, query) == Some(n.len()))
    {
        return Some(ix);
    }
    let mut hits = names
        .iter()
        .enumerate()
        .filter(|(_, n)| completion_prefix_len(n, query).is_some());
    let (ix, _) = hits.next()?;
    hits.next().is_none().then_some(ix)
}

/// Breadcrumb segments for a path: `(label, full path)`, root first.
pub fn breadcrumbs(path: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![("/".to_string(), "/".to_string())];
    let mut acc = String::new();
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        acc.push('/');
        acc.push_str(segment);
        out.push((segment.to_string(), acc.clone()));
    }
    out
}

/// Directory rows of a listing (files never render in the browser).
pub fn browser_rows(listing: &FolderListing) -> Vec<&cypher_proto::FolderEntry> {
    listing.entries.iter().filter(|e| e.is_dir).collect()
}

/// Display-side model-list hygiene for catalogs that still carry alias and
/// 1M-variant rows (the space's device may run any version): the `default`
/// alias row drops when a
/// real row exists, and an orphan `<model>[1m]` variant presents as its base
/// id with the Context Window trait pinned to 1M. Idempotent over
/// already-clean lists. The send path recomposes the advertised id from the
/// base + trait (`pick_model_value`), so a folded pick still runs.
pub fn normalize_model_rows(models: Vec<Model>) -> Vec<Model> {
    fn strip_1m(id: &str) -> Option<&str> {
        id.strip_suffix("[1m]").or_else(|| id.strip_suffix("-1m"))
    }
    let ids: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
    let has_real = ids.iter().any(|id| !id.eq_ignore_ascii_case("default"));
    models
        .into_iter()
        .filter_map(|mut model| {
            if has_real && model.id.eq_ignore_ascii_case("default") {
                return None;
            }
            if let Some(base) = strip_1m(&model.id.clone()) {
                if ids.iter().any(|other| other == base) {
                    // The bare base is listed too — the engine already gave
                    // it the Context Window trait; the variant row is noise.
                    return None;
                }
                model.id = base.to_string();
                // "Opus (1M context)" → "Opus".
                if let Some(at) = model.label.rfind(" (")
                    && model.label.ends_with(')')
                {
                    model.label.truncate(at);
                    while model.label.ends_with(' ') {
                        model.label.pop();
                    }
                }
                if !model.options.iter().any(|o| o.id == "contextWindow") {
                    model.options.push(cypher_proto::ModelOption {
                        id: "contextWindow".into(),
                        label: "Context Window".into(),
                        choices: vec![
                            cypher_proto::ModelOptionChoice {
                                id: "200k".into(),
                                label: "200K".into(),
                            },
                            cypher_proto::ModelOptionChoice {
                                id: "1m".into(),
                                label: "1M".into(),
                            },
                        ],
                        default_choice: "1m".into(),
                    });
                }
            }
            Some(model)
        })
        .collect()
}

/// The Claude subscription's provider id in the host's Pi catalog: its rows
/// are `claude-bridge/<Claude Code model id>`, the Claude runtime's own
/// models under the name every shipped client knows (docs/design/runtimes.md
/// §15.14).
pub const CLAUDE_SUBSCRIPTION_PROVIDER: &str = cypher_proto::CLAUDE_SUBSCRIPTION_PROVIDER;

/// A `claude-code` chat's models (docs/design/runtimes.md §15.6, §15.14;
/// `protocol/vectors/native-claude-models-v1.json`): the Pi catalog's
/// Claude-subscription rows (which the host lists from the Claude runtime's
/// own list) under the Claude Code ids their rows name, with label,
/// description, ladder and options unchanged. A native chat thus shows the
/// same name and effort chip as a new chat's pick of that model.
pub fn native_claude_models(pi_models: &[Model]) -> Vec<Model> {
    pi_models
        .iter()
        .filter_map(|model| {
            let id = model
                .id
                .strip_prefix(CLAUDE_SUBSCRIPTION_PROVIDER)?
                .strip_prefix('/')
                .filter(|id| !id.is_empty() && !id.contains('/'))?;
            Some(Model {
                id: id.to_string(),
                ..model.clone()
            })
        })
        .collect()
}

/// Where a pick from the host's catalog lands for a committed chat whose
/// harness is `chat` (`protocol/vectors/native-claude-models-v1.json`
/// `picks`): a Claude chat lists the whole Pi catalog, its Claude
/// subscription rows under their Claude Code ids (it stays on the Claude
/// runtime) and every other row as Pi's (its next send hands it off to Pi,
/// docs/design/runtimes.md §8). Any other chat keeps the row as listed (a
/// Pi chat's Claude-subscription pick is moved by the host).
pub fn chat_pick(chat: HarnessId, row_harness: HarnessId, id: &str) -> (HarnessId, String) {
    if chat == HarnessId::ClaudeCode && row_harness == HarnessId::Pi {
        return match cypher_proto::claude_subscription_model(id) {
            Some(native) => (HarnessId::ClaudeCode, native.to_string()),
            None => (HarnessId::Pi, id.to_string()),
        };
    }
    (row_harness, id.to_string())
}

/// The rail's entry for a `claude-code` chat: the engine never lists that
/// harness (its slot is hidden), but its chats have models
/// ([`native_claude_models`]). No ladder of its own: each model row carries
/// its Pi twin's, so a ladder-less model gets no effort chip, as on Pi.
pub fn claude_chat_descriptor() -> HarnessDescriptor {
    HarnessDescriptor {
        id: HarnessId::ClaudeCode,
        name: "Claude".into(),
        supports_steering: true,
        steering_mode: cypher_proto::SteeringMode::StepBoundary,
        reasoning_levels: Vec::new(),
        installed: true,
        enabled: Some(true),
    }
}

/// The provider id an Antigravity chat's rows are grouped under: agy's
/// model ids are bare (`gemini-4-hydrogen`), and the group is the harness
/// itself (docs/design/antigravity.md §Q5).
pub const ANTIGRAVITY_PROVIDER: &str = "antigravity";

/// The rail's entry for Antigravity: the engine never lists that harness
/// (its slot is hidden from `ListHarnesses`, docs/design/antigravity.md
/// §9), so the picker offers it when the host's `ListModels {harness:
/// "antigravity"}` answers with rows, which it does only while Antigravity
/// is on there. Each model row carries its own ladder.
pub fn antigravity_descriptor() -> HarnessDescriptor {
    HarnessDescriptor {
        id: HarnessId::Antigravity,
        name: "Antigravity".into(),
        supports_steering: true,
        steering_mode: cypher_proto::SteeringMode::StepBoundary,
        reasoning_levels: Vec::new(),
        installed: true,
        enabled: Some(true),
    }
}

/// Whether a committed chat's pick moves it to another runtime class with
/// Antigravity on one side: such a pick stays a draft until the send, which
/// carries it (docs/design/antigravity.md §Q1, §9). Writing it to the row
/// first would hide the switch from the host, which decides a hand-off by
/// comparing the row's harness with the send's.
pub fn agy_crossing(chat: HarnessId, picked: HarnessId) -> bool {
    chat != picked && (chat == HarnessId::Antigravity || picked == HarnessId::Antigravity)
}

/// The send's `modelOptions` flag (`cypher_proto::SWITCH_RUNTIME_OPTION`):
/// set when an Antigravity chat is sent to Pi or Claude. Without it the host
/// runs the chat on agy with its own model (the rule that protects agy chats
/// from older clients' sends).
pub fn switch_runtime_needed(row: Option<HarnessId>, send: Option<HarnessId>) -> bool {
    row == Some(HarnessId::Antigravity) && send.is_some_and(|h| h != HarnessId::Antigravity)
}

pub fn harness_brand_icon(harness: HarnessId) -> (&'static str, Option<gpui::Hsla>) {
    match harness {
        HarnessId::ClaudeCode | HarnessId::Mock => (
            crate::kit::icons::CLAUDE_MARK,
            Some(crate::kit::icons::claude_brand()),
        ),
        HarnessId::Codex => (crate::kit::icons::OPENAI_MARK, None),
        // Retired harnesses without a brand asset (legacy chats only).
        HarnessId::Cursor | HarnessId::Grok | HarnessId::Hermes => {
            (crate::kit::icons::GLOBAL, None)
        }
        HarnessId::Antigravity => (crate::kit::icons::ANTIGRAVITY_MARK, None),
        HarnessId::Pi => (crate::kit::icons::PI_MARK, None),
    }
}

/// `CYPHER_HARNESS=mock` (the e2e/dev rig) opts the mock harness into the UI;
/// production launches never set it, so the mock never surfaces there.
fn mock_harness_enabled() -> bool {
    cypher_env::var("HARNESS").as_deref().map(str::trim) == Some("mock")
}

/// Production currently supports only Pi. Keep Mock available for the
/// explicit e2e/dev rig, but never surface the other harnesses in user-facing
/// pickers.
pub(super) fn visible_harnesses_impl(
    list: &[HarnessDescriptor],
    allow_mock: bool,
) -> Vec<HarnessDescriptor> {
    list.iter()
        .filter(|d| d.id == HarnessId::Pi || (allow_mock && d.id == HarnessId::Mock))
        .cloned()
        .collect()
}

/// What the composer actually offers: [`visible_harnesses_impl`] narrowed to the
/// catalog device's enabled set (Settings → Agents — per-device state, so a
/// space on another device follows THAT device's toggles). The dev-rig mock
/// opt-in survives the filter, and a catalog where nothing is enabled (or
/// that predates the flag entirely and defaults empty) falls back to
/// everything visible rather than an empty rail.
pub fn offered_harnesses(list: &[HarnessDescriptor]) -> Vec<HarnessDescriptor> {
    offered_harnesses_impl(list, mock_harness_enabled())
}

pub(super) fn offered_harnesses_impl(
    list: &[HarnessDescriptor],
    allow_mock: bool,
) -> Vec<HarnessDescriptor> {
    let visible = visible_harnesses_impl(list, allow_mock);
    let offered: Vec<HarnessDescriptor> = visible
        .iter()
        .filter(|d| {
            cypher_engine::registry::descriptor_enabled(d)
                || (allow_mock && d.id == HarnessId::Mock)
        })
        .cloned()
        .collect();
    if offered.is_empty() { visible } else { offered }
}

/// The model list's heading: the viewed provider's name over its plain list
/// (the rail shows marks only), so a native Claude chat's one group reads
/// "Claude subscription" as on iOS, whose single-provider card is headed by
/// the group's name. A search or the favorites mixes providers and names
/// each row's in its subline instead. A group whose rows carry a
/// `group_detail` (agy: the account tier, audit A16c) says it once here:
/// "Antigravity · Google AI Ultra" (protocol/vectors/model-group-headers-v1.json).
pub fn model_list_heading(
    searching: bool,
    favorites_view: bool,
    viewed_provider: Option<&str>,
    group_detail: Option<&str>,
) -> Option<SharedString> {
    if searching || favorites_view {
        return None;
    }
    let name = provider_display_name(viewed_provider?);
    Some(
        match group_detail.map(str::trim).filter(|d| !d.is_empty()) {
            Some(detail) => format!("{name} · {detail}").into(),
            None => name,
        },
    )
}

/// The detail a group header says once: the first of the group's rows that
/// carries one.
pub fn group_detail<'a>(rows: impl IntoIterator<Item = &'a Model>) -> Option<&'a str> {
    rows.into_iter().find_map(|model| {
        model
            .group_detail
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
    })
}

// ---------------------------------------------------------------------------
// Pure: Computer Use picker helpers
// ---------------------------------------------------------------------------

/// Compact reasoning effort choices offered for a dedicated Computer Use model.
pub const COMPUTER_USE_REASONING_LEVELS: [ReasoningLevel; 3] = [
    ReasoningLevel::Minimal,
    ReasoningLevel::Low,
    ReasoningLevel::Medium,
];

/// Canonicalize a `ChatComputerUseConfig` before persisting: trims a dedicated
/// model id and strips `harness`/`reasoning` whenever disabled or following
/// the chat model. Preserves explicit Follow chat (`enabled: true, model: None`)
/// and per-session `background_only` / `show_cursor` overrides while enabled.
pub fn normalize_computer_use_config(cfg: ChatComputerUseConfig) -> ChatComputerUseConfig {
    let model = if cfg.enabled {
        cfg.dedicated_model().map(str::to_owned)
    } else {
        None
    };
    ChatComputerUseConfig {
        enabled: cfg.enabled,
        harness: model.as_ref().and(cfg.harness),
        reasoning: model.as_ref().and(cfg.reasoning),
        model,
        background_only: cfg.enabled.then_some(cfg.background_only).flatten(),
        show_cursor: cfg.enabled.then_some(cfg.show_cursor).flatten(),
    }
}

/// Whether `model` is a fast/low-latency model highlighted with a subtle
/// neutral `Fast` tag in the Computer Use subview.
pub fn is_fast_computer_use_model(model: &Model) -> bool {
    const FAST_TOKENS: &[&str] = &[
        "flash", "haiku", "mini", "nano", "fast", "lite", "spark", "terra", "instant",
    ];
    let has_token = |s: &str| {
        s.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| {
            FAST_TOKENS
                .iter()
                .any(|fast| tok.eq_ignore_ascii_case(fast))
        })
    };
    has_token(&model.id) || has_token(&model.label)
}

/// Whether a catalog row `(row_harness, row_model_id)` matches `cu`'s dedicated
/// model selection (handling Claude subscription twins and `antigravity/`
/// prefixes identically to the engine's `resolve_subrunner_target`).
pub fn computer_use_model_matches(
    cu: &ChatComputerUseConfig,
    row_harness: HarnessId,
    row_model_id: &str,
) -> bool {
    let Some(cu_model) = cu.dedicated_model() else {
        return false;
    };
    if (cu.harness.is_none() || cu.harness == Some(row_harness)) && cu_model == row_model_id {
        return true;
    }
    if cu.harness == Some(HarnessId::ClaudeCode)
        && row_harness == HarnessId::Pi
        && cypher_proto::claude_subscription_model(row_model_id) == Some(cu_model)
    {
        return true;
    }
    if row_harness == HarnessId::ClaudeCode
        && matches!(cu.harness, None | Some(HarnessId::Pi))
        && cypher_proto::claude_subscription_model(cu_model) == Some(row_model_id)
    {
        return true;
    }
    if row_harness == HarnessId::Antigravity
        && matches!(cu.harness, None | Some(HarnessId::Antigravity))
        && cu_model.strip_prefix("antigravity/").unwrap_or(cu_model) == row_model_id
    {
        return true;
    }
    false
}

/// Short display name for a dedicated Computer Use model id: resolved display
/// label from the catalog/cache when known, else the bare model id after `/`.
pub fn computer_use_short_model_label<'a>(
    model_id: &str,
    lookup_label: impl Fn(&str) -> Option<&'a str>,
) -> String {
    if let Some(label) = lookup_label(model_id) {
        return label.to_owned();
    }
    if let Some(bare) = cypher_proto::claude_subscription_model(model_id)
        && let Some(label) = lookup_label(bare)
    {
        return label.to_owned();
    }
    if let Some(bare) = model_id.strip_prefix("antigravity/")
        && let Some(label) = lookup_label(bare)
    {
        return label.to_owned();
    }
    model_id
        .rsplit_once('/')
        .map(|(_, bare)| bare)
        .filter(|bare| !bare.is_empty())
        .unwrap_or(model_id)
        .to_owned()
}

/// Concise summary of a host-default [`cypher_proto::ComputerUseModelChoice`]
/// (`Follow chat` or `<ShortModel> · <Effort>`).
pub fn computer_use_default_summary<'a>(
    choice: Option<&cypher_proto::ComputerUseModelChoice>,
    lookup_label: impl Fn(&str) -> Option<&'a str>,
) -> String {
    let Some(choice) = choice.and_then(|c| c.trimmed_model().map(|m| (c, m))) else {
        return "Follow chat".to_owned();
    };
    let label = computer_use_short_model_label(choice.1, lookup_label);
    let effort = reasoning_label(choice.0.reasoning.unwrap_or(ReasoningLevel::Low));
    format!("{label} · {effort}")
}

/// Concise summary of a session's Computer Use state
/// (`Off`, `Follow chat`, or `<ShortModel> · <Effort>`).
pub fn computer_use_summary<'a>(
    cu: Option<&ChatComputerUseConfig>,
    lookup_label: impl Fn(&str) -> Option<&'a str>,
) -> String {
    let Some(cu) = cu else {
        return "Follow chat".to_owned();
    };
    if !cu.enabled {
        return "Off".to_owned();
    }
    let Some(model_id) = cu.dedicated_model() else {
        return "Follow chat".to_owned();
    };
    let label = computer_use_short_model_label(model_id, lookup_label);
    let effort = reasoning_label(cu.reasoning.unwrap_or(ReasoningLevel::Low));
    format!("{label} · {effort}")
}

/// Standalone Computer Use monitor pill tooltip summarizing whether the session
/// inherits the host default (`Settings → Computer Use`) or uses a per-session
/// override (`Off`, `Follow chat`, or `<Model> · <Effort>`).
pub fn computer_use_pill_tooltip<'a>(
    session_override: Option<&ChatComputerUseConfig>,
    host_default: Option<&cypher_proto::ComputerUseModelChoice>,
    lookup_label: impl Fn(&str) -> Option<&'a str>,
) -> String {
    match session_override {
        None => format!(
            "Computer Use · Default ({})",
            computer_use_default_summary(host_default, lookup_label)
        ),
        Some(cu) => format!(
            "Computer Use · {}",
            computer_use_summary(Some(cu), lookup_label)
        ),
    }
}
