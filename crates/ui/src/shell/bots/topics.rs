//! A workspace chat in topics on the Botboard
//! (docs/design/workspace-segments.md §8): the glue around the transcript's
//! topic lead ([`crate::transcript::TopicLead`]).
//!
//! - **Earlier topics** are folded cards above the current topic; a card's
//!   **Open** shows one in the detail panel, read-only, loaded only then
//!   (`WatchDocMessages` through a session context, evicted with it).
//!   A legacy range shows only its own entries. The right side is where
//!   details go on the Botboard, and a topic's doc keys everything it draws
//!   (attachments, plans, tool output) by its own chat, which a second doc
//!   spliced into the live chat's list would not.
//! - **A rollover** (`Bot.chatId` moves): the slot follows the new topic and
//!   takes the draft, staged files and terminal with it; an owner reading
//!   back in the old topic keeps reading it in the panel.
//! - **New topic** sends `/topic` from the workspace chat's composer.
//! - The divider's **What I was handed** is fetched from the host
//!   (`GetTopicDigest`) the first time it opens.

use super::board::{ROW_MARGIN, ROW_MARK_INSET, card_corner, card_glyph};
use super::items::work_mark;
use super::panel::PanelHead;
use super::*;
use cypher_proto::{
    ArchiveWorkspaceTopicReply, ArchiveWorkspaceTopicRequest, BotRoutine, BotSegment, BotWork,
    FocusWorkspaceTopicReply, FocusWorkspaceTopicRequest, OpenTopicsCap, OpenWorkspaceTopicReply,
    OpenWorkspaceTopicRequest, SpineChildKind, SpineChildStatus, TopicActivity, TopicSpineChild,
    TopicStatus, all_open_topics, card_title, open_topics, standing_routine_is_unread,
    standing_routines, topic_spine_children,
};
#[cfg(test)]
use cypher_proto::{aggregated_needs_you, open_topic_colours};

/// Ultra-subtle 4.5 px neutral dot indicating an unread Routine run (never
/// bright accent blue).
pub(super) fn quiet_unread_dot(theme: &Theme) -> gpui::Div {
    div()
        .flex_none()
        .size(px(4.5))
        .rounded_full()
        .bg(theme.text_muted.opacity(0.45))
}

/// Short label for a topic's linked worktree path (its final path component).
pub(super) fn worktree_chip_label(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|part| !part.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

/// Live activity snapshot of a topic chat for [`open_topics`] sorting.
pub(super) fn topic_activity(
    state: &crate::state::AppState,
    chat_id: &str,
    now: chrono::DateTime<Utc>,
) -> TopicActivity {
    let Some(chat) = state.chats.iter().find(|c| c.id == chat_id) else {
        return TopicActivity::default();
    };
    let indicator = state.display_status_for(chat, now);
    let last_activity_at = chat
        .last_message_at
        .or_else(|| {
            state
                .session_for(chat_id)
                .and_then(|s| s.started_at.or(Some(s.updated_at)))
        })
        .unwrap_or(chat.created_at)
        .timestamp_millis();
    TopicActivity {
        status: TopicStatus::of(indicator),
        last_activity_at,
    }
}

/// One open Topic row projected into the Upper Zone's `Topics` section, with
/// its strictly shallow 2-level child spine (`children`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::shell) struct OpenTopicRow {
    pub segment_id: String,
    pub chat_id: String,
    pub seq: u32,
    pub title: String,
    #[cfg(test)]
    pub colour_index: usize,
    pub status: TopicStatus,
    pub indicator: ChatIndicator,
    pub worktree_label: Option<String>,
    pub focused: bool,
    pub beside: bool,
    pub children: Vec<TopicSpineChild>,
}

/// Pure, deterministic projection of the Desktop Botboard's two-zone sidebar.
#[derive(Debug, Clone)]
pub(in crate::shell) struct TwoZoneProjection {
    #[cfg(test)]
    pub needs: Vec<cypher_proto::AggregatedNeedsYouItem>,
    pub open_topics: Vec<OpenTopicRow>,
    pub hidden_open_topics: Vec<OpenTopicRow>,
    pub standing_routines: Vec<BotRoutine>,
    #[cfg(test)]
    pub project_ids: Vec<String>,
    #[cfg(test)]
    pub connection_ids: Vec<String>,
}

/// Derive the two-zone sidebar structure for `bot` from `state`:
/// - Upper Zone: aggregated **Needs you** + **Topics** (up to soft cap 5,
///   with stable palette indices and shallow 2-level child spines).
/// - Lower Zone: standing global **Routines** (never duplicating topic-scoped
///   routines of open topics), **Projects**, and **Connections**.
#[cfg(test)]
pub(in crate::shell) fn project_two_zone_sidebar(
    state: &crate::state::AppState,
    bot: &Bot,
    focused_chat: &str,
    beside_chat: Option<&str>,
    now: chrono::DateTime<Utc>,
) -> TwoZoneProjection {
    project_two_zone_sidebar_with_archived(
        state,
        bot,
        focused_chat,
        beside_chat,
        &std::collections::HashSet::new(),
        now,
    )
}

/// Same as [`project_two_zone_sidebar`], excluding any topic chat ids in
/// `archived` (optimistically archived locally while waiting on RPC/sync).
pub(in crate::shell) fn project_two_zone_sidebar_with_archived(
    state: &crate::state::AppState,
    bot: &Bot,
    focused_chat: &str,
    beside_chat: Option<&str>,
    archived: &std::collections::HashSet<&str>,
    now: chrono::DateTime<Utc>,
) -> TwoZoneProjection {
    let records = &state.bot_records;
    let tree = state.chat_tree();
    let asking = |chat_id: &str| super::chat_asking(state, &tree, chat_id, now);

    let filtered_segments: Vec<BotSegment>;
    let segments_slice: &[BotSegment] = if archived.is_empty() {
        &records.segments
    } else {
        filtered_segments = records
            .segments
            .iter()
            .filter(|s| !archived.contains(s.chat_id.as_str()))
            .cloned()
            .collect();
        &filtered_segments
    };

    let all_open = all_open_topics(segments_slice, &bot.id);
    #[cfg(test)]
    let colours = open_topic_colours(&all_open);
    let primary_for_order = (!focused_chat.is_empty()).then_some(focused_chat);
    let visible = open_topics(segments_slice, &bot.id, primary_for_order, |cid| {
        Some(topic_activity(state, cid, now))
    });

    let build_row = |seg: &BotSegment| -> OpenTopicRow {
        let act = topic_activity(state, &seg.chat_id, now);
        let indicator = state
            .chats
            .iter()
            .find(|c| c.id == seg.chat_id)
            .map(|c| state.display_status_for(c, now))
            .unwrap_or(ChatIndicator::Idle);
        let title = transcript::single_line(&card_title(seg));
        OpenTopicRow {
            segment_id: seg.id.clone(),
            chat_id: seg.chat_id.clone(),
            seq: seg.seq,
            title,
            #[cfg(test)]
            colour_index: colours.get(seg.chat_id.as_str()).copied().unwrap_or(0),
            status: act.status,
            indicator,
            worktree_label: seg.worktree_path.as_deref().map(worktree_chip_label),
            focused: seg.chat_id == focused_chat,
            beside: beside_chat == Some(seg.chat_id.as_str()),
            children: topic_spine_children(&seg.chat_id, &records.work, &records.routines, asking),
        }
    };

    let mut visible_rows: Vec<OpenTopicRow> = visible.iter().map(|seg| build_row(seg)).collect();
    let visible_ids: std::collections::HashSet<&str> =
        visible.iter().map(|s| s.chat_id.as_str()).collect();
    let hidden_rows: Vec<OpenTopicRow> = all_open
        .iter()
        .filter(|seg| !visible_ids.contains(seg.chat_id.as_str()))
        .map(|seg| build_row(seg))
        .collect();

    // Legacy / freshly created workspace without segment rows yet: show its
    // primary chat as a single open topic so live Work and scoped routines stay
    // reachable on its 2-level spine (unless optimistically archived).
    let mut open_topic_ids: Vec<String> = all_open.iter().map(|s| s.chat_id.clone()).collect();
    if visible_rows.is_empty()
        && !bot.chat_id.is_empty()
        && !archived.contains(bot.chat_id.as_str())
    {
        let act = topic_activity(state, &bot.chat_id, now);
        let indicator = state
            .chats
            .iter()
            .find(|c| c.id == bot.chat_id)
            .map(|c| state.display_status_for(c, now))
            .unwrap_or(ChatIndicator::Idle);
        let title = state
            .chats
            .iter()
            .find(|c| c.id == bot.chat_id)
            .and_then(|c| c.title.as_deref())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(transcript::single_line)
            .unwrap_or_else(|| "Topic 1".to_string());
        visible_rows.push(OpenTopicRow {
            segment_id: bot.chat_id.clone(),
            chat_id: bot.chat_id.clone(),
            seq: 1,
            title,
            #[cfg(test)]
            colour_index: 0,
            status: act.status,
            indicator,
            worktree_label: None,
            focused: bot.chat_id == focused_chat,
            beside: beside_chat == Some(bot.chat_id.as_str()),
            children: topic_spine_children(&bot.chat_id, &records.work, &records.routines, asking),
        });
        open_topic_ids.push(bot.chat_id.clone());
    }

    #[cfg(test)]
    let needs = aggregated_needs_you(records, &bot.id, Some(&bot.chat_id), asking);
    let standing = standing_routines(&records.routines, &bot.id, &open_topic_ids)
        .into_iter()
        .cloned()
        .collect();
    #[cfg(test)]
    let project_ids = state
        .spaces_sorted()
        .into_iter()
        .filter(|s| bot.scope.sees_space(&s.id))
        .map(|s| s.id.clone())
        .collect();
    #[cfg(test)]
    let connection_ids = super::network::live_connections(&records.connections, &bot.id)
        .into_iter()
        .map(|c| c.id.clone())
        .collect();

    TwoZoneProjection {
        #[cfg(test)]
        needs,
        open_topics: visible_rows,
        hidden_open_topics: hidden_rows,
        standing_routines: standing,
        #[cfg(test)]
        project_ids,
        #[cfg(test)]
        connection_ids,
    }
}

