//! The app shell (zeron `__root.tsx`): the sidebar column + the workspace of
//! session tiles (docs/design/workspace-layout.md), plus the boot splash and the
//! connection gate.
//!
//! Layout: collapsible drag-resizable sidebar (208–400px, default 256) with a
//! 200ms ease-out width transition; the workspace column tiles sessions
//! (`shell/workspace_view.rs`), each tile showing one session's chat with its
//! terminal dock and right dock (`shell/session.rs`, `shell/dock.rs`).
//! Widths/collapsed state persist to `ui-settings.json` (debounced).
//!
//! Resize handles use gpui's drag-and-drop pattern (an `on_drag` with an empty
//! ghost view + `on_drag_move::<Marker>` on the root), the same idiom as Zed's
//! dock. Double-clicking a handle resets that pane to its default size.

use std::path::PathBuf;
use std::time::Duration;

use chrono::Utc;
use gpui::{
    AnyElement, App, Context, Empty, Entity, Focusable as _, IntoElement, KeyBinding, Keystroke,
    MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point, Render, SharedString, Subscription,
    Task, Window, WindowControlArea, actions, div, prelude::*, px,
};

use cypher_engine::InstanceLock;
use cypher_proto::{AuthState, ChatIndicator, WorkspaceScope};
use cypher_rpc::methods;
use gpui_tokio::Tokio;

use crate::changes::{Changes, ChangesEvent};
use crate::composer::{Composer, ComposerEvent};
use crate::files::FilesPanel;
use crate::kit::icons::{self, cypher_app_icon, icon};
use crate::kit::live_layer::LiveLayer;
use crate::kit::loaders;
use crate::kit::motion::{self, AnimationExt as _, MotionSpec, RESIZE, SPLASH_OUT, TAB_SLIDE};
use crate::kit::popover::{self, Loadable};
use crate::kit::theme::Theme;
use crate::pickers::AddSpacePalette;
use crate::prefs::slash_commands::ProviderIntent;
use crate::prefs::{
    KeymapConfig, RIGHT_PANE_DEFAULT, RIGHT_PANE_MAX, SAVE_DEBOUNCE_MS, SIDEBAR_DEFAULT,
    SIDEBAR_MAX, SIDEBAR_MIN, TERMINAL_DEFAULT_HEIGHT, UiSettings, platform_combo,
};
use crate::settings::appearance::AppearancePage;
use crate::settings::archived::ArchivedPage;
use crate::settings::commands::{CommandsEvent, CommandsPage};
use crate::settings::device_target::DeviceTarget;
use crate::settings::devices::DevicesPage;
use crate::settings::harnesses::HarnessesPage;
use crate::settings::mcp::McpPage;
use crate::settings::notifications::{NotificationsEvent, NotificationsPage};
use crate::settings::providers::ProvidersPage;
use crate::settings::setup::{SetupEvent, SetupPage};
use crate::settings::shortcuts::{ShortcutsEvent, ShortcutsPage};
use crate::settings::subagents::SubagentsPage;
use crate::state::{
    AppState, ConnectionStatus, EngineBootConfig, EngineMode, GatePhase, Indicator, OrgRow,
    OrgSetup, format_time_ago, org_setup, parse_orgs,
};
use crate::subagents::SubagentsPanel;
use crate::terminal::panel::{TerminalPanel, ToggleTerminal, clamp_terminal_height};
use crate::transcript::rail;
use crate::transcript::{self, Transcript};
use crate::widgets::text_input::{TextInput, TextInputEvent};

mod bots;
pub(crate) use bots::memory::{
    MemoryPage, MemoryPane, MemoryPaneEvent, file_name as memory_file_name,
};
#[cfg(feature = "dev-capture")]
mod dev_capture;
mod dock;
pub mod menus;
mod nav;
mod notification_activity;
pub(super) mod notifications;
pub mod notify;
mod org_gate;
mod overlays;
mod render;
use render::*;
mod session;
mod sidebar;
mod sidebar_pane;
mod spaces;
mod splash;
mod tabs;
mod updates;
mod whats_new;
mod windows;
mod workspace_view;

use spaces::{AddSpaceFlow, OrphanWorktree, RenameSpaceDialog};

actions!(
    shell,
    [
        ToggleSidebar,
        ToggleChanges,
        FindInChat,
        SearchWorkspaceHistory,
        NewSession,
        NextSession,
        PrevSession,
        NextWorkspace,
        PrevWorkspace,
        SplitRight,
        SplitDown,
        FocusLeft,
        FocusRight,
        FocusUp,
        FocusDown,
        CloseTab,
        ToggleZoom,
        FocusTile1,
        FocusTile2,
        FocusTile3,
        FocusTile4,
        FocusTile5,
        FocusTile6,
        FocusTile7,
        FocusTile8,
        FocusTile9,
        LayoutSingle,
        LayoutColumns2,
        LayoutRows2,
        LayoutColumns3,
        LayoutRows3,
        LayoutGrid2x2,
        LayoutGrid3x3,
        LayoutTwoStackedPlusOne,
        LayoutOnePlusTwoStacked
    ]
);

/// Fixed tile-focus keys: ⌘1…⌘9 (Ctrl elsewhere) focus the Nth tile in
/// reading order. No other binding or key handler claims a primary+digit.
const FOCUS_TILE_KEYS: [&str; 9] = [
    "mod-1", "mod-2", "mod-3", "mod-4", "mod-5", "mod-6", "mod-7", "mod-8", "mod-9",
];

/// The `FocusTile{index + 1}` action.
fn focus_tile_action(index: usize) -> Box<dyn gpui::Action> {
    match index {
        0 => Box::new(FocusTile1),
        1 => Box::new(FocusTile2),
        2 => Box::new(FocusTile3),
        3 => Box::new(FocusTile4),
        4 => Box::new(FocusTile5),
        5 => Box::new(FocusTile6),
        6 => Box::new(FocusTile7),
        7 => Box::new(FocusTile8),
        _ => Box::new(FocusTile9),
    }
}

/// A layout preset's menu label.
pub fn layout_label(preset: crate::workspace::Preset) -> &'static str {
    workspace_view::preset_label(preset)
}

/// The View-menu action applying `preset`.
pub fn layout_action(preset: crate::workspace::Preset) -> Box<dyn gpui::Action> {
    use crate::workspace::Preset;
    match preset {
        Preset::Single => Box::new(LayoutSingle),
        Preset::Columns2 => Box::new(LayoutColumns2),
        Preset::Rows2 => Box::new(LayoutRows2),
        Preset::Columns3 => Box::new(LayoutColumns3),
        Preset::Rows3 => Box::new(LayoutRows3),
        Preset::Grid2x2 => Box::new(LayoutGrid2x2),
        Preset::Grid3x3 => Box::new(LayoutGrid3x3),
        Preset::TwoStackedPlusOne => Box::new(LayoutTwoStackedPlusOne),
        Preset::OnePlusTwoStacked => Box::new(LayoutOnePlusTwoStacked),
    }
}

// ---------------------------------------------------------------------------
// Traffic-light-aware titlebar layout
// ---------------------------------------------------------------------------

/// The workspace tiles' tab-strip center line: a
/// [`crate::terminal::panel::TAB_BAR_HEIGHT`] header at the top of a card
/// inset [`PANEL_EDGE_INSET`].
pub const CHROME_CENTER_Y: f32 = PANEL_EDGE_INSET + crate::terminal::panel::TAB_BAR_HEIGHT / 2.0;

/// The top band down to the tab strip's bottom edge (the settings titlebar
/// drag strip).
const CHROME_BAND: f32 = PANEL_EDGE_INSET + crate::terminal::panel::TAB_BAR_HEIGHT;

/// The open sidebar's titlebar band, above its header row: clears the
/// compact control cluster.
const SIDEBAR_TITLEBAR_BAND: f32 = 38.0;

/// AppKit's standard window buttons: 14px squares, 9px apart.
const TRAFFIC_LIGHT_SIZE: f32 = 14.0;
const TRAFFIC_LIGHT_GAP: f32 = 9.0;

/// The macOS traffic lights' origin (both axes) beside an OPEN sidebar: the
/// compact hiddenInset corner spot.
pub const TRAFFIC_LIGHT_INSET_OPEN: f32 = 14.0;
/// …and with the sidebar COLLAPSED: centred on [`CHROME_CENTER_Y`], level
/// with the tile tabs they then sit beside, and as far from the window's left
/// edge as from its top — square in the card's corner. The lights and the
/// control cluster glide between the two on the sidebar tween
/// ([`Shell::traffic_light_inset`]); the collapsed spot read too airy beside
/// an open sidebar (user report).
pub const TRAFFIC_LIGHT_INSET_COLLAPSED: f32 = CHROME_CENTER_Y - TRAFFIC_LIGHT_SIZE / 2.0;

/// The control cluster's vertical center for a traffic-light inset: level
/// with the lights.
pub fn chrome_center_y(light_inset: f32) -> f32 {
    light_inset + TRAFFIC_LIGHT_SIZE / 2.0
}

/// Where the top-left window-control cluster starts, in px from the window's
/// left edge: 14px past the traffic lights at `light_inset` (zeron
/// window-controls.tsx's spacing). Fullscreen hides the lights and the
/// cluster reclaims the inset.
pub fn titlebar_cluster_start(fullscreen: bool, light_inset: f32) -> f32 {
    if fullscreen {
        12.0
    } else {
        light_inset + 3.0 * TRAFFIC_LIGHT_SIZE + 2.0 * TRAFFIC_LIGHT_GAP + 14.0
    }
}

/// Width of the persistent top-left button cluster itself (sidebar toggle +
/// back/forward: three 24px buttons, 2px gaps).
pub const CLUSTER_BUTTONS_WIDTH: f32 = 24.0 * 3.0 + 2.0 * 2.0;

