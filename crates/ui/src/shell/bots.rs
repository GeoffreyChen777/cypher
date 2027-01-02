//! Agent bots (docs/design/agent-bots.md §13.1): the main window's Botboard
//! mode, the other half of the sidebar logo's switch. In Botboard the
//! sidebar shows the bot picker ([`picker`]) and the current bot's cards
//! ([`board`]), its shortcuts pinned under them ([`shortcuts`]); the workspace column shows the bot's conversation as one
//! card outside the tile tree, with the detail panel beside it
//! ([`column`], [`panel`]). Bot chats never open as session tabs: whatever
//! would open one switches to the Botboard instead. Also here: a bot's
//! context menu, the create/edit palette ([`dialog`]) and the delete dialog.
//! Child module of `shell` so it renders straight off `Shell`'s private state.

use super::session::SlotId;
use super::*;
use crate::prefs::WindowMode;
use crate::workspace::TabKey;
use cypher_proto::{Bot, BotScope, ProjectGrant};

mod activity;
mod board;
mod chat;
mod choice;
mod column;
mod dialog;
pub(super) mod history;
mod items;
mod kept;
pub(super) mod memory;
mod migrate;
mod needs;
mod network;
mod panel;
mod parts;
mod picker;
mod projects;
mod schedule;
mod sessions;
mod shortcuts;
mod topics;
mod work;

pub(super) use chat::BotEmptyKind;
pub(super) use column::BoardSide;
pub(super) use dialog::BotDialog;
#[cfg(test)]
pub(super) use items::panel_markdown_parse_count;
#[cfg(test)]
pub(super) use kept::KEPT_BOARD_SLOTS;
pub(super) use panel::{BotPanelPane, PanelItem};
#[cfg(test)]
pub(super) use parts::CallError;
#[cfg(test)]
pub(super) use topics::project_two_zone_sidebar;

/// Hosts older than this answer `CreateBot` with an unknown-method error, so
/// the dialog does not offer them.
const BOTS_MIN_VERSION: (u64, u64, u64) = (0, 4, 0);

#[cfg(test)]
pub(super) type DeferredBoardCall = (
    String,
    serde_json::Value,
    Box<dyn FnOnce(&mut Shell, Result<serde_json::Value, parts::CallError>, &mut Context<Shell>)>,
);