/// Display title and optional linked worktree label for a topic of `bot_id`,
/// for rendering symmetric Topic card headers.
pub(super) fn topic_header_info(
    state: &crate::state::AppState,
    bot_id: &str,
    chat_id: &str,
) -> Option<(String, Option<String>)> {
    let records = &state.bot_records;
    if let Some(seg) = records
        .segments
        .iter()
        .find(|s| s.bot_id == bot_id && s.chat_id == chat_id && !s.is_range())
    {
        return Some((
            transcript::single_line(&card_title(seg)),
            seg.worktree_path.as_deref().map(worktree_chip_label),
        ));
    }
    topic_badge_for_chat(state, bot_id, chat_id).map(|title| (title, None))
}

/// Display title for an open or archived topic of `bot_id`, for showing quiet
/// source-topic context in detail headers.
pub(super) fn topic_badge_for_chat(
    state: &crate::state::AppState,
    bot_id: &str,
    chat_id: &str,
) -> Option<String> {
    let records = &state.bot_records;
    if let Some(seg) = records
        .segments
        .iter()
        .find(|s| s.bot_id == bot_id && s.chat_id == chat_id && !s.is_range())
    {
        return Some(transcript::single_line(&card_title(seg)));
    }
    state
        .bots
        .iter()
        .find(|b| b.id == bot_id && b.chat_id == chat_id)
        .map(|_| {
            state
                .chats
                .iter()
                .find(|c| c.id == chat_id)
                .and_then(|c| c.title.as_deref())
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(transcript::single_line)
                .unwrap_or_else(|| "Topic 1".to_string())
        })
}

/// Non-cancelled work deliverables attached to a topic (`work.chat_id == chat_id`),
/// delegating to Step 1's shared `cypher_proto::topic_works` projection.
pub(super) fn topic_executed_works<'a>(
    works: &'a [BotWork],
    bot_id: &str,
    chat_id: &str,
) -> Vec<&'a BotWork> {
    cypher_proto::topic_works(works, bot_id, chat_id)
}

/// Concise right-hand corner label for a `Work` child row on an Active Topic's
/// 2-level spine, using Step 1's single-task-aware helpers:
/// - `Orchestrate` running: `"2/4 · 12m"` (step progress badge + elapsed)
/// - `Delegate` running: `"12m"` (omits redundant `"0/1"` / `"1/1"`)
/// - Asking session: `"1/3 · Asking"` (`Orchestrate`) or `"Asking"` (`Delegate`)
/// - Proposed plan awaiting approval: `"3 steps"` (else relative age)
/// - Queued waiting for slot: `"Queued"`
/// - Finished unread: relative age since `finished_at()`
pub(in crate::shell) fn spine_work_corner(
    work: &BotWork,
    status: SpineChildStatus,
    now: chrono::DateTime<Utc>,
) -> Option<String> {
    let now_ms = now.timestamp_millis();
    match status {
        SpineChildStatus::Running => {
            let elapsed =
                cypher_proto::format_work_span(now_ms - work.started_at.unwrap_or(work.created_at));
            match work.progress_badge() {
                Some(badge) => Some(format!("{badge} · {elapsed}")),
                None => Some(elapsed),
            }
        }
        SpineChildStatus::AwaitingInput => {
            if work.awaiting_approval() {
                work.step_count_label()
                    .or_else(|| Some(super::items::ago(work.created_at, now)))
            } else {
                match work.progress_badge() {
                    Some(badge) => Some(format!("{badge} · Asking")),
                    None => Some("Asking".to_string()),
                }
            }
        }
        SpineChildStatus::Waiting => Some("Queued".to_string()),
        SpineChildStatus::Unread => Some(super::items::ago(work.finished_at(), now)),
        SpineChildStatus::Idle => None,
    }
}

/// Quiet tooltip for a `Work` child row on an Active Topic's spine, reusing
/// Step 1's single-task-aware `running_step_summary` / `phase_summary`.
pub(in crate::shell) fn spine_work_tooltip(work: &BotWork, now_ms: i64) -> String {
    if work.state == cypher_proto::WorkState::Running && work.stop_requested_at.is_none() {
        work.running_step_summary()
    } else {
        work.phase_summary(now_ms)
    }
}

/// The workspace settings' "Auto-archive idle topics" choices (`Bot.topics`),
/// in minutes; 0 (Off) is the default so parallel topics stay open until
/// archived by hand.
pub(super) const IDLE_CHOICES: [(u32, &str); 4] = [
    (0, "Off"),
    (4_320, "3 d"),
    (10_080, "7 d"),
    (20_160, "14 d"),
];

/// Human label for a saved `idle_minutes` value, including legacy custom
/// values (e.g. `120 -> "2 h"`, `360 -> "6 h"`, `1440 -> "24 h"`) that are
/// no longer in [`IDLE_CHOICES`].
pub(super) fn format_idle_choice(minutes: u32) -> String {
    if minutes == 0 {
        return "Off".into();
    }
    if minutes >= 2_880 && minutes.is_multiple_of(1_440) {
        return format!("{} d", minutes / 1_440);
    }
    if minutes.is_multiple_of(60) {
        return format!("{} h", minutes / 60);
    }
    format!("{minutes} m")
}

/// What New topic sends (the engine-run command, docs/design/commands.md).
pub(super) const NEW_TOPIC_COMMAND: &str = "/topic";

/// The chat that holds topic `segment_id`: itself, or the old chat a
/// legacy range (`<chatId>:<n>`) is part of.
pub(super) fn topic_doc(segment_id: &str) -> &str {
    segment_id.split(':').next().unwrap_or(segment_id)
}

/// A rollover the board slot should follow with its draft: the same
/// workspace, its chat moved from `bound` to `wanted`.
pub(super) fn rollover(
    bound: Option<(&str, Option<&str>)>,
    wanted: Option<(&str, &str)>,
) -> Option<(String, String)> {
    let (bound_chat, bound_bot) = bound?;
    let (wanted_chat, wanted_bot) = wanted?;
    (bound_bot == Some(wanted_bot) && bound_chat != wanted_chat)
        .then(|| (bound_chat.to_string(), wanted_chat.to_string()))
}

/// Remaining open topics of `bot_id` excluding `excluded`.
pub(super) fn remaining_open_topics<'a>(
    state: &'a crate::state::AppState,
    bot_id: &str,
    excluded: &std::collections::HashSet<&str>,
) -> Vec<&'a BotSegment> {
    all_open_topics(&state.bot_records.segments, bot_id)
        .into_iter()
        .filter(|seg| !excluded.contains(seg.chat_id.as_str()))
        .collect()
}

/// Pick the best remaining open topic with the exact same priority as the host
/// engine's `pick_next_primary`: most recently active first, breaking ties by
/// highest `seq`, then lowest `id`.
pub(super) fn pick_next_open_topic(
    state: &crate::state::AppState,
    remaining: &[&BotSegment],
) -> Option<String> {
    remaining
        .iter()
        .copied()
        .max_by(|a, b| {
            let activity = |seg: &BotSegment| {
                state
                    .chats
                    .iter()
                    .find(|c| c.id == seg.chat_id)
                    .and_then(|c| c.last_message_at)
                    .map(|t| t.timestamp_millis())
                    .unwrap_or_else(|| seg.last_at.unwrap_or(seg.opened_at))
            };
            activity(a)
                .cmp(&activity(b))
                .then_with(|| a.seq.cmp(&b.seq))
                .then_with(|| b.id.cmp(&a.id))
        })
        .map(|seg| seg.chat_id.clone())
}