const PANEL_EDGE_INSET: f32 = 8.0;
/// The workspace card's inset from an open sidebar's seam (half the
/// window-edge inset; see [`Shell::workspace_left_inset`]). The sidebar's
/// frosted top chrome runs across it to the card edge.
const SIDEBAR_SEAM_GUTTER: f32 = 4.0;
const PANEL_CORNER_RADIUS: f32 = 12.0;
const RIGHT_TAB_RADIUS: f32 = 6.0;
const RIGHT_TAB_HEIGHT: f32 = 24.0;

/// Where the cluster's first button starts, from the window's left edge.
pub fn cluster_buttons_start(is_macos: bool, fullscreen: bool, light_inset: f32) -> f32 {
    if is_macos {
        titlebar_cluster_start(fullscreen, light_inset)
    } else {
        10.0
    }
}

/// The shell root's key context. Bindings scoped to it sit at the shallowest
/// depth, so any focused element binding the same keys keeps them.
pub(crate) const SHELL_KEY_CONTEXT: &str = "Shell";

/// Where the workspace-switch shortcuts apply. Scoped to the shell root
/// rather than context-free: gpui counts a context-free binding as the
/// deepest match, which would take Shift+↑/↓ from every text field. Scoped
/// here, a field's own SelectUp/SelectDown wins, and an empty chat composer
/// passes it on (`TextInput::select_up`). The terminal keeps its raw keys
/// (bindings run before its key listener) and palette fields (in-chat find,
/// pickers) own the keyboard while they are open.
pub(crate) const WORKSPACE_SWITCH_CONTEXT: &str = "Shell && !Terminal && !PaletteSearch";

/// The key context a customizable shortcut binds in (`None`: context-free).
fn shortcut_context(
    id: crate::prefs::ShortcutId,
) -> Option<std::rc::Rc<gpui::KeyBindingContextPredicate>> {
    use crate::prefs::ShortcutId;
    if !matches!(id, ShortcutId::NextWorkspace | ShortcutId::PrevWorkspace) {
        return None;
    }
    gpui::KeyBindingContextPredicate::parse(WORKSPACE_SWITCH_CONTEXT)
        .ok()
        .map(std::rc::Rc::new)
}

/// (Re-)apply the whole app keymap: clears every binding, restores the composer
/// map, then binds the customizable shortcuts from `keymap`. Invalid persisted
/// combos fall back to that shortcut's default.
pub fn apply_keymap(cx: &mut App, keymap: &KeymapConfig) {
    fn valid_or_default(combo: &str, fallback: &str) -> String {
        let candidate = platform_combo(combo);
        if Keystroke::parse(&candidate).is_ok() {
            candidate
        } else {
            tracing::warn!(%combo, "unparseable shortcut combo; using default");
            platform_combo(fallback)
        }
    }
    cx.clear_key_bindings();
    crate::widgets::text_input::init(cx);
    crate::transcript::init(cx);
    // Fixed app-level shortcuts (⌘Q quit, ⌘W close, ⌘M minimize, ⌘H hide) —
    // these back the native menu key equivalents and must survive keymap
    // re-application.
    crate::shell::menus::bind_keys(cx);
    use crate::prefs::ShortcutId;
    let bind = |id: ShortcutId, action: Box<dyn gpui::Action>| {
        let combo = valid_or_default(keymap.get(id), id.default_combo());
        KeyBinding::load(
            &combo,
            action,
            shortcut_context(id),
            false,
            None,
            &gpui::DummyKeyboardMapper,
        )
    };
    let customizable: [(ShortcutId, Box<dyn gpui::Action>); 16] = [
        (ShortcutId::ToggleSidebar, Box::new(ToggleSidebar)),
        (ShortcutId::ToggleChanges, Box::new(ToggleChanges)),
        (ShortcutId::ToggleTerminal, Box::new(ToggleTerminal)),
        (ShortcutId::NewSession, Box::new(NewSession)),
        (ShortcutId::NextSession, Box::new(NextSession)),
        (ShortcutId::PrevSession, Box::new(PrevSession)),
        (ShortcutId::NextWorkspace, Box::new(NextWorkspace)),
        (ShortcutId::PrevWorkspace, Box::new(PrevWorkspace)),
        (ShortcutId::SplitRight, Box::new(SplitRight)),
        (ShortcutId::SplitDown, Box::new(SplitDown)),
        (ShortcutId::FocusLeft, Box::new(FocusLeft)),
        (ShortcutId::FocusRight, Box::new(FocusRight)),
        (ShortcutId::FocusUp, Box::new(FocusUp)),
        (ShortcutId::FocusDown, Box::new(FocusDown)),
        (ShortcutId::CloseTab, Box::new(CloseTab)),
        (ShortcutId::ToggleZoom, Box::new(ToggleZoom)),
    ];
    cx.bind_keys(
        customizable
            .into_iter()
            .filter_map(|(id, action)| bind(id, action).ok()),
    );
    cx.bind_keys([
        // Fixed: ⌘K summons the add-space palette (the ⌘K chip in its search
        // bar); pressing it again dismisses.
        KeyBinding::new(&platform_combo("mod-k"), AddSpacePalette, None),
        // Fixed: ⌘F finds in the open conversation (the universal binding —
        // rebindable shortcuts are the PANEL verbs, and a find bar nobody can
        // guess the key for is a find bar nobody opens).
        KeyBinding::new(&platform_combo("mod-f"), FindInChat, None),
        // Fixed: ⇧⌘F searches a workspace chat's history, every topic of it
        // (docs/design/workspace-segments.md §8.3); ⌘F stays the in-view find.
        KeyBinding::new(&platform_combo("mod-shift-f"), SearchWorkspaceHistory, None),
        // Fixed: ⌘, opens Settings (macOS convention).
        KeyBinding::new(
            &platform_combo("mod-,"),
            crate::shell::menus::OpenSettings,
            None,
        ),
    ]);
    // Fixed: ⌘1…⌘9 focus the Nth tile in reading order.
    cx.bind_keys(
        FOCUS_TILE_KEYS
            .iter()
            .enumerate()
            .filter_map(|(index, combo)| {
                KeyBinding::load(
                    &platform_combo(combo),
                    focus_tile_action(index),
                    None,
                    false,
                    None,
                    &gpui::DummyKeyboardMapper,
                )
                .ok()
            }),
    );
    // Last: gpui counts a context-free binding as the deepest match and
    // breaks ties by recency, so the Files editor's own keys (⌘S saves) must
    // bind after the global shortcuts (⌘S toggles the sidebar) to win while
    // the editor has focus.
    crate::files::editor::init(cx);
}

/// Copy the latest transcript/diff text selection; false when there is none.
fn copy_surface_selection(cx: &mut App) -> bool {
    let Some(text) = crate::markdown::selection::selected_text() else {
        return false;
    };
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
    true
}

/// The settings sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    Devices,
    /// End-to-end encrypted chats: keys, recovery passphrase, the default
    /// for new chats (docs/design/e2e-chats.md §11).
    Encryption,
    /// Which harnesses the composer offers (enable/disable toggles).
    Harnesses,
    Providers,
    Titles,
    Commands,
    Mcp,
    /// What agents on the device may touch (the Runtime's permission extension).
    Permissions,
    /// Local macOS desktop observation and control (`docs/design/computer-use.md`).
    ComputerUse,
    /// The `agents/*.md` profiles a chat can spawn as children.
    Subagents,
    /// The device's GitHub sign-in (`#` issue references).
    Github,
    Appearance,
    Notifications,
    Shortcuts,
    /// What agents remember: yours and every project's (memory.md §8).
    Memory,
    Archived,
}

impl SettingsSection {
    pub const DEVICE_SETTINGS: [Self; 8] = [
        Self::Harnesses,
        Self::Providers,
        Self::Subagents,
        Self::Commands,
        Self::Mcp,
        Self::Permissions,
        Self::ComputerUse,
        Self::Github,
    ];
    pub const CLIENT_SETTINGS: [Self; 3] = [Self::Appearance, Self::Notifications, Self::Shortcuts];
    // Registry and archived conversations span the workspace, not the selected
    // host. Keep them separate from both host configuration and UI preferences.
    pub const WORKSPACE_SETTINGS: [Self; 4] = [
        Self::Devices,
        Self::Encryption,
        Self::Memory,
        Self::Archived,
    ];
    pub const NAV_GROUPS: [(&'static str, &'static [Self]); 3] = [
        ("Device settings", &Self::DEVICE_SETTINGS),
        ("Client settings", &Self::CLIENT_SETTINGS),
        ("Account", &Self::WORKSPACE_SETTINGS),
    ];

    #[cfg(test)]
    pub const ALL: [SettingsSection; 15] = [
        SettingsSection::Devices,
        SettingsSection::Encryption,
        SettingsSection::Harnesses,
        SettingsSection::Providers,
        SettingsSection::Subagents,
        SettingsSection::Commands,
        SettingsSection::Mcp,
        SettingsSection::Permissions,
        SettingsSection::ComputerUse,
        SettingsSection::Github,
        SettingsSection::Appearance,
        SettingsSection::Notifications,
        SettingsSection::Shortcuts,
        SettingsSection::Memory,
        SettingsSection::Archived,
    ];

    /// Sidebar + header label (zeron settings-sidebar.tsx SECTIONS / __root.tsx
    /// `settingsTitle` — the same strings in both places).
    pub fn label(self) -> &'static str {
        match self {
            SettingsSection::Devices => "Devices",
            SettingsSection::Encryption => "Encryption",
            SettingsSection::Harnesses => "Agents",
            SettingsSection::Providers => "Providers",
            SettingsSection::Titles => "Automatic titles",
            SettingsSection::Commands => "Commands",
            SettingsSection::Mcp => "MCP",
            SettingsSection::Permissions => "Permissions",
            SettingsSection::ComputerUse => "Computer Use",
            SettingsSection::Subagents => "Subagents",
            SettingsSection::Github => "GitHub",
            SettingsSection::Appearance => "Appearance",
            SettingsSection::Notifications => "Notifications",
            SettingsSection::Shortcuts => "Shortcuts",
            SettingsSection::Memory => "Memory",
            SettingsSection::Archived => "Archived sessions",
        }
    }
}