/// The Botboard's own UI state. Everything it shows comes from the main
/// state; this holds only what the board has open.
#[derive(Default)]
pub(super) struct BoardUi {
    /// The slot showing the current bot's conversation. It lives in the slot
    /// table beside the tabs' slots but its tab is never in the workspace,
    /// so the tile tree neither renders nor disposes it. Created on the
    /// first visit and kept through Projects mode.
    pub(super) slot: Option<SlotId>,
    /// Optional 2-column split: a second open topic shown in the right
    /// auxiliary slot beside [`Self::slot`] (mutually exclusive with the
    /// detail panel and chat dock).
    pub(super) beside_topic: Option<String>,
    /// Beside topic parked while a Detail Panel or Chat Dock temporarily takes
    /// the single right auxiliary slot; restored cleanly when that panel/dock
    /// closes (its live slot & draft stay alive in [`Self::kept`]).
    pub(super) beside_parked: Option<String>,
    pub(super) beside_slot: Option<SlotId>,
    /// Whether keyboard actions target [`Self::beside_slot`] while split is open.
    pub(super) beside_focused: bool,
    /// Per-workspace focused open topic chat id (local to this window; synced to
    /// `Bot.chatId` via `FocusWorkspaceTopic` when switched).
    pub(super) focused_topics: std::collections::HashMap<String, String>,
    /// Last `Bot.chatId` observed per workspace, to tell external rollovers
    /// apart from local parallel topic switches.
    last_bot_primary: std::collections::HashMap<String, String>,
    /// Non-blocking soft-cap warning returned by `OpenWorkspaceTopic` for
    /// `(bot_id, message)`.
    pub(super) soft_cap_notice: Option<(String, String)>,
    /// The slots of the workspaces shown before, hidden but alive, so
    /// switching back finds each as it was left ([`kept`]).
    pub(super) kept: kept::KeptSlots,
    /// What the detail panel shows; `None` while it is shut. Global workspace
    /// views (`PanelItem::is_global_sheet`) render in the centered Workspace
    /// sheet overlay rather than the right column.
    pub(super) panel: Option<PanelItem>,
    /// Right-column Detail Panel temporarily parked underneath a centered
    /// global Workspace sheet (restored cleanly when the sheet closes).
    pub(super) panel_under_sheet: Option<PanelItem>,
    /// What it showed as it slides shut (rendered until the tween ends).
    pub(super) panel_last: Option<PanelItem>,
    /// What it showed when it was last shut: what the header's button
    /// opens it on again.
    panel_recent: Option<PanelItem>,
    /// The panel's width tween (0 ↔ its width and gap).
    pub(super) panel_tween: Option<WidthTween>,
    /// Live loaders & hover-fade layer painted over the cached [`BotPanelPane`].
    pub(super) panel_live: crate::kit::live_layer::LiveLayer,
    /// What the right side showed last, the detail panel or the chat's
    /// dock: what the chat's side panel button opens again.
    pub(super) side: BoardSide,
    /// The sessions the panel looks into, by chat id (the asking sessions of
    /// the Needs you page, a hidden thread): for each a session context
    /// watching its transcript, and for a thread the read-only transcript
    /// drawn from it. Pruned to what the open item needs.
    peeks: std::collections::HashMap<String, items::Peek>,
    /// The slot of the session the panel shows live
    /// ([`PanelItem::Session`]): like [`Self::slot`], beside the tabs'
    /// slots and never in the tile tree. It lives while the panel shows
    /// that session (or slides shut on it).
    pub(super) session_slot: Option<SlotId>,
    /// The Needs you card the page should scroll to (its key), once.
    needs_focus: Option<String>,
    needs_scroll: gpui::ScrollHandle,
    /// The owner decided an item on the Needs you page: once nothing is
    /// left on it, the panel slides shut. Dropped when the panel shows
    /// something else or is shut.
    needs_decided: bool,
    /// The owner answered a session's question on the Needs you page: its
    /// session may ask its next stage at once (a batch's next question, the
    /// comment after a pick, the answer after "Write a different
    /// answer…"), a new item a moment after the answered one left. Since
    /// when the page has been empty after it ([`needs::FOLLOW_UP_GRACE`]).
    needs_follow_up: Option<needs::FollowUp>,
    /// The Review panel's editable draft, for the exchange it was opened on.
    review: Option<(String, Entity<TextInput>)>,
    /// Questions answered from the Needs you cards and the Asking page
    /// (request id → chat and the `RespondInput` command id, `None` until
    /// the queue call answers): their cards show that command's outcome
    /// (`command_outcome::answer_outcome`).
    answered: std::collections::HashMap<String, needs::SentAnswer>,
    /// The question cards of the Needs you page by asking chat: the page
    /// a batch is on, what is picked and the typed answer's field, for the
    /// request each was made for (`needs::CardQuestion`).
    questions: std::collections::HashMap<String, needs::CardQuestion>,
    /// The blocked-goal cards of the Needs you page by chat: the answer or
    /// objective being typed and what came of the last action
    /// (`needs::CardGoal`).
    goals: std::collections::HashMap<String, needs::CardGoal>,
    /// The permission cards of the Needs you page whose fold is open, by
    /// request id.
    permission_folds: std::collections::HashSet<String>,
    /// Per-chat "What I was handed" disclosure state for empty New Topic
    /// canvases, keyed by `chat_id` so switching between empty topics never
    /// leaks expanded state or digest text across chats.
    pub(super) new_topic_digest_open: std::collections::HashSet<String>,
    pub(super) new_topic_digests: std::collections::HashMap<String, crate::transcript::TopicDigest>,
    /// What the cards answered, for tests (no engine takes it there).
    #[cfg(test)]
    sent_answers: Vec<(String, String, Vec<cypher_proto::UserInputAnswer>)>,
    /// What the goal cards sent, for tests: (chat, `SetChatGoal` params).
    #[cfg(test)]
    sent_goal_actions: Vec<(String, serde_json::Value)>,
    /// The work item whose Stop is armed (a second click stops it), and the
    /// task that disarms it.
    stop_armed: Option<String>,
    /// The plan level picker whose menu is open (its element id: the work
    /// page's header, or a plan's card on the Needs you page).
    level_menu: crate::kit::popover::Popup<String>,
    stop_disarm: Option<Task<()>>,
    /// The Activity panel's kind filter; `None` shows everything.
    activity_filter: Option<cypher_proto::ActivityGroup>,
    /// The bot switcher's open list: its filter and keyboard cursor.
    switcher: Option<picker::Switcher>,
    /// The one floating plate under the focused card (the project
    /// sidebar's [`super::spaces::CardPlate`]): the card whose item the
    /// panel shows, else Status. The previous card and the 0→1 glide.
    plate: super::spaces::CardPlate,
    focused_card: Option<&'static str>,
    /// Cards folded to their header, by card key; like the project cards'
    /// collapse, local to this window and never saved.
    collapsed: std::collections::HashSet<&'static str>,
    /// Lists showing every row instead of their first few, by key (a card's,
    /// or `project-<space id>` for a project's sessions); local to this
    /// window like the folds.
    expanded: std::collections::HashSet<String>,
    focus_tween: Option<WidthTween>,
    /// The Schedule and Network panels' forms and drafts.
    schedule: schedule::ScheduleUi,
    network: network::NetworkUi,
    /// The shortcuts under the cards: their clicks and menu.
    shortcuts: shortcuts::ShortcutsUi,
    /// A delete or revoke waiting on the owner's yes.
    confirm: Option<parts::Confirm>,
    /// A form's buttons, pinned under the panel's scrolling body; set by
    /// the panel item while it renders and taken by the card.
    panel_footer: Option<AnyElement>,
    /// An item's own buttons, in the panel header before the close button;
    /// set and taken like `panel_footer`.
    panel_actions: Option<AnyElement>,
    /// The item's own tile left of its title (a work item's status, with
    /// details on hover), in place of the glyph; set and taken likewise.
    panel_mark: Option<AnyElement>,
    /// A quiet note after the item's title (a project's device), set and
    /// taken likewise.
    panel_title_note: Option<AnyElement>,
    /// An item's own header in place of the panel's (a work item's bar of
    /// controls over its title); set and taken likewise.
    panel_header: Option<AnyElement>,
    /// An empty item's message, centred in the card under the header in
    /// place of its body; set and taken likewise.
    panel_empty: Option<AnyElement>,
    /// Work steps the owner opened or closed in the work panel, by (work
    /// id, step index); the rest follow their state. Local to this window
    /// like the cards' folds.
    work_open: std::collections::HashMap<(String, usize), bool>,
    /// The full text of the plan the work page shows, when its row was cut
    /// to previews (docs/design/plan-body.md §5): the watch on its
    /// workspace chat's `planBodies` entry. Dropped when the panel shows
    /// another item.
    plan_body: Option<work::PlanBodyWatch>,
    /// Live steer input bar state at the foot of the Work Detail panel while
    /// a running `BotWork` item is open (docs/design/work-v2.md §7). Dropped
    /// when the panel switches away or closes.
    work_steer: Option<work::WorkSteerUi>,
    /// The Copy button just pressed (its key), and the task that turns its
    /// check back into Copy.
    copied: Option<String>,
    copied_reset: Option<Task<()>>,
    /// The workspace chat's topics: the History panel and a jump waiting for
    /// an earlier topic to load ([`topics`]).
    topics: topics::TopicsUi,
    /// Non-fatal warnings returned by the most recent `MigrateBot` call:
    /// `(bot_id, warnings)` shown as a dismissible strip under the workspace
    /// chat header.
    pub(super) migration_warnings: Option<(String, Vec<String>)>,
    /// Tests: the engine calls the board made (method, params), in order.
    #[cfg(test)]
    pub(super) calls: Vec<(String, serde_json::Value)>,
    /// Tests: optional queued mock replies for [`Shell::board_call`] when no
    /// live engine is attached.
    #[cfg(test)]
    pub(super) call_replies: std::collections::VecDeque<Result<serde_json::Value, String>>,
    /// Tests: when true, [`Shell::board_call`] holds calls in `deferred_calls`
    /// instead of resolving synchronously so tests can inspect in-flight state.
    #[cfg(test)]
    pub(super) defer_board_calls: bool,
    /// Tests: in-flight [`Shell::board_call`] continuations held while
    /// `defer_board_calls` is enabled.
    #[cfg(test)]
    pub(super) deferred_calls: std::collections::VecDeque<DeferredBoardCall>,
}