/// Optimistic local archive record for a topic whose `ArchiveWorkspaceTopic`
/// RPC is in flight or succeeded before `state.bot_records.segments` converged.
#[derive(Debug, Clone)]
pub(super) struct OptimisticArchive {
    pub(super) bot_id: String,
    /// Previous focused chat id when this topic was focused at archive time.
    pub(super) prev_focused: Option<String>,
    /// The chat id we optimistically switched focus to (used to avoid
    /// clobbering a manual switch if rollback runs after an RPC error).
    pub(super) optimistic_focused: Option<String>,
    /// Previous `beside_topic` if this topic was open beside.
    pub(super) prev_beside: Option<String>,
    /// Previous `beside_parked` if this topic was parked beside.
    pub(super) prev_beside_parked: Option<String>,
    /// True until the `ArchiveWorkspaceTopic` RPC returns.
    pub(super) in_flight: bool,
    /// True when archiving this topic left zero remaining open topics.
    pub(super) was_last_open: bool,
}

/// The topic pages' own state on the board.
#[derive(Default)]
pub(in crate::shell) struct TopicsUi {
    pub history: Option<super::history::HistoryUi>,
    /// A jump into an earlier topic waiting for its panel's transcript:
    /// the topic, the entry and the words to highlight.
    pub reveal: Option<(String, String, Option<String>)>,
    /// The topic panels' transcripts' events (a plan card's Details…), by
    /// chat id.
    peek_events: std::collections::HashMap<String, Subscription>,
    /// Optimistically archived topics, keyed by `chat_id`. Kept until either
    /// RPC failure (immediate rollback) or `state.bot_records.segments`
    /// converges to non-`Open` (auto-pruned in `sync_board`).
    pub(super) archiving: std::collections::HashMap<String, OptimisticArchive>,
}