/// What the main outlet shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Chat,
    Settings(SettingsSection),
}

/// One route-history entry (zeron parity: the renderer's TanStack memory
/// history — every route the user visited, browser-style).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavEntry {
    /// A chat route; the id of the selected chat ("" = the new-chat canvas).
    Chat(String),
    Settings(SettingsSection),
}

/// Browser-style navigation history for the titlebar back/forward buttons
/// (zeron window-controls.tsx semantics): every route change pushes an entry;
/// Back/Forward walk the stack without changing it; pushing while behind the
/// tip truncates the entries ahead (a new branch, exactly like a browser).
#[derive(Debug)]
pub struct NavHistory {
    entries: Vec<NavEntry>,
    index: usize,
}

impl NavHistory {
    pub fn new(initial: NavEntry) -> Self {
        Self {
            entries: vec![initial],
            index: 0,
        }
    }

    pub fn current(&self) -> &NavEntry {
        &self.entries[self.index]
    }

    /// Record a route change. Re-navigating to the current route is a no-op
    /// (selecting the already-selected chat never happened as a navigation);
    /// otherwise any forward branch is truncated and the entry appended.
    pub fn push(&mut self, entry: NavEntry) {
        if *self.current() == entry {
            return;
        }
        self.entries.truncate(self.index + 1);
        self.entries.push(entry);
        self.index += 1;
    }

    /// Swap the current entry in place without growing the stack — the native
    /// equivalent of a `replace: true` navigation (zeron's boot redirect from
    /// `/` into the last-used chat leaves no dead Back target behind).
    pub fn replace(&mut self, entry: NavEntry) {
        self.entries[self.index] = entry;
    }

    pub fn can_back(&self) -> bool {
        self.index > 0
    }

    /// Memory history keeps every entry, so "behind the last entry" is exactly
    /// "can go forward" (zeron window-controls.tsx).
    pub fn can_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }

    pub fn back(&mut self) -> Option<NavEntry> {
        if !self.can_back() {
            return None;
        }
        self.index -= 1;
        Some(self.current().clone())
    }

    pub fn forward(&mut self) -> Option<NavEntry> {
        if !self.can_forward() {
            return None;
        }
        self.index += 1;
        Some(self.current().clone())
    }

    /// Never zero: the history always holds the route it is currently on, so
    /// there is no empty state for an `is_empty` to report.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Sidebar resort glide: 260ms
/// `cubic-bezier(0.22,1,0.36,1)` per-row translate, the View Transitions
/// equivalent.
pub const RESORT: MotionSpec = MotionSpec::new(260, motion::EASE_RESORT);

/// FLIP diff for a keyed list: given the previously rendered order and the new
/// order (key + row height), return each surviving key's paint-only start
/// offset `old_y - new_y` (only keys whose position actually moved). `gap` is
/// the flex gap between rows. Pure — drives the sidebar resort glide.
pub fn resort_offsets(
    old: &[(String, f32)],
    new: &[(String, f32)],
    gap: f32,
) -> std::collections::HashMap<String, f32> {
    let mut old_y = std::collections::HashMap::new();
    let mut y = 0.0_f32;
    for (key, height) in old {
        old_y.insert(key.as_str(), y);
        y += height + gap;
    }
    let mut offsets = std::collections::HashMap::new();
    let mut y = 0.0_f32;
    for (key, height) in new {
        if let Some(prev) = old_y.get(key.as_str()) {
            let dy = prev - y;
            if dy.abs() > 0.5 {
                offsets.insert(key.clone(), dy);
            }
        }
        y += height + gap;
    }
    offsets
}

/// Estimated sidebar row height for the resort diff (title line 17px inside
/// 6px vertical padding + the location subline's 14px line + 2px gap — Active
/// rows always carry the folder · device subline).
/// Session row height (FLIP estimate): one inset identity line plus the
/// bottom breathing room between rows.
const CHAT_ROW_HEIGHT: f32 = 30.0;

/// Branch/worktree group header height: deliberately shorter than a session
/// row so checkout sections read as captions, not as list items.
const BRANCH_GROUP_HEADER_HEIGHT: f32 = 24.0;

/// Project card header height: one project + target-machine identity line.
const GROUP_CARD_HEADER_HEIGHT: f32 = 36.0;

/// Bottom padding of a card body with visible rows, so the last session
/// doesn't sit on the card edge.
const GROUP_CARD_BODY_PADDING: f32 = 4.0;
/// Gap between the opaque project cards (the rows inside a card keep a 2px
/// rhythm; the cards themselves breathe like the main/right cards).
const GROUP_CARD_GAP: f32 = 8.0;

/// Height of the sidebar header row (brand + action buttons), below the
/// titlebar band.
const SIDEBAR_HEADER_HEIGHT: f32 = 40.0;
/// Peak backdrop-blur radius of the sidebar's top scroll-edge effect (at the
/// window's top edge; it eases to zero at the header's bottom).
const SIDEBAR_FROST_BLUR: f32 = 12.0;

/// Drag marker for the sidebar resize handle.
struct SidebarResize;

/// Invisible drag ghost — resize drags render nothing at the cursor.
struct DragGhost;

impl Render for DragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A oneshot width tween (200ms ease-out), driven MANUALLY from render via
/// [`Shell::eval_tween`] — never through a `with_animation` wrapper. gpui keys
/// an animation element's start time by its full global element-id path, so a
/// wrapper that mounts/remounts (route swap, or an ancestor animation keyed by
/// a fresh epoch) silently REPLAYS the tween from t=0. Manual evaluation keeps
/// the element tree's shape constant: a finished or stale tween is exactly the
/// steady state, no matter how the tree around it remounts.
#[derive(Debug, Clone, Copy)]
struct WidthTween {
    from: f32,
    to: f32,
    started: std::time::Instant,
}