impl BoardUi {
    /// Whether `sid` is one of the Botboard's slots (shown or kept), which
    /// the tabs' bookkeeping leaves alone.
    pub(super) fn holds(&self, sid: SlotId) -> bool {
        self.slot == Some(sid)
            || self.beside_slot == Some(sid)
            || self.session_slot == Some(sid)
            || self.kept.holds(sid)
    }
}

/// One item on a bot's **Needs you** card: an open topic waiting on an
/// answer, or a record that waits on the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Need {
    /// The workspace's primary topic (`Bot.chatId`) asking directly.
    Chat,
    /// Another open parallel topic (`chat_id != Bot.chatId`) asking directly.
    TopicChat(String),
    Record(cypher_proto::NeedsYou),
    /// A receive-only device waits for the owner to allow it the key
    /// (docs/design/e2e-chats.md §3.5, the design's `DeviceKey`): account
    /// state, not a workspace's, so every workspace's card lists it.
    DeviceKey(String),
}

/// Whether `chat_id` is an open topic of `bot_id` (either `bot.chat_id` or a
/// whole-doc `Open` `BotSegment` belonging to `bot_id`).
pub(super) fn is_open_workspace_topic(
    state: &crate::state::AppState,
    bot_id: &str,
    chat_id: &str,
) -> bool {
    let Some(bot) = state.bots.iter().find(|b| b.id == bot_id) else {
        return false;
    };
    bot.chat_id == chat_id
        || cypher_proto::all_open_topics(&state.bot_records.segments, bot_id)
            .into_iter()
            .any(|seg| seg.chat_id == chat_id)
}

/// When a focused or split parallel topic rolled over in-place (e.g. `Size`
/// continuation), follow its closed segment's `next` chain to the live open
/// successor so the user stays on the continuing topic.
fn rolled_over_open_successor(
    state: &crate::state::AppState,
    bot_id: &str,
    chat_id: &str,
) -> Option<String> {
    let mut cur = chat_id;
    for _ in 0..8 {
        let next = state
            .bot_records
            .segments
            .iter()
            .find(|s| s.bot_id == bot_id && !s.is_range() && s.chat_id == cur)
            .and_then(|s| s.next.as_deref())?;
        if is_open_workspace_topic(state, bot_id, next) {
            return Some(next.to_string());
        }
        cur = next;
    }
    None
}

/// Whether `chat_id` waits on an answer: its own question or one in a
/// subagent's child chat under it, however old its row
/// ([`crate::state::AppState::plan_question_in`], docs/design/plan-asks.md).
pub(super) fn chat_asking(
    state: &crate::state::AppState,
    tree: &cypher_proto::view::ChatTree<'_>,
    chat_id: &str,
    now: chrono::DateTime<Utc>,
) -> bool {
    state.plan_question_in(tree, chat_id, now).is_some()
}

/// What needs the owner for `bot`, most pressing first: aggregated across all
/// open topics and workspace records via [`cypher_proto::aggregated_needs_you`],
/// plus account-level device key requests. The Needs you card, the picker and
/// the logo badge all read this list so resolving an item anywhere updates them
/// together.
pub(super) fn bot_needs(
    state: &crate::state::AppState,
    bot: &Bot,
    now: chrono::DateTime<Utc>,
) -> Vec<Need> {
    let tree = state.chat_tree();
    let aggregated = cypher_proto::aggregated_needs_you(
        &state.bot_records,
        &bot.id,
        Some(&bot.chat_id),
        |chat_id| chat_asking(state, &tree, chat_id, now),
    );
    aggregated
        .into_iter()
        .map(|entry| match entry.item {
            cypher_proto::AggregatedNeedsYouKind::TopicAsking { chat_id } => {
                if chat_id == bot.chat_id {
                    Need::Chat
                } else {
                    Need::TopicChat(chat_id)
                }
            }
            cypher_proto::AggregatedNeedsYouKind::Approval { approval_id } => {
                Need::Record(cypher_proto::NeedsYou::Approval(approval_id))
            }
            cypher_proto::AggregatedNeedsYouKind::Asking { chat_id, work_id } => {
                Need::Record(cypher_proto::NeedsYou::Asking { chat_id, work_id })
            }
            cypher_proto::AggregatedNeedsYouKind::Plan { work_id } => {
                Need::Record(cypher_proto::NeedsYou::Plan(work_id))
            }
            cypher_proto::AggregatedNeedsYouKind::Review { exchange_id } => {
                Need::Record(cypher_proto::NeedsYou::Review(exchange_id))
            }
        })
        .chain(
            crate::encryption::device_key_needs(
                state.encryption.as_ref(),
                &state.device_keys_put_off,
            )
            .into_iter()
            .map(|device| Need::DeviceKey(device.device_id.clone())),
        )
        .collect()
}

/// What needs the owner across every bot: the logo's count in the Sessions
/// view (which the picker sums from the same per-bot lists).
#[cfg(test)]
pub(super) fn needs_you_count(state: &crate::state::AppState, now: chrono::DateTime<Utc>) -> usize {
    state
        .bots
        .iter()
        .map(|bot| bot_needs(state, bot, now).len())
        .sum()
}

/// How long the Needs you page waits for an answered question's next stage.
#[cfg(test)]
pub(super) fn needs_follow_up_grace() -> std::time::Duration {
    needs::FOLLOW_UP_GRACE
}

/// "by Bob" for a session a bot started, from its work records.
pub(super) fn started_by_mark(state: &crate::state::AppState, chat_id: &str) -> Option<String> {
    let (work, _) = state.bot_records.started_by(chat_id)?;
    let bot = state.bots.iter().find(|b| b.id == work.bot_id)?;
    Some(format!("by {}", transcript::single_line(&bot.name)))
}

/// The bot the Botboard should show: the saved one while it exists, else
/// the oldest. `None` with no bots.
fn current_bot<'a>(bots: &'a [Bot], saved: Option<&str>) -> Option<&'a Bot> {
    saved
        .and_then(|id| bots.iter().find(|b| b.id == id))
        .or_else(|| bots.first())
}