impl Shell {
    /// Focus an open parallel topic in the center chat immediately (preserving
    /// per-topic draft and scroll via [`super::kept`]) and call
    /// `FocusWorkspaceTopic` so `Bot.chatId` stays synced for older clients.
    pub(in crate::shell) fn focus_workspace_topic_ui(
        &mut self,
        bot_id: &str,
        chat_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(bot) = self.bot_row(bot_id, cx) else {
            return;
        };
        let current_focused = self.focused_topic_chat(bot_id, cx);
        if self.board.beside_topic.as_deref() == Some(chat_id) {
            self.board.beside_topic = current_focused.filter(|prev| prev != chat_id);
        } else if self.board.beside_parked.as_deref() == Some(chat_id) {
            self.board.beside_parked = current_focused.filter(|prev| prev != chat_id);
        }
        self.board
            .focused_topics
            .insert(bot_id.to_string(), chat_id.to_string());
        self.board.beside_focused = false;
        self.sync_board(cx);
        self.tiles.focus_pending = true;

        let req = FocusWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            chat_id: chat_id.to_string(),
        };
        let mut params = serde_json::to_value(&req).unwrap_or_default();
        if !bot.host_device_id.trim().is_empty()
            && let Some(obj) = params.as_object_mut()
        {
            obj.insert(
                "targetDeviceId".into(),
                serde_json::Value::String(bot.host_device_id.clone()),
            );
        }
        self.board_call(
            methods::FOCUS_WORKSPACE_TOPIC,
            params,
            cx,
            move |this, result, cx| match result {
                Ok(value) => {
                    let _ = serde_json::from_value::<FocusWorkspaceTopicReply>(value);
                }
                Err(err) => {
                    tracing::debug!(error = %err, "focus workspace topic failed");
                    // Only surface unexpected failures (offline host keeps local view usable).
                    if matches!(err, super::parts::CallError::Failed(_)) {
                        this.sidebar.notice = Some(err.to_string().into());
                        cx.notify();
                    }
                }
            },
        );
    }

    /// Ask for confirmation before opening a new parallel topic in `bot_id`.
    pub(in crate::shell) fn confirm_open_workspace_topic(
        &mut self,
        bot_id: String,
        prompt: Option<String>,
        source_chat_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let prompt = prompt
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        self.ask_confirm(
            super::parts::Confirm::NewTopic {
                bot_id,
                prompt,
                source_chat_id,
            },
            cx,
        );
    }

    /// Open a new parallel topic in `bot_id` via `OpenWorkspaceTopic`,
    /// optionally seeded with an initial `prompt` or `from_routine_id`, and
    /// focus the newly created topic once the host replies.
    pub(in crate::shell) fn open_workspace_topic_request(
        &mut self,
        bot_id: &str,
        title: Option<String>,
        prompt: Option<String>,
        from_routine_id: Option<String>,
        restore_source_chat: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(bot) = self.bot_row(bot_id, cx) else {
            return;
        };
        let prompt_clean = prompt
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        let restore_prompt = prompt_clean.clone();
        let req = OpenWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            title,
            prompt: prompt_clean,
            from_routine_id,
            model: None,
            thinking: None,
            fast: None,
        };
        let mut params = serde_json::to_value(&req).unwrap_or_default();
        if !bot.host_device_id.trim().is_empty()
            && let Some(obj) = params.as_object_mut()
        {
            obj.insert(
                "targetDeviceId".into(),
                serde_json::Value::String(bot.host_device_id.clone()),
            );
        }
        let target_bot_id = bot.id.clone();
        self.board_call(
            methods::OPEN_WORKSPACE_TOPIC,
            params,
            cx,
            move |this, result, cx| match result {
                Ok(value) => match serde_json::from_value::<OpenWorkspaceTopicReply>(value) {
                    Ok(reply) => {
                        this.expect_chat(&reply.chat_id);
                        this.board
                            .focused_topics
                            .insert(target_bot_id.clone(), reply.chat_id.clone());
                        this.board.beside_focused = false;
                        this.board.soft_cap_notice =
                            reply.soft_cap_warning.map(|w| (target_bot_id.clone(), w));
                        this.sync_board(cx);
                        this.tiles.focus_pending = true;
                        cx.notify();
                    }
                    Err(err) => {
                        this.sidebar.notice =
                            Some(format!("Couldn't read new topic reply: {err}").into());
                        cx.notify();
                    }
                },
                Err(err) => {
                    // Restore cleared draft text if opening the new topic failed.
                    if let (Some(src_chat), Some(draft)) = (restore_source_chat, restore_prompt)
                        && let Some(sid) = this.slot_for_chat(&src_chat, cx)
                        && let Some(composer) =
                            this.tiles.slots.get(&sid).map(|s| s.composer.clone())
                    {
                        composer.update(cx, |composer, cx| {
                            if composer.current_draft(cx).trim().is_empty() {
                                composer.seed_draft(&src_chat, draft, cx);
                            }
                        });
                    }
                    this.sidebar.notice = Some(err.to_string().into());
                    cx.notify();
                }
            },
        );
    }

    /// Archive (close) one open topic via `ArchiveWorkspaceTopic` with
    /// immediate optimistic UI updates (0ms sidebar hide, beside cleanup, and
    /// host-priority focus switch) and clean rollback on RPC error.
    pub(in crate::shell) fn archive_workspace_topic_ui(
        &mut self,
        bot_id: &str,
        chat_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.board.topics.archiving.contains_key(chat_id) {
            return;
        }
        let Some(bot) = self.bot_row(bot_id, cx) else {
            return;
        };

        // Snapshot local UI state for rollback before mutating optimistically.
        let was_focused = self.focused_topic_chat(&bot.id, cx).as_deref() == Some(chat_id);
        let prev_focused = was_focused.then(|| chat_id.to_string());
        let prev_beside =
            (self.board.beside_topic.as_deref() == Some(chat_id)).then(|| chat_id.to_string());
        let prev_beside_parked =
            (self.board.beside_parked.as_deref() == Some(chat_id)).then(|| chat_id.to_string());

        if prev_beside.is_some() {
            self.board.beside_topic = None;
            self.board.beside_focused = false;
        }
        if prev_beside_parked.is_some() {
            self.board.beside_parked = None;
        }

        let (next_primary, remaining_count) = {
            let state = self.state.read(cx);
            let mut excluded: std::collections::HashSet<&str> = self
                .board
                .topics
                .archiving
                .keys()
                .map(String::as_str)
                .collect();
            excluded.insert(chat_id);
            let remaining = remaining_open_topics(state, &bot.id, &excluded);
            let count = remaining.len();
            let next = pick_next_open_topic(state, &remaining);
            (next, count)
        };
        let was_last_open = remaining_count == 0;

        let optimistic_focused = if was_focused {
            if let Some(ref next) = next_primary {
                self.board
                    .focused_topics
                    .insert(bot.id.clone(), next.clone());
                self.board.beside_focused = false;
                Some(next.clone())
            } else {
                // Archiving the last open topic: clear focus so sync_board
                // transitions to the quiet placeholder while waiting on the
                // host's replacement topic without flashing back.
                self.board.focused_topics.remove(&bot.id);
                self.board.beside_focused = false;
                None
            }
        } else {
            None
        };

        self.board.topics.archiving.insert(
            chat_id.to_string(),
            OptimisticArchive {
                bot_id: bot.id.clone(),
                prev_focused,
                optimistic_focused: optimistic_focused.clone(),
                prev_beside,
                prev_beside_parked,
                in_flight: true,
                was_last_open,
            },
        );
        if !OpenTopicsCap::of(remaining_count).exceeded
            && self
                .board
                .soft_cap_notice
                .as_ref()
                .is_some_and(|(b, _)| b == &bot.id)
        {
            self.board.soft_cap_notice = None;
        }
        self.sync_board(cx);
        cx.notify();

        let req = ArchiveWorkspaceTopicRequest {
            bot_id: bot.id.clone(),
            chat_id: chat_id.to_string(),
        };
        let mut params = serde_json::to_value(&req).unwrap_or_default();
        if !bot.host_device_id.trim().is_empty()
            && let Some(obj) = params.as_object_mut()
        {
            obj.insert(
                "targetDeviceId".into(),
                serde_json::Value::String(bot.host_device_id.clone()),
            );
        }
        let target_bot_id = bot.id.clone();
        let archived_chat_id = chat_id.to_string();
        self.board_call(
            methods::ARCHIVE_WORKSPACE_TOPIC,
            params,
            cx,
            move |this, result, cx| {
                let rollback = |this: &mut Shell, message: String, cx: &mut Context<Shell>| {
                    if let Some(entry) = this.board.topics.archiving.remove(&archived_chat_id) {
                        if let Some(prev) = entry.prev_focused {
                            let cur_focus = this.board.focused_topics.get(&entry.bot_id).cloned();
                            let unchanged = cur_focus == entry.optimistic_focused
                                || (entry.was_last_open && cur_focus.is_none());
                            if unchanged {
                                this.board.focused_topics.insert(entry.bot_id.clone(), prev);
                            }
                        }
                        if let Some(prev_beside) = entry.prev_beside
                            && this.board.beside_topic.is_none()
                            && this
                                .board
                                .focused_topics
                                .get(&entry.bot_id)
                                .map(String::as_str)
                                != Some(prev_beside.as_str())
                        {
                            this.board.beside_topic = Some(prev_beside);
                        }
                        if let Some(prev_parked) = entry.prev_beside_parked
                            && this.board.beside_parked.is_none()
                        {
                            this.board.beside_parked = Some(prev_parked);
                        }
                    }
                    this.sidebar.notice = Some(message.into());
                    this.sync_board(cx);
                    cx.notify();
                };
                match result {
                    Ok(value) => {
                        match serde_json::from_value::<ArchiveWorkspaceTopicReply>(value) {
                            Ok(reply) => {
                                // Keep filtering `archived_chat_id` until synced
                                // `bot_records.segments` confirms non-`Open` (pruned
                                // automatically in `sync_board`) to prevent flash-back.
                                if let Some(entry) =
                                    this.board.topics.archiving.get_mut(&archived_chat_id)
                                {
                                    entry.in_flight = false;
                                }
                                if this.board.beside_topic.as_deref()
                                    == Some(reply.closed_chat_id.as_str())
                                {
                                    this.board.beside_topic = None;
                                    this.board.beside_focused = false;
                                }
                                if this.board.beside_parked.as_deref()
                                    == Some(reply.closed_chat_id.as_str())
                                {
                                    this.board.beside_parked = None;
                                }
                                if let Some(primary) = reply.primary_chat_id
                                    && !this.board.topics.archiving.contains_key(&primary)
                                {
                                    let cur = this
                                        .board
                                        .focused_topics
                                        .get(&target_bot_id)
                                        .map(String::as_str);
                                    let should_adopt = was_last_open
                                        || cur.is_none()
                                        || cur == Some(reply.closed_chat_id.as_str())
                                        || (was_focused && cur == optimistic_focused.as_deref());
                                    if should_adopt {
                                        this.expect_chat(&primary);
                                        this.board
                                            .focused_topics
                                            .insert(target_bot_id.clone(), primary);
                                    }
                                }
                                let remaining_open = cypher_proto::all_open_topics(
                                    &this.state.read(cx).bot_records.segments,
                                    &target_bot_id,
                                )
                                .iter()
                                .filter(|seg| {
                                    seg.chat_id != reply.closed_chat_id
                                        && !this.board.topics.archiving.contains_key(&seg.chat_id)
                                })
                                .count();
                                if !OpenTopicsCap::of(remaining_open).exceeded
                                    && this
                                        .board
                                        .soft_cap_notice
                                        .as_ref()
                                        .is_some_and(|(b, _)| b == &target_bot_id)
                                {
                                    this.board.soft_cap_notice = None;
                                }
                                this.sync_board(cx);
                                cx.notify();
                            }
                            Err(err) => {
                                rollback(this, format!("Couldn't read archive reply: {err}"), cx);
                            }
                        }
                    }
                    Err(err) => {
                        rollback(this, err.to_string(), cx);
                    }
                }
            },
        );
    }

    /// Open `chat_id` in the right auxiliary slot beside the focused topic (or
    /// close the split if `chat_id` is already open beside). Mutually exclusive
    /// with the Detail Panel and Chat Dock.
    pub(in crate::shell) fn open_topic_beside(
        &mut self,
        bot_id: &str,
        chat_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.board.beside_topic.as_deref() == Some(chat_id) {
            self.close_topic_beside(cx);
            return;
        }
        if self.focused_topic_chat(bot_id, cx).as_deref() == Some(chat_id) {
            return;
        }
        self.board.beside_parked = None;
        self.close_board_dock(cx);
        if let Some(sid) = self.board.slot
            && let Some(slot) = self.tiles.slots.get_mut(&sid)
        {
            slot.dock.tween = None;
        }
        self.close_panel_for_right_handoff(true, cx);
        self.board.beside_topic = Some(chat_id.to_string());
        self.board.beside_focused = false;
        self.sync_board(cx);
    }

    /// Close the 2-column beside split, keeping the focused topic intact.
    pub(in crate::shell) fn close_topic_beside(&mut self, cx: &mut Context<Self>) {
        if self.board.beside_topic.is_none()
            && self.board.beside_parked.is_none()
            && self.board.beside_slot.is_none()
        {
            return;
        }
        self.board.beside_topic = None;
        self.board.beside_parked = None;
        self.board.beside_focused = false;
        self.sync_board(cx);
    }

    /// Quiet source-topic label for Detail Panel headers: plain muted text when
    /// already focused on that topic (or when archived), or a subtle clickable
    /// link that switches the left column to that open topic while keeping the
    /// Detail Panel open on the right.
    pub(super) fn source_topic_label(
        &self,
        id: impl Into<SharedString>,
        bot_id: &str,
        topic_chat_id: &str,
        title: String,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_other_open = self.board_chat() != Some(topic_chat_id) && {
            let state = self.state.read(cx);
            super::is_open_workspace_topic(state, bot_id, topic_chat_id)
        };
        if !is_other_open {
            return div()
                .min_w_0()
                .truncate()
                .child(SharedString::from(title))
                .into_any_element();
        }
        let key: SharedString = id.into();
        let selector = key.to_string();
        let tip = SharedString::from(format!("Switch to {title}"));
        let focus_bot = bot_id.to_string();
        let focus_chat = topic_chat_id.to_string();
        div()
            .id(key.clone())
            .debug_selector(move || selector.clone())
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(3.0))
            .cursor_pointer()
            .text_color(motion::hover_blend(
                key.as_ref(),
                theme.text_muted,
                theme.text,
            ))
            .on_hover(motion::hover_listener(key.to_string()))
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::session::FindTooltip(tip.clone()))
                    .into()
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.focus_workspace_topic_ui(&focus_bot, &focus_chat, cx);
            }))
            .child(div().min_w_0().truncate().child(SharedString::from(title)))
            .child(
                icon(icons::ARROW_RIGHT)
                    .size(px(10.0))
                    .flex_none()
                    .opacity(0.65),
            )
            .into_any_element()
    }

    /// Mark a finished work item seen (`MarkBotWorkSeen`), collapsing it off
    /// its topic's live child spine once synced.
    pub(in crate::shell) fn mark_bot_work_seen(&mut self, work_id: &str, cx: &mut Context<Self>) {
        self.board_mutate(
            serde_json::json!({ "op": "markBotWorkSeen", "workId": work_id }),
            cx,
        );
    }

    /// Mark a routine's latest run seen (`MarkBotRoutineSeen`), clearing its
    /// unread indicator dot cleanly.
    pub(in crate::shell) fn mark_bot_routine_seen(
        &mut self,
        routine_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.board_mutate(
            serde_json::json!({ "op": "markBotRoutineSeen", "routineId": routine_id }),
            cx,
        );
    }

    /// Open a routine in the Right Detail Panel WITHOUT changing the focused
    /// center topic, and dispatch `markBotRoutineSeen` if its latest run is
    /// unread.
    pub(in crate::shell) fn open_bot_routine(
        &mut self,
        routine_id: &str,
        toggle: bool,
        cx: &mut Context<Self>,
    ) {
        let unread = self
            .state
            .read(cx)
            .bot_records
            .routines
            .iter()
            .find(|r| r.id == routine_id)
            .is_some_and(standing_routine_is_unread);
        let item = PanelItem::Routine(routine_id.to_string());
        let closing = toggle && self.board.panel.as_ref() == Some(&item);
        if toggle {
            self.open_panel(item, cx);
        } else {
            self.show_panel(item, cx);
        }
        if unread && !closing {
            self.mark_bot_routine_seen(routine_id, cx);
        }
    }

    /// Render the Upper Zone's **Topics** section: open topics with restrained
    /// monochrome icons switching in-place to live status marks, zero-jitter
    /// hover actions, soft-cap hint at >= 5, and strictly shallow 2-level child
    /// spines for live/unread `Work` and live topic-scoped `Routine` items.
    pub(super) fn render_topics_card(
        &self,
        bot: &Bot,
        projection: &TwoZoneProjection,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ticker = self.pulse_ticker.entity_id();
        let open_panel = self.board.panel.clone();
        let expanded = self.list_expanded("topics");

        // Collapsible "Topics" header: no count badge, icon-only `+` action.
        let header = self
            .card_header(
                "topics",
                "bot-topics-header",
                "Topics",
                0,
                Some(super::board::HeaderAction::NewTopic(bot.id.clone())),
                None,
                theme,
                cx,
            )
            .debug_selector(|| "bot-topics-header".into());

        let rows_iter = projection.open_topics.iter().chain(
            if expanded {
                projection.hidden_open_topics.as_slice()
            } else {
                &[]
            }
            .iter(),
        );
        let can_split = projection.open_topics.len() + projection.hidden_open_topics.len() > 1;
        let state_ref = self.state.read(cx);
        let now_utc = Utc::now();
        let now_ms = now_utc.timestamp_millis();
        let now_local = chrono::Local::now();

        let mut elements: Vec<AnyElement> = Vec::new();
        for topic in rows_iter {
            let row_key = format!("bot-topic-{}", topic.chat_id);
            let hover_t = motion::hover_t(&row_key);
            let hover_bg = crate::appearance::surface_style::sidebar_hover(theme);
            let selected_bg = crate::appearance::surface_style::sidebar_selected(theme);
            let rest_bg = if topic.focused {
                selected_bg
            } else {
                crate::kit::theme::wash(0.0)
            };
            let target_bg = if topic.focused { selected_bg } else { hover_bg };
            let rest_text = if topic.focused || topic.status == TopicStatus::Unread {
                theme.text
            } else {
                theme.text.opacity(0.82)
            };

            // Restrained in-place leading mark: thin monochrome chat icon at
            // rest, switching directly into main's semantic status mark while
            // working, awaiting input, or holding an unseen finish/failure.
            let leading_mark: AnyElement = match topic.status {
                TopicStatus::Working => {
                    super::super::render::status_mark(ChatIndicator::Working, ticker, theme)
                        .unwrap_or_else(|| {
                            card_glyph(icons::CHAT_ROUND_LINE, theme.text_muted.opacity(0.68))
                        })
                }
                TopicStatus::AwaitingInput => card_glyph(icons::QUESTION_CIRCLE, theme.warning),
                TopicStatus::Unread => {
                    if topic.indicator == ChatIndicator::Errored {
                        card_glyph(icons::CLOSE_CIRCLE, theme.danger)
                    } else {
                        icon(icons::CHECK)
                            .size(px(11.0))
                            .flex_none()
                            .text_color(theme.success.opacity(0.9))
                            .into_any_element()
                    }
                }
                TopicStatus::Idle => card_glyph(
                    icons::CHAT_ROUND_LINE,
                    if topic.focused {
                        theme.text.opacity(0.82)
                    } else {
                        theme.text_muted.opacity(0.68)
                    },
                ),
            };

            const ACTION_BTN_SIZE: f32 = 20.0;
            const ACTION_BTN_GAP: f32 = 2.0;
            const BESIDE_MARK_W: f32 = 14.0;
            const REST_BESIDE_GAP: f32 = 8.0;
            const HOVER_ACTIONS_GAP: f32 = 6.0;
            const HOVER_RIGHT_OUTSET: f32 = 4.0;

            let bot_id_focus = bot.id.clone();
            let chat_id_focus = topic.chat_id.clone();
            let bot_id_beside = bot.id.clone();
            let chat_id_beside = topic.chat_id.clone();
            let bot_id_archive = bot.id.clone();
            let chat_id_archive = topic.chat_id.clone();
            let is_beside = topic.beside;
            let is_focused = topic.focused;
            let show_beside_btn = can_split && !is_focused;

            let beside_key = format!("bot-topic-beside-{}", topic.chat_id);
            let archive_key = format!("bot-topic-archive-{}", topic.chat_id);
            let selector_topic = row_key.clone();
            let selector_title = format!("bot-topic-title-{}", topic.chat_id);
            let selector_worktree = format!("bot-topic-worktree-{}", topic.chat_id);
            let selector_archive = archive_key.clone();
            let selector_beside = beside_key.clone();

            // In-flow trailing slot on the title line: reserves zero width at
            // rest (or 14 px for the quiet split badge when open beside) and
            // expands smoothly on hover so the title truncates cleanly to the
            // left of the action buttons instead of painting underneath them.
            let actions_w = if show_beside_btn {
                ACTION_BTN_SIZE * 2.0 + ACTION_BTN_GAP
            } else {
                ACTION_BTN_SIZE
            };
            let rest_w = if is_beside { BESIDE_MARK_W } else { 0.0 };
            let rest_ml = if is_beside { REST_BESIDE_GAP } else { 0.0 };
            let slot_w = motion::lerp(rest_w, actions_w, hover_t);
            let slot_ml = motion::lerp(rest_ml, HOVER_ACTIONS_GAP, hover_t);
            let slot_mr = motion::lerp(0.0, -HOVER_RIGHT_OUTSET, hover_t);
            let trailing_slot = (is_beside || hover_t > 0.01).then(|| {
                let resting_mark = (is_beside && hover_t < 0.99).then(|| {
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(px(BESIDE_MARK_W))
                        .flex()
                        .items_center()
                        .justify_end()
                        .opacity(1.0 - hover_t)
                        .child(card_glyph(
                            icons::DIFF_SPLIT,
                            theme.text_muted.opacity(0.65),
                        ))
                });
                let hover_actions = (hover_t > 0.01).then(|| {
                    let beside_btn = show_beside_btn.then(|| {
                        let tip = if is_beside {
                            "Close split"
                        } else {
                            "Open beside"
                        };
                        div()
                            .id(SharedString::from(beside_key.clone()))
                            .debug_selector(move || selector_beside.clone())
                            .flex_none()
                            .size(px(ACTION_BTN_SIZE))
                            .rounded(px(5.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .bg(motion::hover_blend(
                                &beside_key,
                                crate::kit::theme::wash(0.0),
                                crate::kit::theme::wash(0.14),
                            ))
                            .on_hover(motion::hover_listener(beside_key.clone()))
                            .tooltip(move |_, cx| {
                                cx.new(|_| super::super::session::FindTooltip(tip.into()))
                                    .into()
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_topic_beside(&bot_id_beside, &chat_id_beside, cx);
                            }))
                            .child(icon(icons::DIFF_SPLIT).size(px(11.0)).text_color(
                                if is_beside {
                                    theme.text
                                } else {
                                    motion::hover_blend(&beside_key, theme.text_muted, theme.text)
                                },
                            ))
                    });
                    let archive_btn = div()
                        .id(SharedString::from(archive_key.clone()))
                        .debug_selector(move || selector_archive.clone())
                        .flex_none()
                        .size(px(ACTION_BTN_SIZE))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .bg(motion::hover_blend(
                            &archive_key,
                            crate::kit::theme::wash(0.0),
                            crate::kit::theme::wash(0.14),
                        ))
                        .on_hover(motion::hover_listener(archive_key.clone()))
                        .tooltip(|_, cx| {
                            cx.new(|_| super::super::session::FindTooltip("Archive topic".into()))
                                .into()
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.archive_workspace_topic_ui(&bot_id_archive, &chat_id_archive, cx);
                        }))
                        .child(icon(icons::ARCHIVE_MINIMALISTIC).size(px(11.0)).text_color(
                            motion::hover_blend(&archive_key, theme.text_muted, theme.text),
                        ));
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(px(actions_w))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap(px(ACTION_BTN_GAP))
                        .opacity(hover_t)
                        .children(beside_btn)
                        .child(archive_btn)
                });
                div()
                    .flex_none()
                    .relative()
                    .h(px(ACTION_BTN_SIZE))
                    .w(px(slot_w))
                    .ml(px(slot_ml))
                    .mr(px(slot_mr))
                    .overflow_hidden()
                    .children(resting_mark)
                    .children(hover_actions)
            });

            // Subtle worktree chip sub-line when the host isolated this topic
            // onto a linked worktree.
            let has_worktree = topic.worktree_label.is_some();
            let worktree_line = topic.worktree_label.as_ref().map(|wt| {
                div()
                    .debug_selector(move || selector_worktree.clone())
                    .pl(px(14.0 + 9.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        icon(icons::GIT_WORKTREE)
                            .size(px(10.0))
                            .flex_none()
                            .text_color(theme.text_muted.opacity(0.65)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(10.5))
                            .line_height(px(13.0))
                            .text_color(theme.text_muted.opacity(0.75))
                            .child(SharedString::from(wt.clone())),
                    )
            });

            let topic_row = div()
                .id(SharedString::from(row_key.clone()))
                .debug_selector(move || selector_topic.clone())
                .flex()
                .flex_col()
                .rounded(px(8.0))
                .mx(px(ROW_MARGIN))
                .mb(px(2.0))
                .pl(px(ROW_MARK_INSET))
                .pr(px(8.0))
                // 4 + 20 + 4 = 28 px (matches card_row's 6 + 16 + 6) so hover
                // buttons fit in-flow on the title line with zero height jump.
                .pt(px(4.0))
                .pb(px(if has_worktree { 6.0 } else { 4.0 }))
                .cursor_pointer()
                .text_color(motion::hover_blend(&row_key, rest_text, theme.text))
                .bg(motion::hover_blend(&row_key, rest_bg, target_bg))
                .on_hover(motion::hover_listener(row_key.clone()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.focus_workspace_topic_ui(&bot_id_focus, &chat_id_focus, cx);
                }))
                .child(
                    div()
                        .h(px(ACTION_BTN_SIZE))
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(9.0))
                                .child(
                                    div()
                                        .flex_none()
                                        .size(px(14.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(leading_mark),
                                )
                                .child(
                                    div()
                                        .debug_selector(move || selector_title.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .line_height(px(16.0))
                                        .when(topic.focused, |el| {
                                            el.font_weight(gpui::FontWeight::MEDIUM)
                                        })
                                        .child(SharedString::from(topic.title.clone())),
                                ),
                        )
                        .children(trailing_slot),
                )
                .children(worktree_line);

            elements.push(topic_row.into_any_element());

            // Shallow 2-level child spine directly under this open topic when
            // it has live/unread Work or live topic-scoped Routines. Never
            // nests deeper than 2 levels.
            if !topic.children.is_empty() {
                let mut spine_rows: Vec<AnyElement> = Vec::with_capacity(topic.children.len());
                for child in &topic.children {
                    match child.kind {
                        SpineChildKind::Work => {
                            let work_id = child.id.clone();
                            let work = state_ref.bot_records.work.iter().find(|w| w.id == work_id);
                            let selected = open_panel.as_ref().and_then(PanelItem::work_page)
                                == Some(work_id.as_str());
                            let mark = match work {
                                Some(w)
                                    if child.status == SpineChildStatus::AwaitingInput
                                        && !w.awaiting_approval() =>
                                {
                                    if w.state == cypher_proto::WorkState::Running {
                                        let progress = if w.is_delegate() {
                                            (0, 0)
                                        } else {
                                            w.progress()
                                        };
                                        super::items::ring_mark(
                                            super::items::RingState::Asking,
                                            progress,
                                            ticker,
                                            theme,
                                        )
                                    } else {
                                        card_glyph(icons::QUESTION_CIRCLE, theme.warning)
                                    }
                                }
                                Some(w) => work_mark(w, ticker, theme),
                                None => {
                                    spine_fallback_mark(child.kind, child.status, ticker, theme)
                                }
                            };
                            // Single-task-aware neutral corner: Delegate omits
                            // redundant 0/1 step counts; Orchestrate shows
                            // step progress (e.g. `2/4 · 12m`) in neutral ink.
                            let corner: Option<AnyElement> = work
                                .and_then(|w| spine_work_corner(w, child.status, now_utc))
                                .map(|text| card_corner(text, None, theme));
                            let tooltip = work.map(|w| spine_work_tooltip(w, now_ms));
                            let key = format!("bot-spine-work-{work_id}");
                            let selector = key.clone();
                            let click_id = work_id.clone();
                            spine_rows.push(
                                spine_child_row(
                                    &key,
                                    mark,
                                    transcript::single_line(&child.title),
                                    corner,
                                    selected,
                                    false,
                                    theme,
                                )
                                .debug_selector(move || selector.clone())
                                .when_some(tooltip, |el, tip| {
                                    el.tooltip(move |_, cx| {
                                        cx.new(|_| {
                                            super::super::session::FindTooltip(tip.clone().into())
                                        })
                                        .into()
                                    })
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_bot_work_from_sidebar(&click_id, cx);
                                }))
                                .into_any_element(),
                            );
                        }
                        SpineChildKind::Routine => {
                            let routine_id = child.id.clone();
                            let routine = state_ref
                                .bot_records
                                .routines
                                .iter()
                                .find(|r| r.id == routine_id);
                            let selected = open_panel.as_ref()
                                == Some(&PanelItem::Routine(routine_id.clone()));
                            let mark = match (child.status, routine) {
                                (SpineChildStatus::AwaitingInput, Some(r))
                                    if r.last_run.as_ref().is_some_and(|run| {
                                        run.outcome == cypher_proto::RunOutcome::Running
                                    }) =>
                                {
                                    super::items::ring_mark(
                                        super::items::RingState::Asking,
                                        (0, 0),
                                        ticker,
                                        theme,
                                    )
                                }
                                (SpineChildStatus::AwaitingInput, _) => {
                                    card_glyph(icons::QUESTION_CIRCLE, theme.warning)
                                }
                                (SpineChildStatus::Idle | SpineChildStatus::Unread, Some(r))
                                    if r.last_run.as_ref().is_some_and(|run| {
                                        run.outcome == cypher_proto::RunOutcome::Failed
                                    }) =>
                                {
                                    card_glyph(icons::CLOSE_CIRCLE, theme.danger)
                                }
                                _ => spine_fallback_mark(child.kind, child.status, ticker, theme),
                            };
                            // Main-parity icon-only status: show elapsed run span,
                            // next schedule time, and (for unread routines) an
                            // ultra-subtle neutral 4.5 px dot beside the schedule.
                            let routine_unread = child.status == SpineChildStatus::Unread;
                            let next_label = routine.and_then(|r| {
                                let next = super::schedule::next_run(
                                    &r.schedule,
                                    r.enabled,
                                    r.next_run_at,
                                    &now_local,
                                )?;
                                Some(super::schedule::state_note(
                                    super::schedule::JobState::Next(next),
                                    &now_local,
                                ))
                            });
                            let corner: Option<AnyElement> = match child.status {
                                SpineChildStatus::Running => {
                                    routine.and_then(|r| r.last_run.as_ref()).map(|run| {
                                        card_corner(
                                            crate::transcript::bot_plan::format_span(
                                                now_ms - run.at,
                                            ),
                                            None,
                                            theme,
                                        )
                                    })
                                }
                                SpineChildStatus::AwaitingInput => None,
                                SpineChildStatus::Unread => Some(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(quiet_unread_dot(theme))
                                        .children(next_label.map(|n| card_corner(n, None, theme)))
                                        .into_any_element(),
                                ),
                                SpineChildStatus::Idle | SpineChildStatus::Waiting => {
                                    next_label.map(|n| card_corner(n, None, theme))
                                }
                            };
                            let key = format!("bot-spine-routine-{routine_id}");
                            let selector = key.clone();
                            let click_id = routine_id.clone();
                            spine_rows.push(
                                spine_child_row(
                                    &key,
                                    mark,
                                    transcript::single_line(&child.title),
                                    corner,
                                    selected,
                                    routine_unread,
                                    theme,
                                )
                                .debug_selector(move || selector.clone())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_bot_routine(&click_id, true, cx);
                                }))
                                .into_any_element(),
                            );
                        }
                    }
                }
                elements.push(
                    div()
                        .id(SharedString::from(format!("bot-spine-{}", topic.chat_id)))
                        .ml(px(ROW_MARGIN + ROW_MARK_INSET + 7.0))
                        .mr(px(ROW_MARGIN))
                        .pl(px(9.0))
                        .mb(px(4.0))
                        .border_l_1()
                        .border_color(crate::kit::theme::hairline(0.10))
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .children(spine_rows)
                        .into_any_element(),
                );
            }
        }

        elements.extend(self.more_row(
            "topics".into(),
            projection.hidden_open_topics.len(),
            theme,
            cx,
        ));

        if let Some((notice_bot, warning)) = self.board.soft_cap_notice.as_ref()
            && notice_bot == &bot.id
        {
            elements.push(
                div()
                    .id("bot-topics-soft-cap-warning")
                    .mx(px(ROW_MARGIN + 4.0))
                    .mt(px(2.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(crate::kit::theme::ink(0.035))
                    .text_size(px(11.0))
                    .line_height(px(15.0))
                    .text_color(theme.text_muted)
                    .cursor_pointer()
                    .tooltip(|_, cx| {
                        cx.new(|_| super::super::session::FindTooltip("Dismiss".into()))
                            .into()
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.board.soft_cap_notice = None;
                        cx.notify();
                    }))
                    .child(SharedString::from(warning.clone()))
                    .into_any_element(),
            );
        }

        self.fold_card("topics", header, elements, theme)
    }

    /// The board slot's chat moved to a new topic of the same workspace:
    /// hand the old slot's unsent draft, staged files and terminal to the
    /// new topic (the old slot was disposed, which stashed them), and keep
    /// an owner who was reading back in the old topic reading it.
    pub(super) fn hand_over_topic(
        &mut self,
        from: &str,
        to: &str,
        reading: bool,
        keep_terminal: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.closed_tabs.drafts.remove(from) {
            self.closed_tabs.drafts.insert(to.to_string(), draft);
        }
        if let Some(terminal) = self.closed_tabs.terminals.remove(from) {
            if keep_terminal {
                self.closed_tabs.terminals.insert(to.to_string(), terminal);
            } else {
                terminal.update(cx, |terminal, cx| terminal.close_all(cx));
            }
        }
        if reading && self.board.panel.is_none() {
            let segment = {
                let state = self.state.read(cx);
                state
                    .bot_records
                    .segments
                    .iter()
                    .find(|s| s.chat_id == from && !s.is_range())
                    .map(|s| s.id.clone())
            };
            if let Some(segment) = segment {
                self.open_panel(PanelItem::Topic(segment), cx);
            }
        }
    }

    /// The header's New topic: `/topic` from the workspace chat's composer,
    /// beside the owner's draft (which stays put, as a shortcut's send
    /// leaves it). The host starts the topic at once when the chat is quiet,
    /// after the running turn otherwise.
    pub(super) fn send_new_topic(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        self.board
            .calls
            .push(("send".into(), serde_json::json!(NEW_TOPIC_COMMAND)));
        let Some(composer) = self
            .board
            .slot
            .and_then(|sid| self.tiles.slots.get(&sid))
            .map(|slot| slot.composer.clone())
        else {
            return;
        };
        if let Err(why) = composer.update(cx, |composer, cx| {
            composer.send_aside(NEW_TOPIC_COMMAND, cx)
        }) {
            self.sidebar.notice = Some(why);
            cx.notify();
        }
    }

    /// A transcript's topic event (its cards and dividers).
    pub(in crate::shell) fn on_topic_event(
        &mut self,
        source: Entity<Transcript>,
        event: &crate::transcript::TranscriptEvent,
        cx: &mut Context<Self>,
    ) {
        use crate::transcript::TranscriptEvent as E;
        match event {
            E::OpenTopic { segment_id } => {
                self.show_panel(PanelItem::Topic(segment_id.clone()), cx)
            }
            E::RetryTopicSummary { segment_id } => self.board_mutate(
                serde_json::json!({ "op": "retryBotTopicSummary", "segmentId": segment_id }),
                cx,
            ),
            E::TopicDigest { chat_id } => self.fetch_topic_digest(source, chat_id.clone(), cx),
            _ => {}
        }
    }

    /// Ask the workspace's host for the digest `chat_id`'s agent started
    /// with, for `transcript`'s divider.
    fn fetch_topic_digest(
        &mut self,
        transcript: Entity<Transcript>,
        chat_id: String,
        cx: &mut Context<Self>,
    ) {
        let host = {
            let state = self.state.read(cx);
            current_bot(&state.bots, self.settings.botboard_bot.as_deref())
                .map(|bot| bot.host_device_id.clone())
        };
        let mut params = serde_json::json!({ "chatId": chat_id });
        if let Some(host) = host {
            params["targetDeviceId"] = host.into();
        }
        self.board_call(
            methods::GET_TOPIC_DIGEST,
            params,
            cx,
            move |_, result, cx| {
                let digest = match result {
                    Ok(value) => crate::transcript::TopicDigest::Text(
                        value
                            .get("text")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                            .filter(|t| !t.trim().is_empty()),
                    ),
                    Err(err) => {
                        crate::transcript::TopicDigest::Failed(format!("Couldn't load it: {err}"))
                    }
                };
                transcript.update(cx, |t, cx| t.set_topic_digest(&chat_id, digest, cx));
            },
        );
    }

    /// An earlier topic in the panel: its card's facts and summary over its
    /// conversation, read-only (a legacy range's entries only).
    pub(super) fn render_topic_panel(
        &mut self,
        bot: &Bot,
        segment_id: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<(PanelHead, gpui::Div)> {
        let (segment, executed_works): (BotSegment, Vec<BotWork>) = {
            let state = self.state.read(cx);
            let records = &state.bot_records;
            let segment = records
                .segments
                .iter()
                .find(|s| s.id == segment_id && s.bot_id == bot.id)?
                .clone();
            let executed_works = topic_executed_works(&records.work, &bot.id, &segment.chat_id)
                .into_iter()
                .cloned()
                .collect();
            (segment, executed_works)
        };
        let card = crate::transcript::topic_card(
            &segment,
            chrono::Utc::now().timestamp_millis(),
            &chrono::Local,
        );
        let chat_id = segment.chat_id.clone();
        self.peek(&chat_id, true, cx);
        let view = self.board.peeks.get(&chat_id)?.transcript.clone()?;
        let range = segment
            .range
            .as_ref()
            .map(|r| (r.from.clone(), r.to.clone()));
        view.update(cx, |t, cx| t.set_entry_range(range, cx));
        if !self.board.topics.peek_events.contains_key(&chat_id) {
            let sub = cx.subscribe(
                &view,
                |this: &mut Shell, _, event: &crate::transcript::TranscriptEvent, cx| {
                    use crate::transcript::TranscriptEvent as E;
                    match event {
                        E::OpenBotWork { work_id } => this.open_bot_work(work_id, cx),
                        E::OpenBotSession { chat_id } => this.open_chat(chat_id.clone(), cx),
                        E::OpenBotPost { entry_id } => this.open_bot_post(entry_id, cx),
                        E::OpenBotRoutine { routine_id } => {
                            this.open_bot_routine(routine_id, false, cx)
                        }
                        _ => {}
                    }
                },
            );
            self.board.topics.peek_events.insert(chat_id.clone(), sub);
        }
        if self
            .board
            .topics
            .reveal
            .as_ref()
            .is_some_and(|(segment, _, _)| segment == segment_id)
            && let Some((_, entry, words)) = self.board.topics.reveal.take()
        {
            view.update(cx, |t, cx| t.reveal_entry(&entry, words.as_deref(), cx));
        }
        // The panel's own note keeps the whole span and size: the card's
        // quiet date is for the folded card in the transcript, and the
        // panel's title already names the topic.
        let mut facts = vec![cypher_proto::topic_span(
            segment.first_at.unwrap_or(segment.opened_at),
            segment.last_at.or(segment.closed_at),
            &chrono::Local,
        )];
        facts.extend(cypher_proto::topic_messages_label(segment.entries));
        self.board.panel_title_note = Some(
            div()
                .flex_none()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(
                    facts
                        .into_iter()
                        .filter(|f| !f.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · "),
                ))
                .into_any_element(),
        );
        let mut actions = Vec::new();
        if card.fallback {
            let id = segment.id.clone();
            actions.push(
                super::items::icon_button(
                    "topic-panel-again",
                    icons::REFRESH,
                    "Summarize again",
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.board_mutate(
                        serde_json::json!({ "op": "retryBotTopicSummary", "segmentId": id }),
                        cx,
                    )
                }))
                .into_any_element(),
            );
        }
        self.set_panel_actions(actions);
        let summary = match &card.summary {
            Some(text) => Some(text.clone()),
            None => card.summary_note.map(str::to_owned),
        };
        let ticker = self.pulse_ticker.entity_id();
        let now = Utc::now();
        let executed_section = (!executed_works.is_empty()).then(|| {
            let mut list = div()
                .flex_none()
                .mx(px(16.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(crate::kit::theme::hairline(0.06))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .pb(px(4.0))
                        .text_size(px(10.5))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.text_muted)
                        .child(SharedString::from("EXECUTED WORK")),
                );
            for w in executed_works {
                let work_id = w.id.clone();
                let key = format!("topic-panel-work-{work_id}");
                let selector = key.clone();
                let when = format!(
                    "{} · {}",
                    super::history::work_kind_cue(&w),
                    super::items::ago(w.activity_at(), now)
                );
                list = list.child(
                    super::items::item_row(&key, false)
                        .debug_selector(move || selector.clone())
                        .py(px(4.0))
                        .px(px(6.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_bot_work(&work_id, cx);
                        }))
                        .child(super::items::mark_cell(work_mark(&w, ticker, theme)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.5))
                                .text_color(theme.text)
                                .child(SharedString::from(transcript::single_line(&w.title))),
                        )
                        .child(super::items::trailing(when, theme.text_faint))
                        .child(super::items::arrow_in(&key, theme)),
                );
            }
            list
        });
        let body = div()
            .size_full()
            .flex()
            .flex_col()
            .children(summary.map(|text| {
                div()
                    .id("topic-panel-summary")
                    .flex_none()
                    .max_h(px(180.0))
                    .overflow_y_scroll()
                    .mx(px(16.0))
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(crate::kit::theme::hairline(0.06))
                    .text_size(px(12.5))
                    .line_height(px(18.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(text))
            }))
            .children(executed_section)
            .child(div().flex_1().min_h_0().child(view));
        Some((
            PanelHead {
                glyph: icons::CHAT_ROUND_LINE,
                tint: None,
                title: card_title(&segment),
            },
            body,
        ))
    }

    /// The topic panels' event subscriptions follow the peeks they watch.
    pub(super) fn prune_topic_peeks(&mut self) {
        let peeks = &self.board.peeks;
        self.board
            .topics
            .peek_events
            .retain(|chat, _| peeks.contains_key(chat));
    }

    /// Per-topic rollover action (`/topic`) in the primary Topic card header.
    pub(super) fn render_topic_rollover_action(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        super::items::icon_button(
            "bot-header-new-topic",
            icons::RESTART,
            "New topic: roll over this topic (/topic)",
            theme,
        )
        .debug_selector(|| "bot-header-new-topic".into())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(
            cx.listener(|this, _, _, cx| {
                this.ask_confirm(super::parts::Confirm::RolloverTopic, cx)
            }),
        )
        .into_any_element()
    }

    /// Tests: the session context and read-only transcript an earlier
    /// topic's panel shows, by the chat that holds it.
    #[cfg(test)]
    pub(in crate::shell) fn topic_peek_for_test(
        &self,
        chat_id: &str,
    ) -> Option<(Entity<crate::state::AppState>, Entity<Transcript>)> {
        let peek = self.board.peeks.get(chat_id)?;
        Some((peek.state.clone(), peek.transcript.clone()?))
    }

    /// Tests: the panel at rest (its slide done), so clicks reach it.
    #[cfg(test)]
    pub(in crate::shell) fn settle_panel_for_test(&mut self) {
        self.board.panel_tween = None;
    }

    /// Tests: the engine calls the board made, in order.
    #[cfg(test)]
    pub(in crate::shell) fn board_calls_for_test(&mut self) -> Vec<(String, serde_json::Value)> {
        std::mem::take(&mut self.board.calls)
    }

    /// ⇧⌘F on the Botboard: the History panel.
    pub(in crate::shell) fn board_history_key(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.botboard() || self.board.slot.is_none() {
            return false;
        }
        self.open_history(cx);
        true
    }
}