impl WidthTween {
    fn new(from: f32, to: f32) -> Self {
        Self {
            from,
            to,
            started: std::time::Instant::now(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SplashPhase {
    Visible,
    FadingOut,
    Gone,
}

/// The chat-row Rename dialog.
struct RenameChatDialog {
    chat_id: String,
    input: Entity<TextInput>,
    /// Focus the input on the dialog's first paint (opened without window access).
    focus_pending: bool,
    _events: Subscription,
}

/// In-app update lifecycle (macOS bundle installs; see `render_update_strip`).
enum UpdateFlow {
    Idle,
    Downloading,
    /// Staged bundle ready to swap in — one click restarts into it.
    Ready(PathBuf),
    Failed(SharedString),
}

/// About dialog + Check for Updates status.
#[derive(Clone, Debug, PartialEq, Eq)]
enum AboutCheck {
    Idle,
    Checking,
    Current,
    Available { latest: SharedString },
    Failed { message: SharedString },
}

struct AboutDialog {
    check: AboutCheck,
    /// A manual check sweeps the Pi Runtime too. It runs independently of the
    /// application check because a newer bundle installs itself, which can
    /// take minutes — the dialog must not wait on it.
    runtime_checking: bool,
}

/// Runtime line of the About dialog. The live `PiUpdateStatus` watch (not the
/// manual call's reply) is the source, so a bundle installing in the
/// background reports progress while the dialog is open.
fn about_runtime_line(
    status: Option<&cypher_engine::pi::packages::PiUpdateStatus>,
    checking: bool,
) -> Option<SharedString> {
    let status = status?;
    if status.applying {
        return Some("Updating the Pi Runtime…".into());
    }
    if checking {
        return Some("Checking the Pi Runtime…".into());
    }
    if let Some(error) = status.error.as_deref() {
        return Some(format!("Pi Runtime check failed: {error}").into());
    }
    if !status.pi_installed {
        return None;
    }
    let packages = status.package_updates.len();
    Some(match (status.pi_update_available, packages) {
        (false, 0) => "Pi Runtime is up to date.".into(),
        (true, 0) => match status.latest_pi_version.as_deref() {
            Some(version) => format!("Pi Runtime update available — Pi {version}").into(),
            None => "Pi Runtime update available.".into(),
        },
        (_, 1) => "Pi Runtime update available — 1 plugin.".into(),
        (_, count) => format!("Pi Runtime update available — {count} plugins.").into(),
    })
}

fn install_kind_label(kind: &cypher_update::InstallKind) -> &'static str {
    match kind {
        cypher_update::InstallKind::MacApp { .. } => "macOS app",
        cypher_update::InstallKind::Managed { .. } => "Installed",
        cypher_update::InstallKind::Unmanaged => "Development build",
    }
}

fn about_check_from_status(
    status: Option<&cypher_update::UpdateStatus>,
    app_version: &str,
) -> AboutCheck {
    let Some(status) = status else {
        return AboutCheck::Idle;
    };
    if let Some(error) = status.error.as_deref().filter(|e| !e.is_empty()) {
        return AboutCheck::Failed {
            message: error.to_string().into(),
        };
    }
    let Some(latest) = status.latest_version.as_deref() else {
        return AboutCheck::Idle;
    };
    if cypher_update::version_newer(latest, app_version) {
        AboutCheck::Available {
            latest: latest.to_string().into(),
        }
    } else if status.checked_at.is_some() {
        AboutCheck::Current
    } else {
        AboutCheck::Idle
    }
}

/// Account lifecycle owned by this process. Sign-in on a local workspace
/// flows through the in-place switch wizard (offer → switch → import → done);
/// `RestartPending` survives only as the fallback when the in-place swap
/// fails and a full quit is the safe way out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncFlow {
    Idle,
    Enabling,
    Canceling,
    /// Signed in on a local runtime: the wizard's choice step (bring local
    /// work / start fresh / later). `notice_open: false` = postponed, badge
    /// in the account menu.
    SwitchOffer {
        notice_open: bool,
    },
    /// Stopping the local runtime and bootstrapping the synced one in-place.
    Switching {
        import: bool,
    },
    /// The one-time import stream is running on the new synced runtime.
    Importing {
        done: usize,
        total: usize,
    },
    /// Import finished; the success step stays until dismissed.
    ImportDone {
        imported: usize,
        skipped: usize,
    },
    /// The import stream reported errors or died early. Explicit retry step —
    /// structural idempotence makes re-running safe (only missing rows copy).
    /// Details ride `runtime_change_error`. `notice_open: false` = postponed:
    /// the dialog is hidden but the failure stays pending, reachable through
    /// the account menu — dismissal must never discard the only retry
    /// entry point (under Synced scope the menu otherwise offers just
    /// Sign out, and the local rows would be unreachable).
    ImportFailed {
        notice_open: bool,
    },
    RestartPending {
        notice_open: bool,
    },
    SignOutConfirm,
    SigningOut,
    SignedOutRestartRequired,
}

impl SyncFlow {
    /// States the in-place switch driver owns end-to-end — auth/scope edges
    /// must not reset them while the runtime is being replaced under the UI.
    fn is_switch_lifecycle(self) -> bool {
        matches!(
            self,
            SyncFlow::Switching { .. }
                | SyncFlow::Importing { .. }
                | SyncFlow::ImportDone { .. }
                | SyncFlow::ImportFailed { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccountMenuAction {
    EnableSync,
    SyncInProgress,
    /// Postponed switch wizard (or legacy restart fallback) — reopen it.
    RestartPending,
    SignOut,
}

const RUNTIME_CHANGE_TIMEOUT: Duration = Duration::from_secs(10);
const RUNTIME_CHANGE_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Wait until a stopped daemon can no longer win the next bootstrap probe and
/// has released the data directory for the replacement runtime.
async fn wait_for_remote_engine_shutdown(
    ipc_socket: std::path::PathBuf,
    data_dir: &std::path::Path,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let port_closed = !cypher_rpc::probe_local(&ipc_socket)
            .await
            .map_err(|e| e.to_string())?;
        if port_closed && InstanceLock::holder(data_dir).is_none() {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "the daemon did not finish stopping within {} seconds",
                timeout.as_secs()
            ));
        }
        tokio::time::sleep(RUNTIME_CHANGE_POLL_INTERVAL).await;
    }
}

/// Stop the engine that owns the synced profile and wait until a local runtime
/// can safely acquire both its IPC socket and data-directory lock.
async fn stop_synced_runtime(
    engine: crate::state::EngineHandle,
    ipc_socket: std::path::PathBuf,
    data_dir: &std::path::Path,
) -> Result<(), String> {
    let stop_error = if matches!(engine.mode(), EngineMode::Remote { .. }) {
        engine
            .client()
            .call(methods::STOP_ENGINE, serde_json::json!({}))
            .await
            .err()
            .map(|error| error.to_string())
    } else {
        None
    };
    engine.shutdown().await;
    match wait_for_remote_engine_shutdown(ipc_socket, data_dir, RUNTIME_CHANGE_TIMEOUT).await {
        Ok(()) => Ok(()),
        Err(error) => match stop_error {
            Some(stop_error) => Err(format!("{stop_error}; {error}")),
            None => Err(error),
        },
    }
}

/// What an import-summary stream item means for the wizard: `Ok((imported,
/// skipped))` only when the engine reported zero errors; otherwise the
/// user-facing failure message. Pure so the partial-failure path is testable.
fn import_summary_outcome(item: &serde_json::Value) -> Result<(usize, usize), String> {
    let count = |key: &str| item.get(key).and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let errors: Vec<&str> = item
        .get("errors")
        .and_then(|e| e.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    if errors.is_empty() {
        return Ok((count("importedChats"), count("skippedChats")));
    }
    let first = errors.first().copied().unwrap_or("unknown error");
    Err(if errors.len() == 1 {
        format!("{} imported, 1 failure: {first}", count("importedChats"))
    } else {
        format!(
            "{} imported, {} failures — first: {first}",
            count("importedChats"),
            errors.len()
        )
    })
}

/// The offer step's description of what a switch would bring along, or `None`
/// when the local profile holds nothing importable. Spaces count as work:
/// a projects-only profile must get the import choice too.
fn local_work_phrase(chats: usize, spaces: usize) -> Option<String> {
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    match (chats, spaces) {
        (0, 0) => None,
        (c, 0) => Some(format!("the {}", plural(c, "session"))),
        (0, s) => Some(format!("the {}", plural(s, "project"))),
        (c, s) => Some(format!(
            "the {} and {}",
            plural(c, "session"),
            plural(s, "project")
        )),
    }
}

fn account_menu_action(scope: Option<WorkspaceScope>, flow: SyncFlow) -> Option<AccountMenuAction> {
    match scope {
        Some(WorkspaceScope::Local) => match flow {
            SyncFlow::Idle => Some(AccountMenuAction::EnableSync),
            SyncFlow::Enabling | SyncFlow::Canceling => Some(AccountMenuAction::SyncInProgress),
            SyncFlow::SwitchOffer { .. } | SyncFlow::RestartPending { .. } => {
                Some(AccountMenuAction::RestartPending)
            }
            SyncFlow::ImportFailed { .. } => Some(AccountMenuAction::RestartPending),
            SyncFlow::Switching { .. }
            | SyncFlow::Importing { .. }
            | SyncFlow::ImportDone { .. } => Some(AccountMenuAction::SyncInProgress),
            SyncFlow::SignOutConfirm
            | SyncFlow::SigningOut
            | SyncFlow::SignedOutRestartRequired => None,
        },
        Some(WorkspaceScope::Synced) => match flow {
            SyncFlow::SignedOutRestartRequired => None,
            // A pending import failure must stay reachable: this is the only
            // surface that can reopen the retry dialog on a synced runtime.
            SyncFlow::ImportFailed { .. } => Some(AccountMenuAction::RestartPending),
            _ if flow.is_switch_lifecycle() => Some(AccountMenuAction::SyncInProgress),
            _ => Some(AccountMenuAction::SignOut),
        },
        Some(WorkspaceScope::Development) | None => None,
    }
}

/// Final UI-side guard before an avatar URL reaches gpui's `img()`: HTTPS
/// only and bounded to 2048 chars. The engine sanitizes every ingress, so
/// this is defense-in-depth — and it also guarantees gpui treats the value as
/// a remote URI, never an embedded file path.
fn safe_avatar_url(url: Option<SharedString>) -> Option<SharedString> {
    let url = url?;
    if url.len() > 2048 {
        return None;
    }
    // The parser percent-encodes whitespace/control chars rather than failing;
    // the raw string must never carry them (a stored avatar URL is fetched
    // verbatim by gpui).
    if url.chars().any(char::is_whitespace) || url.bytes().any(|b| b < 0x20) {
        return None;
    }
    // REAL URL parsing (`url::Url`, the type `reqwest::Url` re-exports): the
    // scheme must be `https`, there must be a host, and there must be no
    // embedded credentials. A hand-rolled prefix check would accept malformed
    // ports/hosts; the parser rejects them — and guarantees gpui treats the
    // value as a remote URI, never an embedded file path. The engine sanitizes
    // every ingress, so this is defense-in-depth.
    let parsed = url::Url::parse(&url).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    if parsed.host_str()?.is_empty() || !parsed.username().is_empty() || parsed.password().is_some()
    {
        return None;
    }
    // The WHATWG parser "ignores slashes" right after `https://` —
    // `https:///a.png` silently normalizes to host `a.png` with an EMPTY
    // authority in the input. A real avatar URL names its host explicitly.
    let rest = url.get(url.find(':')? + 1..)?.strip_prefix("//")?;
    if rest.is_empty() || rest.starts_with('/') {
        return None;
    }
    Some(url)
}

fn sync_flow_after_auth(
    flow: SyncFlow,
    scope: Option<WorkspaceScope>,
    auth: Option<&AuthState>,
) -> SyncFlow {
    match scope {
        Some(WorkspaceScope::Local) => match (flow, auth) {
            // The in-place switch owns its own lifecycle once started.
            (flow, _) if flow.is_switch_lifecycle() => flow,
            // AuthStatus belongs to the runtime, not to the Shell that opened
            // the browser. Every attached viewport must advertise the pending
            // profile switch once any of them completes sign-in.
            (SyncFlow::SwitchOffer { .. }, Some(AuthState::SignedOut)) => SyncFlow::Idle,
            (SyncFlow::RestartPending { .. }, Some(AuthState::SignedOut)) => SyncFlow::Idle,
            (SyncFlow::Canceling, Some(AuthState::SignedIn { .. })) => flow,
            (SyncFlow::SwitchOffer { .. }, Some(AuthState::SignedIn { .. })) => flow,
            (SyncFlow::RestartPending { .. }, Some(AuthState::SignedIn { .. })) => flow,
            (_, Some(AuthState::SignedIn { .. })) => SyncFlow::SwitchOffer { notice_open: true },
            _ => flow,
        },
        Some(WorkspaceScope::Synced) => match auth {
            // AuthStatus is shared by every viewport attached to the runtime.
            // Once a synced store loses its credentials, every Shell must stop:
            // letting another viewport sign in would authenticate a new account
            // while the engine still serves the previous account's fixed store.
            Some(AuthState::SignedOut) => SyncFlow::SignedOutRestartRequired,
            _ => match flow {
                SyncFlow::SignOutConfirm
                | SyncFlow::SigningOut
                | SyncFlow::SignedOutRestartRequired => flow,
                flow if flow.is_switch_lifecycle() => flow,
                _ => SyncFlow::Idle,
            },
        },
        Some(WorkspaceScope::Development) => SyncFlow::Idle,
        None => flow,
    }
}

const DEFAULT_PERSONAL_ORG_NAME: &str = "Personal";

/// Organization setup gate. A first personal organization is provisioned
/// automatically; the UI is only interactive when an account belongs to
/// multiple organizations and needs a selection.
struct OrgGateUi {
    orgs: Loadable<Vec<OrgRow>>,
    submitting: bool,
    error: Option<SharedString>,
    task: Option<Task<()>>,
}

/// The session slots behind a window's workspace tabs: one per open tab,
/// the focus/follow bookkeeping, and the boot-time layout restore.
#[derive(Default)]
struct SlotTable {
    /// One slot per open workspace tab (created on open, dropped on close —
    /// dropping the context kills its watches).
    slots: std::collections::HashMap<session::SlotId, session::SessionSlot>,
    next_slot_id: session::SlotId,
    /// The slots on screen at the last workspace change (see
    /// [`Shell::dismiss_hidden_comment_ui`]).
    shown_slots: Vec<session::SlotId>,
    /// The focused tab main's selection last followed (see
    /// [`Shell::sync_follow`]).
    followed: Option<crate::workspace::TabKey>,
    /// Land keyboard focus in the focused slot's composer on the next
    /// render (routing changes the focused tile without a window handle).
    focus_pending: bool,
    /// Boot landing ran (the first chats frame restored the saved layout or
    /// opened a tab). Layout saves wait for it, so a boot-time save never
    /// overwrites the saved layout with the empty placeholder.
    boot_landed: bool,
    /// The persisted layout to restore at boot landing: the main window's
    /// `UiSettings.workspace`, a project window's
    /// `UiSettings.project_workspaces[project]`. Taken once.
    saved_workspace: Option<crate::workspace::Workspace>,
}

/// What closed session tabs leave behind, restored when the session's slot
/// is created again.
#[derive(Default)]
struct ClosedTabStash {
    /// Unsent drafts + staged attachments of closed session tabs, restored
    /// when the session's slot is created again (drafts used to survive chat
    /// switches). In memory only. Also holds a background fork's prefill
    /// until its tab is first shown.
    drafts: std::collections::HashMap<String, (String, Vec<crate::attachments::StagedAttachment>)>,
    /// Terminal panels of closed session tabs, by chat id: their PTYs keep
    /// running (a long job stays reachable) and the panel re-binds to the
    /// session's next slot. Closed for good when the chat is deleted.
    terminals: std::collections::HashMap<String, Entity<TerminalPanel>>,
}

/// Measured tile geometry (paint-time canvases) and the per-tile state that
/// reads it: tab-strip scrolling, the session rail's entrance, tab drags.
#[derive(Default)]
struct TileGeometry {
    /// Per tile: its tab strip's scroll handle and the (active tab, tab
    /// count) last scrolled into view — a change scrolls the active tab
    /// fully into view once.
    tile_tab_scroll: std::collections::HashMap<
        crate::workspace::GroupId,
        (
            gpui::ScrollHandle,
            Option<(crate::workspace::TabKey, usize)>,
        ),
    >,
    /// Split containers' measured bounds by tree path (paint-time canvas),
    /// read by the split handles' drag math.
    split_bounds: std::rc::Rc<
        std::cell::RefCell<std::collections::HashMap<Vec<usize>, gpui::Bounds<Pixels>>>,
    >,
    /// The tile whose session rail last appeared, and a counter bumped each
    /// time focus moves to another tile — keys the rail's entrance
    /// animation so it replays in the newly focused tile.
    rail_focus: (Option<crate::workspace::GroupId>, u64),
    /// Tile bodies' measured bounds by group (paint-time canvas), read by
    /// the session-tab drag's drop-zone hit test.
    tile_bounds: std::rc::Rc<
        std::cell::RefCell<
            std::collections::HashMap<crate::workspace::GroupId, gpui::Bounds<Pixels>>,
        >,
    >,
    /// A live session-tab drag (tile drop catchers mount while `Some`).
    tab_drop: Option<workspace_view::TabDropState>,
}

/// The window's popover menus (each a [`popover::Popup`] keyed by what it
/// opened for).
#[derive(Default)]
struct ShellMenus {
    /// The dock surface strip's `+` menu, for the slot that opened it (one
    /// menu is open at a time).
    right_plus: popover::Popup<session::SlotId>,
    /// The titlebar cluster's layout presets popover.
    layout: popover::Popup<()>,
    /// Session-row context menu: (chat id, window position).
    chat: popover::Popup<(String, Point<Pixels>)>,
    /// Space-row context menu (dropdown rows): (space id, window position).
    space: popover::Popup<(String, Point<Pixels>)>,
    /// Sidebar view menu (device + time filters, sort): window position.
    sidebar_view: popover::Popup<Point<Pixels>>,
    /// Project glyph/colour picker: (space id, window position).
    space_style: popover::Popup<(String, Point<Pixels>)>,
    /// Bot context menu: (bot id, window position).
    bot: popover::Popup<(String, Point<Pixels>)>,
    /// The Botboard's bot switcher list (its filter lives in the board).
    bot_switcher: popover::Popup<()>,
    /// The Botboard sidebar header's overflow Workspace toolbar menu (`…`).
    bot_toolbar: popover::Popup<()>,
    user: popover::Popup<()>,
}

/// The settings pages (each created on first visit and kept for the return
/// trip), their subscriptions, and the first-run setup overlay.
struct SettingsPages {
    devices: Option<Entity<DevicesPage>>,
    encryption: Option<Entity<crate::settings::encryption::EncryptionPage>>,
    archived: Option<Entity<ArchivedPage>>,
    appearance: Option<Entity<AppearancePage>>,
    notifications: Option<Entity<NotificationsPage>>,
    shortcuts: Option<Entity<ShortcutsPage>>,
    providers: Option<Entity<ProvidersPage>>,
    titles: Option<Entity<crate::settings::titles::TitlesPage>>,
    target: Entity<DeviceTarget>,
    harnesses: Option<Entity<HarnessesPage>>,
    commands: Option<Entity<CommandsPage>>,
    commands_sub: Option<Subscription>,
    mcp: Option<Entity<McpPage>>,
    permissions: Option<Entity<crate::settings::permissions::PermissionsPage>>,
    computer_use: Option<Entity<crate::settings::computer_use::ComputerUsePage>>,
    subagents: Option<Entity<SubagentsPage>>,
    github: Option<Entity<crate::settings::github::GithubPage>>,
    memory: Option<Entity<crate::settings::memory::MemorySettingsPage>>,
    setup: Option<Entity<SetupPage>>,
    setup_sub: Option<Subscription>,
    /// Continue/Skip dismissed the overlay for this process.
    setup_dismissed: bool,
    shortcuts_sub: Option<Subscription>,
    notifications_sub: Option<Subscription>,
}

/// The window's modal dialogs and palettes; each is `Some` while open.
#[derive(Default)]
struct ShellDialogs {
    rename_chat: Option<RenameChatDialog>,
    /// Chat id awaiting delete confirmation.
    delete_chat: Option<String>,
    /// The quick-chat device palette (sidebar header "Quick chat").
    quick_chat: Option<spaces::QuickChatFlow>,
    /// Follow-up after the last session of a linked worktree was deleted.
    delete_worktree: Option<OrphanWorktree>,
    rename_space: Option<RenameSpaceDialog>,
    /// Space id awaiting delete confirmation (hard delete + session cascade).
    delete_space: Option<String>,
    /// The move-sessions palette (a session, or a project's sessions, to
    /// another project).
    move_sessions: Option<spaces::MoveSessionsFlow>,
    /// The add-space palette (⌘K-style; device tabs + folder search), `Some`
    /// while open.
    add_space: Option<AddSpaceFlow>,
    /// The bot create/edit dialog.
    bot: Option<bots::BotDialog>,
    /// Bot id awaiting delete confirmation.
    delete_bot: Option<String>,
    /// "Encrypt this chat / workspace?": what, and the chat whose row
    /// carries the request (a workspace's own chat for a workspace).
    encrypt: Option<(crate::encryption::EncryptTarget, String)>,
}

impl ShellDialogs {
    /// Whether any dialog or palette is up.
    fn any_open(&self) -> bool {
        let Self {
            rename_chat,
            delete_chat,
            quick_chat,
            delete_worktree,
            rename_space,
            delete_space,
            move_sessions,
            add_space,
            bot,
            delete_bot,
            encrypt,
        } = self;
        rename_chat.is_some()
            || delete_chat.is_some()
            || quick_chat.is_some()
            || delete_worktree.is_some()
            || rename_space.is_some()
            || delete_space.is_some()
            || move_sessions.is_some()
            || add_space.is_some()
            || bot.is_some()
            || delete_bot.is_some()
            || encrypt.is_some()
    }
}

/// In-app update state: the bundle update's progress, the About dialog,
/// the one-click Pi update, and the relaunch after a remote update.
struct UpdateUi {
    /// The engine replaced this app's bundle (a Devices → Update, possibly
    /// from another machine) and armed the relauncher: quit exactly once.
    relaunch_quit_sent: bool,
    /// Local lifecycle of an in-app update (macOS bundle swap) — the engine's
    /// UpdateStatus stream says WHETHER one exists; this says how far the
    /// download/stage of it has come in this process.
    flow: UpdateFlow,
    task: Option<Task<()>>,
    about: Option<AboutDialog>,
    about_task: Option<Task<()>>,
    about_runtime_task: Option<Task<()>>,
    /// Version whose update strip the user dismissed (advisory installs only —
    /// a newer release shows the strip again).
    dismissed: Option<String>,
    /// One-click Pi CLI + extension update request. The engine publishes the
    /// checker-side applying/error state; this local bit closes the
    /// click-to-first-watch-frame double-click window.
    pi_busy: bool,
    pi_task: Option<Task<()>>,
    /// How this binary was installed — decides the strip's click behavior.
    /// Cached: `detect_install` stats `current_exe` and this renders per frame.
    install: cypher_update::InstallKind,
}

/// The local→synced account lifecycle: the organization gate, the sync
/// step, sign-in, runtime switches and the one-time import.
struct SyncUi {
    org: Option<OrgGateUi>,
    flow: SyncFlow,
    auth_task: Option<Task<()>>,
    runtime_change_task: Option<Task<()>>,
    runtime_change_error: Option<SharedString>,
    /// The one-time local→synced import stream (switch wizard progress step).
    import_task: Option<Task<()>>,
    /// Title of the chat the import stream is copying right now.
    import_current: Option<SharedString>,
}

/// The sidebar's local UI state: scroll, the notice strip, the resort
/// FLIP glide and the collapsed disclosure groups.
struct SidebarUi {
    /// Scroll position of the sidebar lists region (drives its edge fades).
    scroll: gpui::ScrollHandle,
    /// Inline sidebar error strip (mutation failures); click dismisses.
    notice: Option<SharedString>,
    /// Last rendered sidebar order (key + estimated height) — the FLIP baseline
    /// for the resort glide.
    prev_order: Vec<(String, f32)>,
    /// Per-key paint offsets of the resort in flight, keyed elements restart on
    /// `resort_epoch` bumps.
    resort: std::collections::HashMap<String, f32>,
    /// Keys that just appeared in a live list (fade in, no glide).
    new_keys: std::collections::HashSet<String>,
    resort_epoch: usize,
    /// Collapsed sidebar disclosure groups — local Shell UI state, never
    /// persisted or synced (see `spaces::project_group_key` /
    /// `spaces::branch_group_key` for the deterministic key shapes). A
    /// project key hides the whole card body; a branch/worktree key hides
    /// that group's session rows. Everything defaults expanded.
    collapsed: std::collections::HashSet<String>,
    /// Key of the project holding the selected session — the one project
    /// rendered as a floating card; every other one is a bare group.
    focused_card: Option<String>,
    /// The card that held focus before the last move, and the 0→1 tween
    /// handing the lift from it to `focused_card`.
    focus_from: Option<String>,
    focus_tween: Option<WidthTween>,
    /// The one floating plate under the focused card, gliding between cards.
    plate: spaces::CardPlate,
    /// The cached sidebar's working marks and hover fades, carried through
    /// the frames that replay it (see [`sidebar_pane`]).
    live: LiveLayer,
    /// The view menu's typed "last active" window; dropped once the menu is
    /// gone so its focus doesn't outlive it.
    time_input: Option<(Entity<TextInput>, Subscription)>,
    /// The view menu's last-active slider track, measured at paint (where a
    /// click or drag lands on it).
    time_track: std::rc::Rc<std::cell::Cell<Option<gpui::Bounds<Pixels>>>>,
    /// The slider's thumb is held (pressed or dragging): it swells into a
    /// glass lens. The spring toward the new state starts from (value, at).
    time_pressed: bool,
    time_press: Option<(f32, std::time::Instant)>,
}

/// Dev/testing knobs (`CYPHER_OPEN_DIALOG`, `CYPHER_FORCE_GATE`); see
/// [`debug_knobs`]. Main window only.
struct DevKnobs {
    /// `CYPHER_FORCE_GATE=setup` keeps the first-run overlay visible.
    setup: bool,
    /// Dev/testing knobs (`CYPHER_OPEN_DIALOG`, `CYPHER_FORCE_GATE`) — see
    /// [`Shell::new`].
    open_dialog: Option<String>,
    gate: Option<GatePhase>,
}

/// The shell's manually driven tweens (sidebar width, titlebar cluster)
/// and this render pass's motion bookkeeping.
#[derive(Default)]
struct ShellMotion {
    sidebar_tween: Option<WidthTween>,
    /// 200ms ease-out tween of the cluster start on fullscreen toggles.
    titlebar_tween: Option<WidthTween>,
    /// `motion::reduced_motion` snapshot, refreshed at the top of each render
    /// pass so [`Shell::eval_tween`] (called from `&self` render helpers) can
    /// snap without a `cx`.
    reduced_motion: bool,
    /// Set by [`Shell::eval_tween`] when any tween is mid-flight this frame;
    /// render schedules the next animation frame off it.
    active: std::cell::Cell<bool>,
}

/// What the titlebar tracks: fullscreen (the traffic-light inset) and a
/// window drag armed from its strip.
#[derive(Default)]
struct TitlebarState {
    /// Last observed `window.is_fullscreen()` (`None` before first paint) —
    /// flips key the traffic-light inset tween.
    fullscreen: Option<bool>,
    /// Armed by mouse-down on a titlebar strip; the next mouse-move hands the
    /// drag to the compositor (zed's platform-titlebar pattern).
    should_move: bool,
    /// The traffic-light inset last handed to the window, so the native
    /// buttons only move when the sidebar tween changes it.
    light_inset: Option<f32>,
}

/// Keyboard focus fallback: keyboard shortcuts dispatch through the window
/// focus chain, so with nothing focused they go dead.
struct FocusFallback {
    /// Focus fallback (registered on first paint — [`Shell::new`] has no
    /// window): keyboard shortcuts dispatch through the window focus chain, so
    /// with nothing focused they go dead. Initial focus lands on the composer
    /// and focus lost with no successor routes back there.
    sub: Option<Subscription>,
    /// Keyboard landing spot when the focused tile has no composer (an empty
    /// group): tracked on the root so window shortcuts keep dispatching.
    root: gpui::FocusHandle,
}

/// The shared floating Comment pill/editor and its event forwarding.
struct CommentUi {
    /// Shared floating Comment pill/editor: rendered above every
    /// clipped surface; surfaces (transcript, diff panes, terminals) drive
    /// it through the weak handles they hold.
    popup: Entity<crate::comment_popup::CommentPopup>,
    /// CommentPopup → composer comment forwarding (subscribed ONCE).
    _events: Subscription,
}

/// What drives the user's attention outside the window: Desktop notifications
/// (chimes and banners), the Dock badge, and the desktop activity the engine is
/// told about.
#[derive(Default)]
struct Attention {
    /// Unified session & workspace notification baselines (baseline-seeded on
    /// first appearance so boot never floods).
    notifications: crate::shell::notifications::DesktopNotifications,
    /// The count last written to the Dock badge (`None` = never written), so
    /// frequent state notifies only touch AppKit when the number changes.
    dock_badge: Option<usize>,
    /// Last observed `window.is_window_active()` — rising edge fires a
    /// ProbeSync so a broadcast-deaf room heals as the user looks at the app.
    was_window_active: bool,
    notification_activity: crate::shell::notification_activity::DesktopActivity,
}

/// The boot splash: its phase and the fade-out timer.
struct Splash {
    phase: SplashPhase,
    task: Option<Task<()>>,
}

pub struct Shell {
    /// The window's main state: lists (sidebar, spaces, sessions) in
    /// lists-only mode — its `selected_chat` FOLLOWS the focused tile's
    /// session (sidebar highlight, nav history, cycle order, space
    /// implication). Each tile renders from its own session context.
    state: Entity<AppState>,
    /// The tiled session layout (docs/design/workspace-layout.md).
    workspace: crate::workspace::Workspace,
    /// The session slots behind the workspace's tabs, and how main follows
    /// the focused one.
    tiles: SlotTable,
    /// The Botboard's conversation slot and detail panel (main window).
    board: bots::BoardUi,
    /// What closed session tabs leave behind for their next slot.
    closed_tabs: ClosedTabStash,
    /// The main state's chats generation `prune_tabs` last judged: only a
    /// NEW chats frame may close a tab whose chat is missing from the list.
    seen_chats_generation: u64,
    /// Chats this window just created (a fork, a promoted side chat) whose
    /// row may trail a chats frame or two, by creation time: their tabs
    /// aren't closed as deleted until a frame lists them (which clears the
    /// entry) or [`tabs::EXPECTED_CHAT_TTL`] passes.
    expected_chats: std::collections::HashMap<String, std::time::Instant>,
    /// One re-render per shown extension notice, when it expires: chat →
    /// (the notice's arrival, the timer).
    notice_timers: std::collections::HashMap<String, (chrono::DateTime<Utc>, Task<()>)>,
    /// Tile measurements and the tab-strip, rail and tab-drag state they drive.
    geometry: TileGeometry,
    /// The window's popover menus.
    menus: ShellMenus,
    /// Chat outlet vs settings pages.
    route: Route,
    /// Route history behind the titlebar back/forward buttons (§ nav history).
    nav: NavHistory,
    /// The settings pages, created on first visit, and the first-run setup.
    pages: SettingsPages,
    /// Dev/testing knobs (`CYPHER_OPEN_DIALOG`, `CYPHER_FORCE_GATE`) — see
    /// [`debug_knobs`].
    dev: DevKnobs,
    /// The window's modal dialogs and palettes (`None` while closed).
    dialogs: ShellDialogs,
    /// In-app updates, the About dialog and the Pi runtime update.
    updates: UpdateUi,
    /// The one-time "What's new" card after a large update.
    whats_new: whats_new::WhatsNewUi,
    /// Scratch-folder removal after a quick chat was deleted (host RPC).
    scratch_cleanup_task: Option<Task<()>>,
    /// In-flight `StopDesktopControl` invoked from the desktop status chrome.
    desktop_stop_busy: bool,
    desktop_stop_task: Option<Task<()>>,
    /// Sidebar scroll, notice strip, resort glide and disclosure state.
    sidebar: SidebarUi,
    /// The sidebar column's content as a cached view (see [`sidebar_pane`]).
    sidebar_pane: Entity<sidebar_pane::SidebarPane>,
    /// Leases the pulse clock for loaders the shell renders itself, so pulses
    /// don't notify the shell (and through it the cached sidebar).
    pulse_ticker: Entity<sidebar_pane::PulseTicker>,
    /// `settings.last_space_id` applied once after the first spaces frame.
    space_boot_applied: bool,
    /// Chimes, the Dock badge and desktop activity.
    attention: Attention,
    /// Session Fork idempotence: `(sourceChatId, anchorMessageId) → requestId`
    /// (the client-minted target chat id). The SAME id is reused across RPC
    /// errors / lost replies so a retry returns the already-created chat;
    /// the mapping is dropped on a definitive reply (Created or typed
    /// Unavailable).
    fork_request_ids: std::collections::HashMap<(String, String), String>,
    /// The local→synced account lifecycle and runtime switches.
    sync: SyncUi,
    mutate_task: Option<Task<()>>,
    /// The bot dialog's in-flight `CreateBot`.
    bot_task: Option<Task<()>>,
    delete_worktree_task: Option<Task<()>>,
    /// Kept for the failed-gate "Retry" action.
    boot: EngineBootConfig,
    data_dir: PathBuf,
    settings: UiSettings,
    /// Manually driven tweens and this frame's motion bookkeeping.
    motion: ShellMotion,
    /// Fullscreen tracking and the titlebar's window drag.
    titlebar: TitlebarState,
    /// The boot splash.
    splash: Splash,
    save_task: Option<Task<()>>,
    /// Where keyboard focus lands when nothing else holds it.
    focus: FocusFallback,
    /// 1s heartbeat re-rendering the working indicator (elapsed + flavour word).
    _ticker: Task<()>,
    _state_observation: Subscription,
    /// The shared Comment pill/editor.
    comments: CommentUi,
    /// The project a project window is dedicated to; `None` in the main
    /// window (see `shell/windows.rs`).
    project_window: Option<String>,
}

/// Pure presentation of the update strip: given the engine's last
/// UpdateStatus, the version running in THIS process, the version the user
/// dismissed, and this install's flow, decide whether a strip is visible and
/// what it says. Rendered by [`Shell::render_update_strip`]; unit-tested.
struct UpdateStripView {
    label: SharedString,
    clickable: bool,
    /// Failure tone (mac flow): label in danger color, chip tinted red.
    failed: bool,
}

struct PiUpdateStripView {
    label: SharedString,
    clickable: bool,
    failed: bool,
}

fn pi_update_strip_view(
    status: Option<&cypher_engine::pi::packages::PiUpdateStatus>,
    local_busy: bool,
) -> Option<PiUpdateStripView> {
    let status = status?;
    if !status.update_available() {
        return None;
    }
    let package_count = status.package_updates.len();
    let busy = local_busy || status.applying;
    let failed = !busy && status.error.is_some();
    let label = if busy {
        "Updating Pi and plugins…".into()
    } else if failed {
        "Pi/plugin update failed — click to retry".into()
    } else if status.pi_update_available && package_count > 0 {
        format!("Pi and {package_count} plugin updates available").into()
    } else if status.pi_update_available {
        match status.latest_pi_version.as_deref() {
            Some(version) => format!("Pi update available — v{version}").into(),
            None => "Pi update available".into(),
        }
    } else if package_count == 1 {
        "1 plugin update available".into()
    } else {
        format!("{package_count} plugin updates available").into()
    };
    Some(PiUpdateStripView {
        label,
        clickable: !busy,
        failed,
    })
}

fn update_strip_view(
    status: Option<&cypher_update::UpdateStatus>,
    app_version: &str,
    dismissed: Option<&str>,
    mac_app: bool,
    flow: &UpdateFlow,
) -> Option<UpdateStripView> {
    let status = status?;
    let latest = status.latest_version.as_deref()?;
    // The engine may be a DIFFERENT-version daemon than the UI process it
    // serves, so its `update_available` reflects the engine's own version and
    // must not gate this process's strip. Show iff `latest` is newer than the
    // version running here; install kind only changes the action.
    if !cypher_update::version_newer(latest, app_version) {
        return None;
    }
    if dismissed == Some(latest) {
        return None;
    }
    let (label, clickable, failed) = if mac_app {
        match flow {
            UpdateFlow::Idle => (format!("Update available — v{latest}").into(), true, false),
            UpdateFlow::Downloading => (format!("Downloading v{latest}…").into(), false, false),
            UpdateFlow::Ready(_) => ("Update ready — restart to apply".into(), true, false),
            UpdateFlow::Failed(message) => (format!("Update failed: {message}").into(), true, true),
        }
    } else {
        (
            format!("Update available — v{latest} · run `cypher update`").into(),
            true,
            false,
        )
    };
    Some(UpdateStripView {
        label,
        clickable,
        failed,
    })
}

impl Shell {
    /// The main window's shell.
    pub fn new(
        state: Entity<AppState>,
        boot: EngineBootConfig,
        data_dir: PathBuf,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut shell = Self::build(state, boot, data_dir, None, cx);
        shell.register_main_window(cx);
        shell
    }

    /// Shared by the main window and project windows
    /// ([`Shell::new_project_window`]). A project window leaves the app-wide
    /// globals (keymap, hidden slash commands) and the dev capture knobs to
    /// the main window.
    fn build(
        state: Entity<AppState>,
        boot: EngineBootConfig,
        data_dir: PathBuf,
        project_window: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let main_window = project_window.is_none();
        let observation = cx.observe(&state, |this: &mut Shell, state, cx| {
            this.on_state_changed(&state, cx);
            cx.notify();
        });
        // The shared comment popup is created FIRST so every surface can
        // hold a weak handle to it.
        let comment_popup = cx.new(crate::comment_popup::CommentPopup::new);
        let shell = cx.weak_entity();
        let sidebar_pane = cx.new(|_| sidebar_pane::SidebarPane::new(shell));
        let pulse_ticker = cx.new(|_| sidebar_pane::PulseTicker);
        if main_window {
            crate::prefs::slash_commands::publish_shown(Vec::new(), cx);
        }
        // Lists-only: the session tiles' contexts own the transcripts; this
        // state's selection just follows the focused tile.
        state.update(cx, |s, cx| s.set_transcript_watches(false, cx));
        let comment_popup_events = Self::subscribe_comment_popup(&comment_popup, cx);
        let ticker = Self::spawn_heartbeat(cx);
        let settings_target = cx.new(|cx| DeviceTarget::new(state.clone(), cx));
        let settings = UiSettings::load(&data_dir);
        // A project window's entry here is the file's; the main window's
        // live copy replaces it right after the window opens
        // (`open_project_window`).
        let saved_workspace = match &project_window {
            None => settings.workspace.clone(),
            Some(project) => settings.project_workspaces.get(project).cloned(),
        };
        if main_window {
            crate::prefs::slash_commands::publish_shown(settings.shown_slash_commands.clone(), cx);
            // Bind the customizable shortcuts from the persisted keymap.
            apply_keymap(cx, &settings.keymap);
        }
        let route = Self::boot_route(&state, main_window, cx);
        let (debug_dialog, debug_setup, debug_gate) = debug_knobs(main_window);
        let whats_new_due = main_window
            && crate::whats_new::should_show(
                settings.seen_update_intro,
                settings.setup_completed,
                debug_dialog.as_deref() == Some("whats-new"),
            );
        let nav = NavHistory::new(match route {
            Route::Chat => NavEntry::Chat(String::new()),
            Route::Settings(section) => NavEntry::Settings(section),
        });
        let mut attention = Attention::default();
        attention.notifications.seed(state.read(cx), Utc::now());
        Self {
            state,
            workspace: crate::workspace::Workspace::new(),
            tiles: SlotTable {
                saved_workspace,
                ..Default::default()
            },
            board: bots::BoardUi::default(),
            closed_tabs: ClosedTabStash::default(),
            seen_chats_generation: 0,
            expected_chats: std::collections::HashMap::new(),
            notice_timers: std::collections::HashMap::new(),
            geometry: TileGeometry::default(),
            menus: ShellMenus::default(),
            route,
            nav,
            pages: SettingsPages {
                devices: None,
                encryption: None,
                archived: None,
                appearance: None,
                notifications: None,
                shortcuts: None,
                providers: None,
                titles: None,
                target: settings_target,
                harnesses: None,
                commands: None,
                commands_sub: None,
                mcp: None,
                permissions: None,
                computer_use: None,
                subagents: None,
                github: None,
                memory: None,
                setup: None,
                setup_sub: None,
                setup_dismissed: false,
                shortcuts_sub: None,
                notifications_sub: None,
            },
            dev: DevKnobs {
                setup: debug_setup,
                open_dialog: debug_dialog,
                gate: debug_gate,
            },
            dialogs: ShellDialogs::default(),
            whats_new: whats_new::WhatsNewUi::new(whats_new_due),
            updates: UpdateUi {
                relaunch_quit_sent: false,
                flow: UpdateFlow::Idle,
                task: None,
                about: None,
                about_task: None,
                about_runtime_task: None,
                dismissed: None,
                pi_busy: false,
                pi_task: None,
                install: cypher_update::detect_install(),
            },
            scratch_cleanup_task: None,
            desktop_stop_busy: false,
            desktop_stop_task: None,
            sidebar: SidebarUi {
                scroll: gpui::ScrollHandle::new(),
                notice: None,
                prev_order: Vec::new(),
                resort: std::collections::HashMap::new(),
                new_keys: std::collections::HashSet::new(),
                resort_epoch: 0,
                collapsed: std::collections::HashSet::new(),
                focused_card: None,
                focus_from: None,
                focus_tween: None,
                plate: Default::default(),
                live: LiveLayer::default(),
                time_input: None,
                time_track: Default::default(),
                time_pressed: false,
                time_press: None,
            },
            sidebar_pane,
            pulse_ticker,
            space_boot_applied: false,
            attention,
            fork_request_ids: std::collections::HashMap::new(),
            sync: SyncUi {
                org: None,
                flow: SyncFlow::Idle,
                auth_task: None,
                runtime_change_task: None,
                runtime_change_error: None,
                import_task: None,
                import_current: None,
            },
            mutate_task: None,
            bot_task: None,
            delete_worktree_task: None,
            boot,
            data_dir,
            settings,
            motion: ShellMotion::default(),
            titlebar: TitlebarState::default(),
            splash: Splash {
                phase: SplashPhase::Visible,
                task: None,
            },
            save_task: None,
            focus: FocusFallback {
                sub: None,
                root: cx.focus_handle(),
            },
            _ticker: ticker,
            _state_observation: observation,
            comments: CommentUi {
                popup: comment_popup,
                _events: comment_popup_events,
            },
            project_window,
        }
    }

    /// CommentPopup → the owning tile: a comment saved in any surface's
    /// anchored editor lands in the pending list (the status-strip
    /// indicator) of the tile showing that chat. Subscribed ONCE — the
    /// event carries the chat id that was selected when the selection
    /// settled (each surface captured it); the composer's guard still
    /// drops a comment whose chat is no longer selected.
    fn subscribe_comment_popup(
        comment_popup: &Entity<crate::comment_popup::CommentPopup>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(comment_popup, {
            move |this: &mut Shell, _, event: &crate::comment_popup::CommentPopupEvent, cx| {
                match event {
                    crate::comment_popup::CommentPopupEvent::CommentSaved {
                        chat_id,
                        quote,
                        origin,
                        comment,
                    } => {
                        let Some(composer) = this
                            .slot_for_chat(chat_id, cx)
                            .and_then(|sid| this.tiles.slots.get(&sid))
                            .map(|slot| slot.composer.clone())
                        else {
                            return;
                        };
                        composer.update(cx, |composer, cx| {
                            composer.add_comment(
                                chat_id.clone(),
                                quote.clone(),
                                origin.clone(),
                                comment.clone(),
                                cx,
                            )
                        });
                    }
                    crate::comment_popup::CommentPopupEvent::SideChatRequested {
                        chat_id,
                        source,
                        selected_text,
                        origin,
                    } => {
                        // Open a temporary Side Chat from the settled
                        // selection (the shell owns the StartSideChat call and
                        // the dock tab). The selected quote rides along so the
                        // engine validates + injects it on the first send.
                        let Some(sid) = this.slot_for_chat(chat_id, cx) else {
                            return;
                        };
                        this.open_side_chat(
                            sid,
                            chat_id.clone(),
                            source.clone(),
                            selected_text.clone(),
                            origin.clone(),
                            cx,
                        );
                    }
                }
            }
        })
    }

    /// Working-indicator heartbeat: notify once a second while a session is
    /// live so elapsed time and the flavour word stay fresh.
    fn spawn_heartbeat(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |shell: &mut Shell, cx| {
                    // Any visible tile's session counts.
                    let (live, poll_computer_use) = {
                        let s = shell.state.read(cx);
                        let now = Utc::now();
                        let live = shell
                            .shown_chats()
                            .iter()
                            .any(|id| s.indicator_for(id, now) != Indicator::None);
                        let any_local_running = s.sessions.iter().any(|session| {
                            matches!(
                                session.status,
                                cypher_proto::SessionStatus::Working
                                    | cypher_proto::SessionStatus::AwaitingInput
                            ) && s.local_device_id.as_deref() == Some(session.device_id.as_str())
                        });
                        let computer_use_watchable = match s.computer_use.as_ref() {
                            Some(status) => {
                                status.active_lock.is_some()
                                    || (status.eligible && any_local_running)
                            }
                            None => any_local_running,
                        };
                        let in_computer_use_settings =
                            shell.route == Route::Settings(SettingsSection::ComputerUse);
                        (
                            live,
                            computer_use_watchable
                                || (in_computer_use_settings
                                    && s.computer_use.as_ref().is_some_and(|st| {
                                        st.platform_supported && st.desktop_host_active
                                    })),
                        )
                    };
                    if poll_computer_use {
                        shell
                            .state
                            .update(cx, |state, cx| state.refresh_computer_use(cx));
                    }
                    if live
                        || shell
                            .attention
                            .notification_activity
                            .heartbeat_due(std::time::Instant::now())
                    {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
    }

    /// Dev/testing knob: `CYPHER_OPEN_ROUTE=settings[/<section>]` boots
    /// straight into a settings section — these pages have no deep link and
    /// synthetic input can't reach them on headless compositors.
    fn boot_route(state: &Entity<AppState>, main_window: bool, cx: &mut Context<Self>) -> Route {
        match cypher_env::var("OPEN_ROUTE")
            .filter(|_| main_window)
            .as_deref()
        {
            Some("settings") => Route::Settings(SettingsSection::Harnesses),
            Some("settings/devices") => Route::Settings(SettingsSection::Devices),
            Some("settings/encryption") => Route::Settings(SettingsSection::Encryption),
            Some("settings/providers") => Route::Settings(SettingsSection::Providers),
            Some("settings/titles") => Route::Settings(SettingsSection::Titles),
            Some("settings/harnesses") => Route::Settings(SettingsSection::Harnesses),
            Some("settings/commands") => Route::Settings(SettingsSection::Commands),
            Some("settings/mcp") => Route::Settings(SettingsSection::Mcp),
            Some("settings/permissions") => Route::Settings(SettingsSection::Permissions),
            Some("settings/computer-use") => Route::Settings(SettingsSection::ComputerUse),
            Some("settings/subagents") => Route::Settings(SettingsSection::Subagents),
            Some("settings/github") => Route::Settings(SettingsSection::Github),
            Some("settings/appearance") => Route::Settings(SettingsSection::Appearance),
            Some("settings/notifications") => Route::Settings(SettingsSection::Notifications),
            Some("settings/shortcuts") => Route::Settings(SettingsSection::Shortcuts),
            Some("settings/memory") => Route::Settings(SettingsSection::Memory),
            Some("settings/archived") => Route::Settings(SettingsSection::Archived),
            // `new` pins the new-chat canvas (suppresses boot auto-select).
            Some("new") => {
                state.update(cx, |s, _| s.auto_selected = true);
                Route::Chat
            }
            _ => Route::Chat,
        }
    }

    // ---- layout state ----

    fn sidebar_target(&self) -> f32 {
        if self.settings.sidebar_collapsed {
            0.0
        } else {
            self.settings.sidebar_width
        }
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        let from = self.sidebar_target();
        self.settings.sidebar_collapsed = !self.settings.sidebar_collapsed;
        self.motion.sidebar_tween = Some(WidthTween::new(from, self.sidebar_target()));
        self.schedule_save(cx);
        cx.notify();
    }

    fn on_sidebar_drag(
        &mut self,
        event: &gpui::DragMoveEvent<SidebarResize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let x = f32::from(event.event.position.x);
        self.settings.sidebar_width = x.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        self.settings.sidebar_collapsed = false;
        self.motion.sidebar_tween = None; // live drag tracks the pointer directly
        self.schedule_save(cx);
        cx.notify();
    }

    /// Debounced settings write: waits [`SAVE_DEBOUNCE_MS`], then persists the
    /// latest snapshot on the background executor. Re-scheduling drops (cancels)
    /// the previous timer.
    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        // Only the main window writes `ui-settings.json`: a project window's
        // copy is a boot-time snapshot, and saving it whole would clobber
        // whatever the main window changed since. What a project window
        // persists (its layout, session docks) is merged into the main
        // window's copy instead (`Shell::persist_settings`).
        if self.is_project_window() {
            return;
        }
        let dir = self.data_dir.clone();
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(SAVE_DEBOUNCE_MS))
                .await;
            // Re-stamp the appearance from the global before writing. The View
            // menu changes it through `appearance::set_mode`, which never touches
            // this shell's in-memory copy — without this, the next pane resize
            // would quietly write the boot-time appearance back over the user's
            // choice.
            // The layout is stamped here too (every workspace mutation
            // schedules a save) — once boot restored it, never before.
            let Ok(snapshot) = this.update(cx, |shell, cx| {
                shell.settings.appearance = crate::appearance::mode(cx);
                if shell.tiles.boot_landed {
                    shell.settings.workspace = Some(shell.workspace.clone());
                }
                shell.settings.clone()
            }) else {
                return;
            };
            cx.background_executor()
                .spawn(async move {
                    if let Err(err) = snapshot.save(&dir) {
                        tracing::warn!(error = %err, "failed to persist ui settings");
                    }
                })
                .await;
        }));
    }

    fn retry_engine(&mut self, cx: &mut Context<Self>) {
        AppState::bootstrap(
            self.state.clone(),
            self.data_dir.clone(),
            self.boot.clone(),
            cx,
        );
    }
}

/// Capture knobs (like `CYPHER_OPEN_ROUTE`, main window only):
/// `CYPHER_OPEN_DIALOG=rename|delete` opens that dialog for the first chat
/// once chats land; `=model` pops the combined harness/model menu once the
/// shell is Ready; `=whats-new` opens the "What's new" card on every launch;
/// `CYPHER_FORCE_GATE=signin|org|failed|setup` renders that gate regardless
/// of real auth state (display-only — for styling passes).
/// Returns the dialog knob, whether to force the setup page, and the forced
/// gate.
fn debug_knobs(main_window: bool) -> (Option<String>, bool, Option<GatePhase>) {
    let debug_dialog = cypher_env::var("OPEN_DIALOG").filter(|_| main_window);
    let force_gate = cypher_env::var("FORCE_GATE").filter(|_| main_window);
    let debug_setup = force_gate.as_deref() == Some("setup");
    let debug_gate = match force_gate.as_deref() {
        Some("signin") => Some(GatePhase::SignIn),
        Some("org") => Some(GatePhase::OrgGate),
        Some("failed") => Some(GatePhase::Failed(
            "Could not reach the cypher engine on port 27901".into(),
        )),
        _ => None,
    };
    (debug_dialog, debug_setup, debug_gate)
}

#[cfg(test)]
mod tests;