/// Whether a device can host a bot: a Mac or Linux engine, online, and new
/// enough. The local engine always qualifies (it is running this code).
fn can_host(device: &cypher_proto::Device, local: Option<&str>, online: bool) -> bool {
    if local == Some(device.id.as_str()) {
        return true;
    }
    if device.platform.eq_ignore_ascii_case("ios")
        || device.platform.eq_ignore_ascii_case("android")
        || !online
    {
        return false;
    }
    device
        .version
        .as_deref()
        .and_then(parse_version)
        .is_some_and(|v| v >= BOTS_MIN_VERSION)
}

fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version
        .trim_start_matches('v')
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<u64>().ok());
    Some((
        parts.next()??,
        parts.next()??,
        parts.next().flatten().unwrap_or(0),
    ))
}

impl Shell {
    fn bot_row(&self, bot_id: &str, cx: &App) -> Option<Bot> {
        self.state
            .read(cx)
            .bots
            .iter()
            .find(|b| b.id == bot_id)
            .cloned()
    }

    pub(super) fn close_bot_menu(&mut self, cx: &mut Context<Self>) {
        if self.menus.bot.begin_close() {
            popover::reap_popup(cx, |shell: &mut Self| &mut shell.menus.bot);
            cx.notify();
        }
    }

    pub(super) fn open_bot_toolbar_menu(&mut self, cx: &mut Context<Self>) {
        self.close_switcher(cx);
        self.menus.bot_toolbar.open(());
        cx.notify();
    }

    pub(super) fn close_bot_toolbar_menu(&mut self, cx: &mut Context<Self>) {
        if self.menus.bot_toolbar.begin_close() {
            popover::reap_popup(cx, |shell: &mut Self| &mut shell.menus.bot_toolbar);
            cx.notify();
        }
    }

    /// Whether this window shows the Botboard: the main window in Botboard
    /// mode (a project window has none).
    pub(super) fn botboard(&self) -> bool {
        !self.is_project_window() && self.settings.window_mode == WindowMode::Botboard
    }

    /// Switch the main window's mode (the sidebar logo). Each mode keeps
    /// its own state: the tab layout stays as it was through the Botboard,
    /// and the Botboard keeps its bot.
    pub(super) fn set_window_mode(&mut self, mode: WindowMode, cx: &mut Context<Self>) {
        if self.is_project_window() || self.settings.window_mode == mode {
            return;
        }
        self.settings.window_mode = mode;
        self.route = Route::Chat;
        self.close_bot_menu(cx);
        self.close_bot_toolbar_menu(cx);
        self.close_sidebar_view_menu(cx);
        self.sync_board(cx);
        self.tiles.focus_pending = true;
        self.schedule_save(cx);
        // Comment UI of the tiles that left the screen goes, main follows
        // the conversation now in front.
        self.workspace_changed(cx);
    }

    /// Show `bot_id` on the Botboard, switching to it. A project window
    /// hands it to the main window.
    pub(super) fn open_bot(&mut self, bot_id: &str, cx: &mut Context<Self>) {
        self.close_bot_menu(cx);
        self.close_bot_toolbar_menu(cx);
        if self.is_project_window() {
            let bot_id = bot_id.to_string();
            self.forward_to_main(cx, move |main, cx| main.open_bot(&bot_id, cx));
            return;
        }
        if self.settings.botboard_bot.as_deref() != Some(bot_id) {
            self.settings.botboard_bot = Some(bot_id.to_string());
            self.board.beside_topic = None;
            self.board.beside_focused = false;
            self.close_panel_now(cx);
            self.schedule_save(cx);
        }
        if self.botboard() {
            self.sync_board(cx);
            self.tiles.focus_pending = true;
            cx.notify();
        } else {
            self.set_window_mode(WindowMode::Botboard, cx);
        }
    }

    /// The bot whose conversation `chat_id` is, by the chat's own marker
    /// (the bot row may not have landed yet).
    pub(super) fn bot_of_chat(&self, chat_id: &str, cx: &App) -> Option<String> {
        self.state
            .read(cx)
            .chats
            .iter()
            .find(|c| c.id == chat_id)
            .and_then(|c| c.bot.as_ref())
            .map(|marker| marker.bot_id.clone())
    }

    /// The Botboard's primary conversation: the board slot's chat.
    pub(super) fn board_chat(&self) -> Option<&str> {
        self.board
            .slot
            .and_then(|sid| self.tiles.slots.get(&sid))
            .and_then(|slot| slot.tab.chat_id())
    }

    /// The Botboard's optional split-column conversation, when open.
    pub(super) fn board_beside_chat(&self) -> Option<&str> {
        self.board
            .beside_slot
            .and_then(|sid| self.tiles.slots.get(&sid))
            .and_then(|slot| slot.tab.chat_id())
    }

    /// Whether `chat_id` is currently optimistically archived locally (in
    /// flight or awaiting `bot_records.segments` convergence).
    pub(super) fn is_topic_archiving(&self, chat_id: &str) -> bool {
        self.board.topics.archiving.contains_key(chat_id)
    }

    /// Whether `bot_id` is currently waiting on a replacement topic after
    /// optimistically archiving its last open topic.
    pub(super) fn is_archiving_last_topic(&self, bot_id: &str) -> bool {
        self.board
            .topics
            .archiving
            .values()
            .any(|entry| entry.bot_id == bot_id && entry.was_last_open)
    }

    /// The focused open topic chat id for `bot_id`: this window's focused
    /// open topic if still open (or awaited) and not optimistically archived,
    /// else `bot.chat_id` (or the best remaining non-archiving open topic).
    pub(super) fn focused_topic_chat(&self, bot_id: &str, cx: &App) -> Option<String> {
        let state = self.state.read(cx);
        let bot = state.bots.iter().find(|b| b.id == bot_id)?;
        if let Some(focused) = self.board.focused_topics.get(bot_id)
            && !self.is_topic_archiving(focused)
            && (is_open_workspace_topic(state, bot_id, focused) || self.chat_expected(focused))
        {
            return Some(focused.clone());
        }
        if !self.is_topic_archiving(&bot.chat_id) {
            return Some(bot.chat_id.clone());
        }
        let excluded: std::collections::HashSet<&str> = self
            .board
            .topics
            .archiving
            .keys()
            .map(String::as_str)
            .collect();
        let remaining = topics::remaining_open_topics(state, bot_id, &excluded);
        topics::pick_next_open_topic(state, &remaining)
    }