/// Quiet fallback mark for a topic spine child row.
fn spine_fallback_mark(
    kind: SpineChildKind,
    status: SpineChildStatus,
    ticker: gpui::EntityId,
    theme: &Theme,
) -> AnyElement {
    use super::items::{RingState, ring_mark};
    match (kind, status) {
        (_, SpineChildStatus::Running) => ring_mark(RingState::Running, (0, 0), ticker, theme),
        (_, SpineChildStatus::Waiting) => ring_mark(RingState::Waiting, (0, 0), ticker, theme),
        (SpineChildKind::Work, SpineChildStatus::AwaitingInput) => {
            card_glyph(icons::CHECKLIST, theme.warning)
        }
        (SpineChildKind::Routine, SpineChildStatus::AwaitingInput) => {
            ring_mark(RingState::Asking, (0, 0), ticker, theme)
        }
        (SpineChildKind::Work, _) => card_glyph(icons::CHECK, theme.success),
        (SpineChildKind::Routine, _) => card_glyph(icons::REFRESH, theme.text_muted.opacity(0.8)),
    }
}

/// One compact child row inside an open topic's shallow 2-level spine.
fn spine_child_row(
    key: &str,
    mark: AnyElement,
    title: String,
    corner: Option<AnyElement>,
    selected: bool,
    emphasize: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let hover = crate::appearance::surface_style::sidebar_hover(theme);
    let selected_wash = crate::appearance::surface_style::sidebar_selected(theme);
    let rest_bg = if selected {
        selected_wash
    } else {
        crate::kit::theme::wash(0.0)
    };
    let hover_bg = if selected { selected_wash } else { hover };
    let rest_text = if selected || emphasize {
        theme.text
    } else {
        theme.text.opacity(0.78)
    };
    div()
        .id(SharedString::from(key.to_string()))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .px(px(6.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .text_color(motion::hover_blend(key, rest_text, theme.text))
        .bg(motion::hover_blend(key, rest_bg, hover_bg))
        .on_hover(motion::hover_listener(key.to_string()))
        .child(
            div()
                .flex_none()
                .size(px(14.0))
                .flex()
                .items_center()
                .justify_center()
                .child(mark),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.0))
                .line_height(px(15.0))
                .when(emphasize && !selected, |el| {
                    el.font_weight(gpui::FontWeight::MEDIUM)
                })
                .child(SharedString::from(title)),
        )
        .children(corner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_lives_in_its_old_chat() {
        assert_eq!(topic_doc("x0:3"), "x0");
        assert_eq!(topic_doc("c1"), "c1");
    }

    /// Only a move within one workspace hands the draft over: switching
    /// workspaces keeps each draft with its own chat.
    #[test]
    fn a_rollover_is_the_same_workspace_on_a_new_chat() {
        assert_eq!(
            rollover(Some(("c1", Some("b"))), Some(("c2", "b"))),
            Some(("c1".into(), "c2".into()))
        );
        assert_eq!(rollover(Some(("c1", Some("b"))), Some(("c1", "b"))), None);
        assert_eq!(rollover(Some(("c1", Some("a"))), Some(("c2", "b"))), None);
        assert_eq!(rollover(Some(("c1", None)), Some(("c2", "b"))), None);
        assert_eq!(rollover(None, Some(("c2", "b"))), None);
    }

    #[test]
    fn idle_choices_include_the_default_and_never() {
        assert_eq!(cypher_proto::DEFAULT_IDLE_MINUTES, 0);
        assert!(
            IDLE_CHOICES
                .iter()
                .any(|(m, _)| *m == cypher_proto::DEFAULT_IDLE_MINUTES)
        );
        assert!(IDLE_CHOICES.iter().any(|(m, _)| *m == 0));
        assert_eq!(format_idle_choice(0), "Off");
        assert_eq!(format_idle_choice(360), "6 h");
        assert_eq!(format_idle_choice(1_440), "24 h");
        assert_eq!(format_idle_choice(4_320), "3 d");
        assert_eq!(format_idle_choice(90), "90 m");
    }

    #[test]
    fn spine_work_corner_and_tooltip_distinguish_delegate_and_orchestrate() {
        use cypher_proto::{StepState, WorkKind, WorkState, WorkStep};
        let now_ms = 1_764_230_400_000_i64 + 10 * 60_000;
        let now_utc = chrono::DateTime::<Utc>::from_timestamp_millis(now_ms).unwrap();

        let make_step = |title: &str, state: StepState| WorkStep {
            id: title.into(),
            title: title.into(),
            project: None,
            detail: None,
            state,
            sessions: vec![],
            note: None,
            started_at: None,
            ended_at: None,
            session_choice: Default::default(),
        };

        // Delegate: concise elapsed or status, never redundant "0/1" or "step 1 of 1".
        let mut del = crate::test_fixtures::bot_work("w-del", "b");
        del.kind = WorkKind::Delegate;
        del.title = "Run tests".into();
        del.state = WorkState::Running;
        del.started_at = Some(now_ms - 10 * 60_000);
        del.steps = vec![make_step("Run tests", StepState::Running)];
        assert_eq!(
            spine_work_corner(&del, SpineChildStatus::Running, now_utc).as_deref(),
            Some("10m")
        );
        assert_eq!(
            spine_work_corner(&del, SpineChildStatus::AwaitingInput, now_utc).as_deref(),
            Some("Asking")
        );
        let tip = spine_work_tooltip(&del, now_ms);
        assert_eq!(tip, "Starting…");
        del.steps[0].sessions = vec!["sess-1".into()];
        let tip = spine_work_tooltip(&del, now_ms);
        assert_eq!(tip, "Running");
        assert!(!tip.contains("step 1 of 1"), "tip={tip}");
        del.steps[0].note = Some("Compiling crate".into());
        assert_eq!(spine_work_tooltip(&del, now_ms), "Compiling crate");

        del.state = WorkState::Proposed;
        del.decision = Some(cypher_proto::PlanDecision {
            approve: true,
            at: now_ms - 60_000,
        });
        assert_eq!(
            spine_work_corner(&del, SpineChildStatus::Waiting, now_utc).as_deref(),
            Some("Queued")
        );

        // Orchestrate: preserves step progress like "1/3 · 10m" / "1/3 · Asking" / "3 steps".
        let mut orch = crate::test_fixtures::bot_work("w-orch", "b");
        orch.kind = WorkKind::Orchestrate;
        orch.state = WorkState::Running;
        orch.started_at = Some(now_ms - 10 * 60_000);
        orch.steps = vec![
            make_step("Profile", StepState::Done),
            make_step("Batch queries", StepState::Running),
            make_step("Benchmark", StepState::Pending),
        ];
        assert_eq!(
            spine_work_corner(&orch, SpineChildStatus::Running, now_utc).as_deref(),
            Some("1/3 · 10m")
        );
        assert_eq!(
            spine_work_corner(&orch, SpineChildStatus::AwaitingInput, now_utc).as_deref(),
            Some("1/3 · Asking")
        );
        orch.state = WorkState::Proposed;
        orch.decision = None;
        assert_eq!(
            spine_work_corner(&orch, SpineChildStatus::AwaitingInput, now_utc).as_deref(),
            Some("3 steps")
        );
    }
}