    /// Keep the Botboard on a bot that exists and its slot on that bot's
    /// focused open topic (plus optional 2-column split topic). A deleted
    /// current bot hands over to the oldest one (or the empty state); nothing
    /// moves before the first bots frame, nor while a just-created bot's row
    /// is still on its way. When switching between open topics, the outgoing
    /// slot stays alive in [`kept`] preserving its draft and scroll; only a
    /// topic rollover (old topic closed) hands the draft over to the new one.
    /// Runs on every main-state change.
    pub(super) fn sync_board(&mut self, cx: &mut Context<Self>) {
        if self.is_project_window() {
            return;
        }
        // Auto-prune completed optimistic archive entries once synced segments
        // (and legacy `bot.chat_id`) reflect that the topic is no longer open.
        if !self.board.topics.archiving.is_empty() {
            let state = self.state.read(cx);
            self.board.topics.archiving.retain(|chat_id, entry| {
                if entry.in_flight {
                    return true;
                }
                let seg_still_open =
                    cypher_proto::all_open_topics(&state.bot_records.segments, &entry.bot_id)
                        .into_iter()
                        .any(|s| s.chat_id == *chat_id);
                let legacy_still_primary = state
                    .bot_records
                    .segments
                    .iter()
                    .all(|s| s.bot_id != entry.bot_id || s.is_range())
                    && state
                        .bots
                        .iter()
                        .any(|b| b.id == entry.bot_id && b.chat_id == *chat_id);
                seg_still_open || legacy_still_primary
            });
        }
        self.prune_kept_board_slots(cx);
        // The slot of a bot or topic created moments ago, whose rows may trail.
        let pending = self
            .board_chat()
            .filter(|chat_id| self.chat_expected(chat_id) && !self.is_topic_archiving(chat_id))
            .map(str::to_string);
        let (current, bot_primary, wanted, listed) = {
            let state = self.state.read(cx);
            let saved = self.settings.botboard_bot.as_deref();
            let saved_live = saved.is_some_and(|id| state.bots.iter().any(|b| b.id == id));
            if !saved_live && (pending.is_some() || !state.bots_synced) {
                return;
            }
            let bot = current_bot(&state.bots, saved);
            let current = bot.map(|b| b.id.clone());
            let bot_primary = bot.map(|b| b.chat_id.clone());
            let wanted = bot.and_then(|b| {
                let last_primary = self.board.last_bot_primary.get(&b.id).map(String::as_str);
                let primary_moved = last_primary.is_some_and(|prev| prev != b.chat_id);
                let focused = self.board.focused_topics.get(&b.id);
                let primary_archiving = self.is_topic_archiving(&b.chat_id);
                if primary_moved
                    && !primary_archiving
                    && focused.is_none_or(|f| {
                        Some(f.as_str()) == last_primary
                            || self.is_topic_archiving(f)
                            || !is_open_workspace_topic(state, &b.id, f)
                    })
                {
                    Some(b.chat_id.clone())
                } else if let Some(focused) = focused
                    && !self.is_topic_archiving(focused)
                    && (is_open_workspace_topic(state, &b.id, focused)
                        || self.chat_expected(focused))
                {
                    Some(focused.clone())
                } else if let Some(next) = focused
                    .and_then(|f| rolled_over_open_successor(state, &b.id, f))
                    .filter(|next| !self.is_topic_archiving(next))
                {
                    Some(next)
                } else if !primary_archiving {
                    Some(b.chat_id.clone())
                } else {
                    let excluded: std::collections::HashSet<&str> = self
                        .board
                        .topics
                        .archiving
                        .keys()
                        .map(String::as_str)
                        .collect();
                    let remaining = topics::remaining_open_topics(state, &b.id, &excluded);
                    topics::pick_next_open_topic(state, &remaining)
                }
            });
            // A bot or topic row can land before its chat row; the slot waits for it
            // unless we explicitly expected the just-created chat.
            let listed = wanted.as_ref().is_some_and(|id| {
                state.chats.iter().any(|c| c.id == *id) || self.chat_expected(id)
            });
            (current, bot_primary, wanted, listed)
        };
        if let (Some(bot_id), Some(primary)) = (&current, &bot_primary) {
            self.board
                .last_bot_primary
                .insert(bot_id.clone(), primary.clone());
        }
        if let (Some(bot_id), Some(chat_id)) = (&current, &wanted) {
            self.board
                .focused_topics
                .insert(bot_id.clone(), chat_id.clone());
        }
        if current != self.settings.botboard_bot {
            self.settings.botboard_bot = current.clone();
            self.board.beside_topic = None;
            self.board.beside_parked = None;
            self.board.beside_focused = false;
            self.close_panel_now(cx);
            self.schedule_save(cx);
        }
        if pending.is_some() && pending == wanted {
            self.sync_beside_slot(current.as_deref(), wanted.as_deref(), cx);
            return;
        }
        let chat = wanted.filter(|_| listed);
        let bound = self.board.slot.and_then(|sid| {
            let slot = self.tiles.slots.get(&sid)?;
            let selected = slot.state.read(cx).selected_chat.clone();
            Some((slot.tab.chat_id().map(str::to_string), selected))
        });
        let settled = match &bound {
            Some((tab, selected)) => *tab == chat && *selected == chat,
            None => chat.is_none() || !self.botboard(),
        };
        if !settled {
            // A rollover (the old topic CLOSED and Bot.chatId moved to a fresh
            // topic) hands over unsent draft, staged files and terminal
            // (docs/design/workspace-segments.md §8.2). Switching between TWO
            // OPEN topics keeps each topic's own draft and scroll alive in
            // `kept` instead.
            let handover = {
                let state = self.state.read(cx);
                let bound_chat = bound.as_ref().and_then(|(tab, _)| tab.clone());
                let bound_bot = bound_chat.as_deref().and_then(|chat_id| {
                    state
                        .chats
                        .iter()
                        .find(|c| c.id == chat_id)
                        .and_then(|c| c.bot.as_ref())
                        .map(|marker| marker.bot_id.clone())
                });
                let old_still_open = bound_chat
                    .as_deref()
                    .zip(bound_bot.as_deref())
                    .is_some_and(|(cid, bid)| is_open_workspace_topic(state, bid, cid));
                let target_kept = chat
                    .as_deref()
                    .is_some_and(|cid| self.board.kept.has_chat(cid));
                if old_still_open || target_kept {
                    None
                } else {
                    topics::rollover(
                        bound_chat.as_deref().map(|c| (c, bound_bot.as_deref())),
                        chat.as_deref().zip(self.settings.botboard_bot.as_deref()),
                    )
                }
            };
            let reading = handover.is_some()
                && self
                    .board
                    .slot
                    .and_then(|sid| self.tiles.slots.get(&sid))
                    .is_some_and(|slot| !slot.transcript.read(cx).is_pinned());
            // Carry the terminal across a same-host topic rollover, but close it
            // when the workspace moved to another host device.
            let keep_terminal = handover.as_ref().is_some_and(|(from, to)| {
                let state = self.state.read(cx);
                let from_dev = state
                    .chats
                    .iter()
                    .find(|c| c.id == *from)
                    .map(|c| c.device_id.as_str());
                let to_dev = state
                    .chats
                    .iter()
                    .find(|c| c.id == *to)
                    .map(|c| c.device_id.as_str());
                from_dev.zip(to_dev).is_none_or(|(a, b)| a == b)
            });
            // If the wanted chat currently lives in the beside split slot, pull
            // it out first so we never duplicate a slot for the same chat.
            let recycled_beside = if let Some(target) = chat.as_deref()
                && self.board_beside_chat() == Some(target)
            {
                self.board.beside_slot.take()
            } else {
                None
            };
            if let Some(sid) = self.board.slot.take() {
                self.stash_board_slot(sid, cx);
            }
            if let Some((from, to)) = &handover {
                self.hand_over_topic(from, to, reading, keep_terminal, cx);
            }
            if let Some(sid) = recycled_beside.filter(|_| self.botboard()) {
                self.board.slot = Some(sid);
                self.tiles.focus_pending = true;
            } else if let Some(chat_id) = chat.as_ref().filter(|_| self.botboard()) {
                self.show_board_slot(chat_id.clone(), cx);
            }
        }
        self.sync_beside_slot(current.as_deref(), chat.as_deref(), cx);
        self.sync_follow(cx);
        cx.notify();
    }

    /// Whether a right-column Detail Panel (i.e. NOT a centered global
    /// Workspace sheet) is currently open.
    pub(super) fn right_column_panel(&self) -> Option<&PanelItem> {
        match self.board.panel.as_ref() {
            Some(item) if !item.is_global_sheet() => Some(item),
            Some(_) => self.board.panel_under_sheet.as_ref(),
            None => None,
        }
    }

    /// Whether `sid` is one of the two side-by-side Topic cards in 2-Topic
    /// split mode (in which case its own Chat Dock expands inside its card via
    /// takeover without disturbing the sibling Topic).
    pub(super) fn is_split_board_slot(&self, sid: SlotId) -> bool {
        self.board.beside_topic.is_some()
            && self.right_column_panel().is_none()
            && (self.board.slot == Some(sid) || self.board.beside_slot == Some(sid))
    }

    /// Park any active beside topic when a right-column Detail Panel takes the
    /// single right auxiliary slot, stashing its live slot into `kept` so its
    /// draft, scroll offset, and dock state stay intact. Returns whether a
    /// beside topic was visibly open and just parked.
    pub(super) fn park_beside_topic(&mut self, cx: &mut Context<Self>) -> bool {
        let had_beside = self.board.beside_topic.is_some() || self.board.beside_slot.is_some();
        if let Some(chat_id) = self.board.beside_topic.take() {
            self.board.beside_parked = Some(chat_id);
        }
        self.board.beside_focused = false;
        if let Some(sid) = self.board.beside_slot.take() {
            self.stash_board_slot(sid, cx);
        }
        had_beside
    }

    /// Restore a previously parked beside topic when a right-column Detail
    /// Panel releases the right auxiliary slot. Returns whether a beside topic
    /// is now visibly open in the right slot.
    pub(super) fn restore_parked_beside(&mut self, cx: &mut Context<Self>) -> bool {
        if self.right_column_panel().is_some() {
            return false;
        }
        let Some(parked) = self.board.beside_parked.take() else {
            return false;
        };
        self.board.beside_topic = Some(parked);
        self.board.beside_focused = false;
        let bot_id = self.settings.botboard_bot.clone();
        let primary = self.board_chat().map(str::to_string);
        self.sync_beside_slot(bot_id.as_deref(), primary.as_deref(), cx);
        self.sync_follow(cx);
        if self.board.beside_topic.is_some() {
            self.board.panel_last = None;
            self.board.panel_tween = None;
            true
        } else {
            false
        }
    }

    /// Keep the optional 2-column split slot in step with `board.beside_topic`.
    fn sync_beside_slot(
        &mut self,
        bot_id: Option<&str>,
        primary_chat: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        // Keep a parked beside topic healthy across rollovers or remote
        // archives while a right-column Detail Panel owns the right slot.
        if let (Some(bot_id), Some(parked)) = (bot_id, self.board.beside_parked.clone()) {
            let state = self.state.read(cx);
            if self.is_topic_archiving(&parked) {
                self.board.beside_parked = None;
            } else if is_open_workspace_topic(state, bot_id, &parked) {
                // Still open.
            } else if let Some(next) = rolled_over_open_successor(state, bot_id, &parked)
                .filter(|next| !self.is_topic_archiving(next))
            {
                self.board.beside_parked = Some(next);
            } else if !self.chat_expected(&parked) {
                self.board.beside_parked = None;
            }
        }
        // Single right auxiliary slot: never keep a beside slot live alongside
        // an open right-column Detail Panel (global centered sheets and
        // per-Topic in-card Docks do NOT disturb the 2-Topic split).
        if self.right_column_panel().is_some() {
            self.park_beside_topic(cx);
            return;
        }
        let valid_beside = if self.botboard() {
            bot_id.and_then(|bot_id| {
                let beside = self.board.beside_topic.as_deref()?;
                if self.is_topic_archiving(beside) {
                    return None;
                }
                let state = self.state.read(cx);
                let resolved = if is_open_workspace_topic(state, bot_id, beside) {
                    beside.to_string()
                } else {
                    rolled_over_open_successor(state, bot_id, beside)
                        .filter(|next| !self.is_topic_archiving(next))?
                };
                if Some(resolved.as_str()) == primary_chat {
                    return None;
                }
                let live =
                    state.chats.iter().any(|c| c.id == resolved) || self.chat_expected(&resolved);
                live.then_some(resolved)
            })
        } else {
            None
        };
        if let Some(ref resolved) = valid_beside
            && self.board.beside_topic.as_deref() != Some(resolved.as_str())
        {
            self.board.beside_topic = Some(resolved.clone());
        }
        if valid_beside.is_none() {
            if self.board.beside_topic.is_some() && !self.botboard() {
                // Keep preference across Projects mode toggle; only hide slot.
            } else {
                self.board.beside_topic = None;
                self.board.beside_focused = false;
            }
        }
        let bound = self.board_beside_chat().map(str::to_string);
        if bound == valid_beside {
            return;
        }
        if let Some(sid) = self.board.beside_slot.take() {
            self.stash_board_slot(sid, cx);
        }
        if let Some(chat_id) = valid_beside {
            let kept = self
                .board
                .kept
                .take(&chat_id)
                .filter(|(sid, _)| self.tiles.slots.contains_key(sid));
            let sid = match kept {
                Some((sid, _)) => sid,
                None => {
                    let sid = self.create_slot(TabKey::Session(chat_id), cx);
                    if let Some(slot) = self.tiles.slots.get_mut(&sid) {
                        slot.dock.open = false;
                    }
                    sid
                }
            };
            self.board.beside_slot = Some(sid);
        }
    }

    /// The board's slot leaves the screen: kept hidden while its workspace
    /// and open topic chat live and its context still shows that chat (the
    /// oldest kept one past the cap goes), else disposed.
    fn stash_board_slot(&mut self, sid: SlotId, cx: &mut Context<Self>) {
        let keep = self.tiles.slots.get(&sid).and_then(|slot| {
            let chat = slot.tab.chat_id()?;
            let state = self.state.read(cx);
            let live = state
                .bots
                .iter()
                .any(|b| is_open_workspace_topic(state, &b.id, chat))
                && state.chats.iter().any(|c| c.id == chat);
            let shows = slot.state.read(cx).selected_chat.as_deref() == Some(chat);
            (live && shows).then(|| chat.to_string())
        });
        let Some(chat_id) = keep else {
            return self.dispose_slot(sid, cx);
        };
        self.remember_slot_surfaces(sid, cx);
        self.hide_slot(sid, cx);
        for gone in self.board.kept.keep(&chat_id, sid, self.board.side) {
            self.dispose_slot(gone, cx);
        }
    }

    /// Show `chat_id` on the board: its kept slot as it was left (and what
    /// its right side showed last), else a new one (its saved docks come
    /// back from prefs). The right side shows one thing: a dock that comes
    /// back open shuts the detail panel.
    fn show_board_slot(&mut self, chat_id: String, cx: &mut Context<Self>) {
        let kept = self
            .board
            .kept
            .take(&chat_id)
            .filter(|(sid, _)| self.tiles.slots.contains_key(sid));
        let sid = match kept {
            Some((sid, side)) => {
                self.board.side = side;
                sid
            }
            None => self.create_slot(TabKey::Session(chat_id), cx),
        };
        self.board.slot = Some(sid);
        if self
            .tiles
            .slots
            .get(&sid)
            .is_some_and(|slot| slot.dock.open)
        {
            self.board.side = BoardSide::Dock;
            if self
                .board
                .panel
                .as_ref()
                .is_some_and(|p| !p.is_global_sheet())
            {
                self.close_panel_now(cx);
            } else if self.board.panel_under_sheet.is_some() {
                self.board.panel_under_sheet = None;
            }
        }
        self.tiles.focus_pending = true;
    }

    /// Let go of kept slots whose workspace or open topic chat is gone
    /// (deleted or archived while hidden). Nothing goes before the first bots
    /// frame.
    fn prune_kept_board_slots(&mut self, cx: &mut Context<Self>) {
        let gone = {
            let state = self.state.read(cx);
            if !state.bots_synced {
                return;
            }
            self.board.kept.retain(|chat| {
                state
                    .bots
                    .iter()
                    .any(|b| is_open_workspace_topic(state, &b.id, chat))
                    && state.chats.iter().any(|c| c.id == chat)
            })
        };
        for sid in gone {
            self.dispose_slot(sid, cx);
        }
    }

    /// A bot palette that just created `bot`: show it on the Botboard (its
    /// row may trail the reply; the slot holds on to its chat meanwhile).
    pub(super) fn show_new_bot(&mut self, bot: Bot, cx: &mut Context<Self>) {
        self.expect_chat(&bot.chat_id);
        self.settings.botboard_bot = Some(bot.id.clone());
        self.close_panel_now(cx);
        if let Some(sid) = self.board.slot.take() {
            self.stash_board_slot(sid, cx);
        }
        self.show_board_slot(bot.chat_id, cx);
        if self.botboard() {
            self.schedule_save(cx);
            self.workspace_changed(cx);
        } else {
            self.set_window_mode(WindowMode::Botboard, cx);
        }
    }

    /// A waiting plan's Edit: cancel the proposal and start a reply asking
    /// for the change in the workspace's chat, so its agent proposes a
    /// revised plan.
    pub(super) fn edit_bot_plan(&mut self, work_id: &str, title: &str, cx: &mut Context<Self>) {
        self.mutate(
            serde_json::json!({ "op": "resolveBotPlan", "workId": work_id, "approve": false }),
            cx,
        );
        self.close_panel(cx);
        let Some(slot) = self.board.slot.and_then(|sid| self.tiles.slots.get(&sid)) else {
            return;
        };
        let (composer, chat_id) = (slot.composer.clone(), slot.tab.chat_id().map(str::to_owned));
        if let Some(chat_id) = chat_id {
            let text = format!(
                "Change the plan \u{201C}{}\u{201D}: ",
                transcript::single_line(title)
            );
            composer.update(cx, |composer, cx| composer.seed_draft(&chat_id, text, cx));
        }
        self.tiles.focus_pending = true;
        cx.notify();
    }

    fn confirm_delete_bot(&mut self, bot_id: String, cx: &mut Context<Self>) {
        self.dialogs.delete_bot = None;
        self.mutate(
            serde_json::json!({ "op": "deleteBot", "botId": bot_id }),
            cx,
        );
        cx.notify();
    }

    /// The bot menus and dialogs, in paint order.
    pub(super) fn render_bot_overlays(
        &mut self,
        viewport: gpui::Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = Theme::of(cx).clone();
        [
            self.render_bot_menu(&theme, cx),
            self.render_workspace_sheet(viewport, &theme, window, cx),
            self.render_bot_dialog(viewport, &theme, window, cx),
            self.render_delete_bot_dialog(viewport, &theme, cx),
            self.render_board_confirm(viewport, &theme, cx),
            self.render_shortcut_menu(&theme, cx),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// A bot tile's context menu: open, edit, delete.
    fn render_bot_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (bot_id, position) = self.menus.bot.get().cloned()?;
        let closing = self.menus.bot.closing_since();
        let (open_id, edit_id, delete_id) = (bot_id.clone(), bot_id.clone(), bot_id.clone());
        // Encrypting a workspace is asked on its own chat's row: its host
        // converts the chat, its topics and records as one (§9.4).
        let encryption = {
            let state = self.state.read(cx);
            state
                .bots
                .iter()
                .find(|b| b.id == bot_id)
                .and_then(|b| state.chats.iter().find(|c| c.id == b.chat_id))
                .and_then(|chat| {
                    crate::encryption::menu_action(
                        chat,
                        state.encryption.as_ref(),
                        state.local_device_id.as_deref(),
                    )
                    .map(|action| (action, chat.id.clone()))
                })
        };
        let menu = popover::popover_card(theme)
            .w(px(170.0))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_bot_menu(cx)))
            .flex()
            .flex_col()
            .child(
                popover::menu_row(theme, false, format!("bot-menu-open-{bot_id}"))
                    .id("bot-menu-open")
                    .on_click(cx.listener(move |this, _, _, cx| this.open_bot(&open_id, cx)))
                    .child(
                        icon(icons::CHAT_ROUND_LINE)
                            .size(px(16.0))
                            .text_color(theme.text_muted),
                    )
                    .child(SharedString::from("Open")),
            )
            .child(
                popover::menu_row(theme, false, format!("bot-menu-edit-{bot_id}"))
                    .id("bot-menu-edit")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_bot_menu(cx);
                        this.open_bot_dialog(Some(edit_id.clone()), cx);
                    }))
                    .child(icon(icons::PEN).size(px(16.0)).text_color(theme.text_muted))
                    .child(SharedString::from("Settings…")),
            )
            .when_some(encryption, |menu, (action, chat_id)| {
                menu.child(self.encrypt_menu_row(
                    "bot-menu-encrypt",
                    crate::encryption::EncryptTarget::Workspace,
                    action,
                    chat_id,
                    theme,
                    cx,
                ))
            })
            .child(popover::menu_separator())
            .child(
                popover::menu_row(theme, false, format!("bot-menu-delete-{bot_id}"))
                    .id("bot-menu-delete")
                    .text_color(theme.danger)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_bot_menu(cx);
                        this.dialogs.delete_bot = Some(delete_id.clone());
                        cx.notify();
                    }))
                    .child(
                        icon(icons::TRASH_BIN_MINIMALISTIC)
                            .size(px(16.0))
                            .text_color(theme.danger),
                    )
                    .child(SharedString::from("Delete…")),
            )
            .into_any_element();
        Some(popover::menu_at(
            "bot-context-menu",
            position,
            menu,
            closing,
        ))
    }

    fn render_delete_bot_dialog(
        &self,
        viewport: gpui::Size<Pixels>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let bot_id = self.dialogs.delete_bot.clone()?;
        let name = self
            .bot_row(&bot_id, cx)
            .map(|b| b.name)
            .unwrap_or_else(|| "This workspace".into());
        let card = popover::dialog_card(theme)
            .child(popover::dialog_title(theme, "Delete workspace?"))
            .child(div().mt(px(6.0)).child(popover::dialog_body(
                theme,
                format!(
                    "\u{201C}{name}\u{201D} and its conversation will be permanently deleted. \
                     Your sessions are not affected."
                ),
            )))
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        popover::btn_ghost(theme, "Cancel", "delete-bot-cancel")
                            .id("delete-bot-cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dialogs.delete_bot = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        popover::btn_danger(theme, "Delete")
                            .id("delete-bot-confirm")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm_delete_bot(bot_id.clone(), cx)
                            })),
                    ),
            )
            .into_any_element();
        Some(popover::modal("delete-bot-dialog", viewport, card))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, platform: &str, version: Option<&str>) -> cypher_proto::Device {
        cypher_proto::Device {
            id: id.into(),
            name: id.into(),
            platform: platform.into(),
            last_seen_at: None,
            created_at: None,
            version: version.map(Into::into),
        }
    }

    #[test]
    fn hosts_are_desktop_engines_new_enough_and_online() {
        let local = Some("mac");
        assert!(can_host(&device("mac", "macos", None), local, false));
        assert!(can_host(
            &device("vps", "linux", Some("0.4.0")),
            local,
            true
        ));
        assert!(can_host(
            &device("vps", "linux", Some("0.4.1")),
            local,
            true
        ));
        assert!(!can_host(
            &device("vps", "linux", Some("0.3.70")),
            local,
            true
        ));
        assert!(!can_host(&device("vps", "linux", None), local, true));
        assert!(!can_host(
            &device("vps", "linux", Some("0.4.0")),
            local,
            false
        ));
        assert!(!can_host(
            &device("phone", "ios", Some("9.9.9")),
            local,
            true
        ));
    }

    #[test]
    fn versions_parse_loosely() {
        assert_eq!(parse_version("0.3.53"), Some((0, 3, 53)));
        assert_eq!(parse_version("v1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("0.3.53-dev+abc"), Some((0, 3, 53)));
        assert_eq!(parse_version("dev"), None);
    }
}
