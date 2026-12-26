//! Parallel Topics Workspace two-zone hierarchy rules and RPC wire shapes:
//! pure, deterministic derivations shared by engine, Desktop, and iOS, pinned
//! by `protocol/vectors/workspace-topics-v1.json`.
//!
//! Two-zone layout:
//! - **Active Topics** (upper zone): up to [`OPEN_TOPICS_SOFT_CAP`] open topics
//!   with subtle 8 px colour dots from [`TOPIC_PALETTE`] and strictly shallow
//!   2-level child spines ([`topic_spine_children`]: live/unread `Work` and
//!   live topic-scoped `Routine` items only; completed & read `Work` collapses
//!   off the spine).
//! - **Workspace Base** (lower zone): aggregated **Needs you** with source
//!   topic context ([`aggregated_needs_you`]) and standing workspace routines
//!   ([`standing_routines`], [`standing_routine_is_unread`]).

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{
    BotRecords, BotRoutine, BotSegment, BotWork, ChatIndicator, NeedsYou, ReasoningLevel,
    RunOutcome, SegmentState, WorkKind, WorkState, card_title,
};

/// Soft cap on open topics shown in the Active Topics zone. Opening a topic
/// beyond this cap succeeds with a warning rather than failing.
pub const OPEN_TOPICS_SOFT_CAP: usize = 5;

/// One topic dot hue: sRGB `0xRRGGBB`, a deeper tone for light themes and a
/// lighter tone for dark themes. Used ONLY as subtle 8 px dots and source-topic
/// pings — never glowing borders or coloured frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopicHue {
    pub name: &'static str,
    pub light: u32,
    pub dark: u32,
}

/// Six refined hues ordered so consecutive topics sit far apart on the wheel.
pub const TOPIC_PALETTE: [TopicHue; 6] = [
    TopicHue {
        name: "blue",
        light: 0x2F6FEB,
        dark: 0x6EA8FF,
    },
    TopicHue {
        name: "amber",
        light: 0xC9700A,
        dark: 0xFFB454,
    },
    TopicHue {
        name: "violet",
        light: 0x8250DF,
        dark: 0xB794F6,
    },
    TopicHue {
        name: "green",
        light: 0x0F9D76,
        dark: 0x4FD6A8,
    },
    TopicHue {
        name: "rose",
        light: 0xD6336C,
        dark: 0xFF7AA8,
    },
    TopicHue {
        name: "cyan",
        light: 0x0E8FB3,
        dark: 0x56C8E8,
    },
];

/// Deterministic preferred palette index for a topic's 1-based `seq`.
pub fn topic_colour_index(seq: u32) -> usize {
    (seq.saturating_sub(1) as usize) % TOPIC_PALETTE.len()
}

/// Collision-avoiding palette indices for a list of open topic `seq`s.
/// Each topic takes [`topic_colour_index`], shifting to the next free slot
/// modulo [`TOPIC_PALETTE`] length so no two open topics share a dot colour
/// until more than 6 topics are open simultaneously (beyond 6, wraps to own).
pub fn topic_colours(seqs: &[u32]) -> Vec<usize> {
    let n = TOPIC_PALETTE.len();
    let mut taken: Vec<usize> = Vec::with_capacity(seqs.len());
    for &seq in seqs {
        let own = topic_colour_index(seq);
        let free = (0..n)
            .map(|shift| (own + shift) % n)
            .find(|ix| !taken.contains(ix))
            .unwrap_or(own);
        taken.push(free);
    }
    taken
}

/// Stable collision-avoiding dot colour map (`chat_id -> palette index`) for
/// open topics, assigned in `(seq, id)` ascending order so activity-based
/// reordering never swaps two open topics' dot colours.
pub fn open_topic_colours(open_topics: &[&BotSegment]) -> HashMap<String, usize> {
    let mut ordered: Vec<&BotSegment> = open_topics.to_vec();
    ordered.sort_by(|a, b| a.seq.cmp(&b.seq).then_with(|| a.id.cmp(&b.id)));
    let seqs: Vec<u32> = ordered.iter().map(|s| s.seq).collect();
    let colours = topic_colours(&seqs);
    ordered
        .into_iter()
        .zip(colours)
        .map(|(seg, ix)| (seg.chat_id.clone(), ix))
        .collect()
}

// ── Active Topics projection ────────────────────────────────────────────────

/// Live status of an open topic, derived from its chat's session / indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TopicStatus {
    /// A turn or coordinated work is actively running.
    Working,
    /// Waiting on the owner (question, permission prompt, or blocked goal).
    AwaitingInput,
    /// Finished (or errored) and not yet seen by the owner.
    Unread,
    /// Quiet / idle.
    #[default]
    Idle,
}

impl TopicStatus {
    pub fn of(indicator: ChatIndicator) -> Self {
        match indicator {
            ChatIndicator::Working => Self::Working,
            ChatIndicator::AwaitingInput => Self::AwaitingInput,
            ChatIndicator::Completed | ChatIndicator::Errored => Self::Unread,
            ChatIndicator::Idle => Self::Idle,
        }
    }

    /// Whether the topic is actively working or awaiting input (sorted at the
    /// top of the Active Topics zone).
    pub fn is_active(self) -> bool {
        matches!(self, Self::Working | Self::AwaitingInput)
    }

    fn sort_tier(self) -> u8 {
        match self {
            Self::AwaitingInput => 0,
            Self::Working => 1,
            Self::Unread | Self::Idle => 2,
        }
    }
}

/// Per-topic live activity snapshot fed into [`open_topics`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicActivity {
    #[serde(default)]
    pub status: TopicStatus,
    /// Most recent activity time (epoch ms). `<= 0` falls back to the segment's
    /// `last_at.unwrap_or(opened_at)`.
    #[serde(default)]
    pub last_activity_at: i64,
}

/// Soft-cap status for a workspace's open topics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenTopicsCap {
    pub open_count: usize,
    pub soft_cap: usize,
    /// `open_count >= OPEN_TOPICS_SOFT_CAP` (at or above the soft cap).
    pub reached: bool,
    /// `open_count > OPEN_TOPICS_SOFT_CAP` (strictly past the soft cap).
    pub exceeded: bool,
}

impl OpenTopicsCap {
    pub fn of(open_count: usize) -> Self {
        Self {
            open_count,
            soft_cap: OPEN_TOPICS_SOFT_CAP,
            reached: open_count >= OPEN_TOPICS_SOFT_CAP,
            exceeded: open_count > OPEN_TOPICS_SOFT_CAP,
        }
    }
}

/// Every deduplicated whole-doc `Open` topic of workspace `bot_id`, ordered by
/// `(seq, id)` ascending (uncapped).
pub fn all_open_topics<'a>(segments: &'a [BotSegment], bot_id: &str) -> Vec<&'a BotSegment> {
    let mut open: Vec<&BotSegment> = segments
        .iter()
        .filter(|s| s.bot_id == bot_id && s.state == SegmentState::Open && !s.is_range())
        .collect();
    open.sort_by(|a, b| a.seq.cmp(&b.seq).then_with(|| a.id.cmp(&b.id)));
    let mut seen = HashSet::new();
    open.retain(|s| seen.insert(s.chat_id.as_str()));
    open
}

/// Soft-cap status for workspace `bot_id`'s open topics.
pub fn open_topics_cap(segments: &[BotSegment], bot_id: &str) -> OpenTopicsCap {
    OpenTopicsCap::of(all_open_topics(segments, bot_id).len())
}

fn effective_activity(
    segment: &BotSegment,
    activity: &impl Fn(&str) -> Option<TopicActivity>,
) -> TopicActivity {
    let fallback_at = segment.last_at.unwrap_or(segment.opened_at);
    match activity(&segment.chat_id) {
        Some(mut a) => {
            if a.last_activity_at <= 0 {
                a.last_activity_at = fallback_at;
            }
            a
        }
        None => TopicActivity {
            status: TopicStatus::Idle,
            last_activity_at: fallback_at,
        },
    }
}

/// The open topics of workspace `bot_id` shown in the Active Topics zone:
/// - filters `bot_id`, `state == SegmentState::Open`, `!is_range()`;
/// - deduplicates by `chat_id` (keeping lowest `(seq, id)`);
/// - sorts `AwaitingInput`, then `Working`, then `Unread`/`Idle`, ordered by
///   most recent `last_activity_at` descending, then `seq` descending, then
///   `id` ascending;
/// - applies [`OPEN_TOPICS_SOFT_CAP`] (5), dropping lowest-priority non-primary
///   topics first so `primary_chat` is always preserved.
pub fn open_topics<'a>(
    segments: &'a [BotSegment],
    bot_id: &str,
    primary_chat: Option<&str>,
    activity: impl Fn(&str) -> Option<TopicActivity>,
) -> Vec<&'a BotSegment> {
    let mut ranked: Vec<(&BotSegment, TopicActivity)> = all_open_topics(segments, bot_id)
        .into_iter()
        .map(|seg| (seg, effective_activity(seg, &activity)))
        .collect();

    ranked.sort_by(|(a_seg, a_act), (b_seg, b_act)| {
        a_act
            .status
            .sort_tier()
            .cmp(&b_act.status.sort_tier())
            .then_with(|| b_act.last_activity_at.cmp(&a_act.last_activity_at))
            .then_with(|| b_seg.seq.cmp(&a_seg.seq))
            .then_with(|| a_seg.id.cmp(&b_seg.id))
    });

    while ranked.len() > OPEN_TOPICS_SOFT_CAP {
        let drop_ix = ranked
            .iter()
            .rposition(|(seg, _)| Some(seg.chat_id.as_str()) != primary_chat)
            .unwrap_or(ranked.len() - 1);
        ranked.remove(drop_ix);
    }

    ranked.into_iter().map(|(seg, _)| seg).collect()
}

// ── Shallow 2-level topic spine children ────────────────────────────────────

/// Kind of child row nested directly under an open topic (strictly 2 levels).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpineChildKind {
    Work,
    Routine,
}

/// Live status of a topic spine child row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpineChildStatus {
    /// Awaiting user approval (proposed plan) or input (asking session).
    AwaitingInput,
    /// Actively executing.
    Running,
    /// Approved plan waiting for a host running slot.
    Waiting,
    /// Just finished (`Done`/`Failed`/`Stopped` work, or finished routine run)
    /// and not yet seen by the owner.
    Unread,
    /// Enabled topic-scoped routine currently quiet.
    Idle,
}

/// One child item rendered directly beneath an open topic in the Active Topics
/// spine. Never nests deeper than 2 levels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicSpineChild {
    pub kind: SpineChildKind,
    pub id: String,
    pub title: String,
    pub status: SpineChildStatus,
}

fn spine_rank(kind: SpineChildKind, status: SpineChildStatus) -> u8 {
    match (kind, status) {
        (SpineChildKind::Work, SpineChildStatus::AwaitingInput) => 0,
        (SpineChildKind::Work, SpineChildStatus::Running) => 1,
        (SpineChildKind::Work, SpineChildStatus::Waiting) => 2,
        (SpineChildKind::Work, SpineChildStatus::Unread | SpineChildStatus::Idle) => 3,
        (SpineChildKind::Routine, SpineChildStatus::AwaitingInput) => 4,
        (SpineChildKind::Routine, SpineChildStatus::Running) => 5,
        (SpineChildKind::Routine, SpineChildStatus::Unread) => 6,
        (SpineChildKind::Routine, SpineChildStatus::Idle | SpineChildStatus::Waiting) => 7,
    }
}

/// Shallow 2-level child spine for one open topic (`topic_chat_id`).
///
/// Includes ONLY:
/// - `BotWork` with `work.chat_id == topic_chat_id` that is awaiting approval /
///   approved waiting / running / asking / just-finished unread (`Done`,
///   `Failed`, `Stopped` with `is_unread()`). Completed & read works and
///   cancelled works collapse off the spine.
/// - `BotRoutine` with `routine.topic_chat_id == Some(topic_chat_id)` that is
///   `enabled`, currently running, or asking.
///
/// Ordered deterministically: awaiting-input/running/waiting/unread works
/// first, then awaiting-input/running/unread/idle topic-scoped routines; ties
/// break by activity timestamp descending, then `id` ascending.
pub fn topic_spine_children(
    topic_chat_id: &str,
    works: &[BotWork],
    routines: &[BotRoutine],
    asking: impl Fn(&str) -> bool,
) -> Vec<TopicSpineChild> {
    if topic_chat_id.trim().is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<(u8, i64, TopicSpineChild)> = Vec::new();

    for work in works.iter().filter(|w| w.chat_id == topic_chat_id) {
        let is_asking = work.plan_chat_ids().into_iter().any(&asking);
        let status = match work.state {
            WorkState::Proposed => match &work.decision {
                None => Some(SpineChildStatus::AwaitingInput),
                Some(d) if d.approve => Some(if is_asking {
                    SpineChildStatus::AwaitingInput
                } else {
                    SpineChildStatus::Waiting
                }),
                Some(_) => None,
            },
            WorkState::Running => Some(if is_asking {
                SpineChildStatus::AwaitingInput
            } else {
                SpineChildStatus::Running
            }),
            WorkState::Done | WorkState::Failed | WorkState::Stopped => {
                if is_asking {
                    Some(SpineChildStatus::AwaitingInput)
                } else if work.is_unread() {
                    Some(SpineChildStatus::Unread)
                } else {
                    None
                }
            }
            WorkState::Cancelled => is_asking.then_some(SpineChildStatus::AwaitingInput),
        };
        if let Some(status) = status {
            let sort_ts = work.activity_at();
            rows.push((
                spine_rank(SpineChildKind::Work, status),
                sort_ts,
                TopicSpineChild {
                    kind: SpineChildKind::Work,
                    id: work.id.clone(),
                    title: work.title.clone(),
                    status,
                },
            ));
        }
    }

    for routine in routines
        .iter()
        .filter(|r| r.topic_chat_id.as_deref().map(str::trim) == Some(topic_chat_id))
    {
        let is_running = routine
            .last_run
            .as_ref()
            .is_some_and(|run| run.outcome == RunOutcome::Running);
        let is_asking = routine.session_ids().into_iter().any(&asking);
        if !routine.enabled && !is_running && !is_asking {
            continue;
        }
        let status = if is_asking {
            SpineChildStatus::AwaitingInput
        } else if is_running {
            SpineChildStatus::Running
        } else if routine.has_unread_run() {
            SpineChildStatus::Unread
        } else {
            SpineChildStatus::Idle
        };
        let sort_ts = routine
            .last_run
            .as_ref()
            .map(|run| run.ended_at.unwrap_or(run.at))
            .unwrap_or(routine.updated_at);
        rows.push((
            spine_rank(SpineChildKind::Routine, status),
            sort_ts,
            TopicSpineChild {
                kind: SpineChildKind::Routine,
                id: routine.id.clone(),
                title: routine.name.clone(),
                status,
            },
        ));
    }

    rows.sort_by(|(a_rank, a_ts, a_child), (b_rank, b_ts, b_child)| {
        a_rank
            .cmp(b_rank)
            .then_with(|| b_ts.cmp(a_ts))
            .then_with(|| a_child.id.cmp(&b_child.id))
    });

    rows.into_iter().map(|(_, _, child)| child).collect()
}

// ── Standing routines (Workspace Base) ──────────────────────────────────────

/// Whether a standing workspace routine should show an unread dot in the lower
/// Workspace Base `Routines` list: its last run finished (`Done` or `Failed`)
/// after `last_seen_run_at` (or `last_seen_run_at` is absent).
pub fn standing_routine_is_unread(routine: &BotRoutine) -> bool {
    routine.has_unread_run()
}

/// Standing workspace routines for `bot_id` shown in the lower Workspace Base:
/// routines with `topic_chat_id.is_none()` (or blank), PLUS safety fallback for
/// any routine whose `topic_chat_id` names a topic NOT in `open_topic_ids`
/// (e.g., an already-closed topic before `topic_chat_id` is cleared).
///
/// Ordered deterministically: running first, then unread finished runs (both
/// ordered by most recent run timestamp descending), then enabled, then
/// disabled; ties break by ASCII-lowercased name ascending, then `id` ascending.
pub fn standing_routines<'a, S: AsRef<str>>(
    routines: &'a [BotRoutine],
    bot_id: &str,
    open_topic_ids: &[S],
) -> Vec<&'a BotRoutine> {
    let mut rows: Vec<&BotRoutine> = routines
        .iter()
        .filter(|r| r.bot_id == bot_id)
        .filter(|r| {
            match r
                .topic_chat_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                None => true,
                Some(topic_id) => !open_topic_ids.iter().any(|open| open.as_ref() == topic_id),
            }
        })
        .collect();

    rows.sort_by_cached_key(|r| {
        let is_running = r
            .last_run
            .as_ref()
            .is_some_and(|run| run.outcome == RunOutcome::Running);
        let unread = standing_routine_is_unread(r);
        let rank: u8 = if is_running {
            0
        } else if unread {
            1
        } else if r.enabled {
            2
        } else {
            3
        };
        let run_ts = if rank <= 1 {
            r.last_run
                .as_ref()
                .map(|run| run.ended_at.unwrap_or(run.at))
                .unwrap_or(0)
        } else {
            0
        };
        (
            rank,
            Reverse(run_ts),
            r.name.to_ascii_lowercase(),
            r.id.clone(),
        )
    });

    rows
}

// ── Aggregated Needs you with source-topic context ──────────────────────────

/// Originating topic context for an aggregated Workspace Base **Needs you**
/// item. Open topics carry a collision-free palette index; closed topics carry
/// their `topic_chat_id` and `topic_title` with `topic_colour_index: None`;
/// workspace-wide items (standing routines, peer reviews) leave all fields
/// `None`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NeedsYouTopicContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_colour_index: Option<usize>,
}

/// One item in the workspace's aggregated **Needs you** list: direct questions
/// from any open topic plus every record-backed [`NeedsYou`] item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AggregatedNeedsYouKind {
    /// An open topic chat (or fallback primary chat) asking the owner directly.
    #[serde(rename_all = "camelCase")]
    TopicAsking { chat_id: String },
    /// An action awaiting approval (`BotApproval`).
    #[serde(rename_all = "camelCase")]
    Approval { approval_id: String },
    /// A worker or routine session asking (`NeedsYou::Asking`).
    #[serde(rename_all = "camelCase")]
    Asking {
        chat_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_id: Option<String>,
    },
    /// A proposed plan awaiting approval (`BotWork`).
    #[serde(rename_all = "camelCase")]
    Plan { work_id: String },
    /// A peer exchange answer drafted in Review mode (`BotExchange`).
    #[serde(rename_all = "camelCase")]
    Review { exchange_id: String },
}

/// One aggregated **Needs you** entry paired with its originating topic context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AggregatedNeedsYouItem {
    #[serde(flatten)]
    pub item: AggregatedNeedsYouKind,
    #[serde(flatten)]
    pub topic: NeedsYouTopicContext,
}

/// Aggregate every **Needs you** item for workspace `bot_id` (open topic chats
/// asking directly + approvals + asking worker/routine sessions + proposed
/// plans + peer reviews) and resolve each item's originating topic context
/// against `records.segments` and the open-topic palette assignment without
/// duplicating items.
pub fn aggregated_needs_you(
    records: &BotRecords,
    bot_id: &str,
    primary_chat: Option<&str>,
    asking: impl Fn(&str) -> bool,
) -> Vec<AggregatedNeedsYouItem> {
    let open = all_open_topics(&records.segments, bot_id);
    let open_colours = open_topic_colours(&open);

    // Every whole-doc segment for this workspace by chat_id (lowest (seq, id) wins).
    let mut whole_segments: Vec<&BotSegment> = records
        .segments
        .iter()
        .filter(|s| s.bot_id == bot_id && !s.is_range())
        .collect();
    whole_segments.sort_by(|a, b| a.seq.cmp(&b.seq).then_with(|| a.id.cmp(&b.id)));
    let mut segments_by_chat: HashMap<&str, &BotSegment> = HashMap::new();
    for seg in whole_segments {
        segments_by_chat.entry(seg.chat_id.as_str()).or_insert(seg);
    }

    let resolve_topic = |raw_chat_id: Option<&str>| -> NeedsYouTopicContext {
        let Some(chat_id) = raw_chat_id.map(str::trim).filter(|id| !id.is_empty()) else {
            return NeedsYouTopicContext::default();
        };
        match segments_by_chat.get(chat_id) {
            Some(seg) => NeedsYouTopicContext {
                topic_chat_id: Some(seg.chat_id.clone()),
                topic_title: Some(card_title(seg)),
                topic_colour_index: open_colours.get(seg.chat_id.as_str()).copied(),
            },
            None => NeedsYouTopicContext {
                topic_chat_id: Some(chat_id.to_string()),
                topic_title: None,
                topic_colour_index: None,
            },
        }
    };

    let work_topic = |work_id: &str| -> Option<&str> {
        records
            .work
            .iter()
            .find(|w| w.bot_id == bot_id && w.id == work_id)
            .map(|w| w.chat_id.as_str())
    };

    let routine_topic_for_session = |chat_id: &str| -> Option<&str> {
        records
            .routines
            .iter()
            .find(|r| r.bot_id == bot_id && r.session_ids().contains(&chat_id))
            .and_then(|r| r.topic_chat_id.as_deref())
    };

    let mut out = Vec::new();
    let mut seen_topic_asking: HashSet<String> = HashSet::new();

    // 1. Direct open topic chats asking (in deterministic (seq, id) order),
    // plus fallback primary_chat for workspaces without an open segment row.
    let mut direct_chats: Vec<&str> = open.iter().map(|s| s.chat_id.as_str()).collect();
    if let Some(primary) = primary_chat.map(str::trim).filter(|id| !id.is_empty())
        && !direct_chats.contains(&primary)
    {
        direct_chats.push(primary);
    }
    for chat_id in direct_chats {
        if asking(chat_id) && seen_topic_asking.insert(chat_id.to_string()) {
            out.push(AggregatedNeedsYouItem {
                item: AggregatedNeedsYouKind::TopicAsking {
                    chat_id: chat_id.to_string(),
                },
                topic: resolve_topic(Some(chat_id)),
            });
        }
    }

    // 2. Record-backed items in `BotRecords::needs_you` urgency order, deduplicated.
    let mut seen_approvals: HashSet<String> = HashSet::new();
    let mut seen_asking: HashSet<(String, Option<String>)> = HashSet::new();
    let mut seen_plans: HashSet<String> = HashSet::new();
    let mut seen_reviews: HashSet<String> = HashSet::new();

    for need in records.needs_you(bot_id, &asking) {
        match need {
            NeedsYou::Approval(approval_id) => {
                if !seen_approvals.insert(approval_id.clone()) {
                    continue;
                }
                let source_chat = records
                    .approvals
                    .iter()
                    .find(|a| a.bot_id == bot_id && a.id == approval_id)
                    .and_then(|a| {
                        a.work_id
                            .as_deref()
                            .and_then(work_topic)
                            .or_else(|| {
                                segments_by_chat
                                    .contains_key(a.thread_chat_id.as_str())
                                    .then_some(a.thread_chat_id.as_str())
                            })
                            .or_else(|| routine_topic_for_session(&a.thread_chat_id))
                    });
                out.push(AggregatedNeedsYouItem {
                    item: AggregatedNeedsYouKind::Approval { approval_id },
                    topic: resolve_topic(source_chat),
                });
            }
            NeedsYou::Asking { chat_id, work_id } => {
                if seen_topic_asking.contains(&chat_id)
                    || !seen_asking.insert((chat_id.clone(), work_id.clone()))
                {
                    continue;
                }
                let source_chat = match work_id.as_deref() {
                    Some(wid) => work_topic(wid),
                    None => routine_topic_for_session(&chat_id),
                };
                out.push(AggregatedNeedsYouItem {
                    item: AggregatedNeedsYouKind::Asking { chat_id, work_id },
                    topic: resolve_topic(source_chat),
                });
            }
            NeedsYou::Plan(work_id) => {
                if !seen_plans.insert(work_id.clone()) {
                    continue;
                }
                let source_chat = work_topic(&work_id);
                out.push(AggregatedNeedsYouItem {
                    item: AggregatedNeedsYouKind::Plan { work_id },
                    topic: resolve_topic(source_chat),
                });
            }
            NeedsYou::Review(exchange_id) => {
                if !seen_reviews.insert(exchange_id.clone()) {
                    continue;
                }
                out.push(AggregatedNeedsYouItem {
                    item: AggregatedNeedsYouKind::Review { exchange_id },
                    topic: NeedsYouTopicContext::default(),
                });
            }
        }
    }

    out
}

// ── Topic-grouped Work history & global All Work (docs/design/work-v2.md) ───

/// One Topic paired with its spawned Work deliverables for Topic-grouped Work
/// history (docs/design/work-v2.md §2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicWorkGroup {
    pub topic_chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_colour_index: Option<usize>,
    pub topic_open: bool,
    pub work_ids: Vec<String>,
    pub latest_work_at: i64,
}

/// One Work item in the global "All Work" history view paired with its
/// originating parent Topic context (docs/design/work-v2.md §2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkHistoryEntry {
    pub work_id: String,
    pub kind: WorkKind,
    pub state: WorkState,
    pub topic_chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_colour_index: Option<usize>,
    pub topic_open: bool,
    pub activity_at: i64,
}

fn whole_segments_by_chat<'a>(
    segments: &'a [BotSegment],
    bot_id: &str,
) -> HashMap<&'a str, &'a BotSegment> {
    let mut whole: Vec<&BotSegment> = segments
        .iter()
        .filter(|s| s.bot_id == bot_id && !s.is_range())
        .collect();
    whole.sort_by(|a, b| a.seq.cmp(&b.seq).then_with(|| a.id.cmp(&b.id)));
    let mut by_chat: HashMap<&str, &BotSegment> = HashMap::new();
    for seg in whole {
        by_chat.entry(seg.chat_id.as_str()).or_insert(seg);
    }
    by_chat
}

fn work_matches_query(work: &BotWork, topic_title: Option<&str>, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let has = |text: &str| text.to_ascii_lowercase().contains(needle);
    has(&work.title)
        || work.summary.as_deref().is_some_and(has)
        || has(&work.instruction)
        || work.result.as_deref().is_some_and(has)
        || work.steps.iter().any(|step| has(&step.title))
        || topic_title.is_some_and(has)
}

/// Non-cancelled Work deliverables spawned from one Topic (`topic_chat_id`),
/// ordered by most recent [`BotWork::activity_at`] descending then `id`
/// ascending.
pub fn topic_works<'a>(
    works: &'a [BotWork],
    bot_id: &str,
    topic_chat_id: &str,
) -> Vec<&'a BotWork> {
    let topic_chat_id = topic_chat_id.trim();
    if topic_chat_id.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<&BotWork> = works
        .iter()
        .filter(|w| {
            w.bot_id == bot_id && w.chat_id == topic_chat_id && w.state != WorkState::Cancelled
        })
        .collect();
    rows.sort_by(|a, b| {
        b.activity_at()
            .cmp(&a.activity_at())
            .then_with(|| a.id.cmp(&b.id))
    });
    rows
}

/// Group a workspace's Work deliverables under their originating Topic for the
/// Topic-grouped History view (docs/design/work-v2.md §2.1).
///
/// - Filters `w.bot_id == bot_id`, skips `WorkState::Cancelled` unless
///   `include_cancelled`, skips blank `chat_id`, and filters by `query`
///   (case-insensitive match against work title/summary/instruction/result/step
///   titles or parent topic title).
/// - Within each Topic group, `work_ids` are ordered by `activity_at`
///   descending then `id` ascending.
/// - Groups are ordered by `latest_work_at` descending, open Topics ahead of
///   closed on ties, then `topic_chat_id` ascending.
pub fn topic_work_groups(
    works: &[BotWork],
    segments: &[BotSegment],
    bot_id: &str,
    query: &str,
    include_cancelled: bool,
) -> Vec<TopicWorkGroup> {
    let needle = query.trim().to_ascii_lowercase();
    let open = all_open_topics(segments, bot_id);
    let open_colours = open_topic_colours(&open);
    let by_chat = whole_segments_by_chat(segments, bot_id);

    let mut grouped: HashMap<&str, Vec<&BotWork>> = HashMap::new();
    for work in works.iter().filter(|w| {
        w.bot_id == bot_id
            && (include_cancelled || w.state != WorkState::Cancelled)
            && !w.chat_id.trim().is_empty()
    }) {
        let seg = by_chat.get(work.chat_id.as_str()).copied();
        let topic_title = seg.map(card_title);
        if !work_matches_query(work, topic_title.as_deref(), &needle) {
            continue;
        }
        grouped.entry(work.chat_id.as_str()).or_default().push(work);
    }

    let mut groups: Vec<TopicWorkGroup> = grouped
        .into_iter()
        .map(|(chat_id, mut items)| {
            items.sort_by(|a, b| {
                b.activity_at()
                    .cmp(&a.activity_at())
                    .then_with(|| a.id.cmp(&b.id))
            });
            let latest_work_at = items[0].activity_at();
            let seg = by_chat.get(chat_id).copied();
            TopicWorkGroup {
                topic_chat_id: chat_id.to_string(),
                segment_id: seg.map(|s| s.id.clone()),
                topic_title: seg.map(card_title),
                topic_colour_index: seg.and_then(|s| open_colours.get(s.chat_id.as_str()).copied()),
                topic_open: seg.is_some_and(|s| s.state == SegmentState::Open),
                work_ids: items.into_iter().map(|w| w.id.clone()).collect(),
                latest_work_at,
            }
        })
        .collect();

    groups.sort_by(|a, b| {
        b.latest_work_at
            .cmp(&a.latest_work_at)
            .then_with(|| b.topic_open.cmp(&a.topic_open))
            .then_with(|| a.topic_chat_id.cmp(&b.topic_chat_id))
    });
    groups
}

/// Global flat "All Work" view across every Topic of workspace `bot_id`, each
/// row carrying its parent Topic context (docs/design/work-v2.md §2.1).
///
/// Ordered by `activity_at` descending then `work_id` ascending.
pub fn all_work_entries(
    works: &[BotWork],
    segments: &[BotSegment],
    bot_id: &str,
    query: &str,
    include_cancelled: bool,
) -> Vec<WorkHistoryEntry> {
    let needle = query.trim().to_ascii_lowercase();
    let open = all_open_topics(segments, bot_id);
    let open_colours = open_topic_colours(&open);
    let by_chat = whole_segments_by_chat(segments, bot_id);

    let mut entries: Vec<WorkHistoryEntry> = works
        .iter()
        .filter(|w| {
            w.bot_id == bot_id
                && (include_cancelled || w.state != WorkState::Cancelled)
                && !w.chat_id.trim().is_empty()
        })
        .filter_map(|work| {
            let seg = by_chat.get(work.chat_id.as_str()).copied();
            let topic_title = seg.map(card_title);
            if !work_matches_query(work, topic_title.as_deref(), &needle) {
                return None;
            }
            Some(WorkHistoryEntry {
                work_id: work.id.clone(),
                kind: work.kind,
                state: work.state,
                topic_chat_id: work.chat_id.clone(),
                segment_id: seg.map(|s| s.id.clone()),
                topic_title,
                topic_colour_index: seg.and_then(|s| open_colours.get(s.chat_id.as_str()).copied()),
                topic_open: seg.is_some_and(|s| s.state == SegmentState::Open),
                activity_at: work.activity_at(),
            })
        })
        .collect();

    entries.sort_by(|a, b| {
        b.activity_at
            .cmp(&a.activity_at)
            .then_with(|| a.work_id.cmp(&b.work_id))
    });
    entries
}

// ── Parallel topic RPC wire shapes ──────────────────────────────────────────

/// `OpenWorkspaceTopic` request parameters (forwardable via `targetDeviceId`
/// to the workspace's host device).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenWorkspaceTopicRequest {
    pub bot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Optional routine id seeding this topic (e.g. "Start topic from routine").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_routine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ReasoningLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
}

/// `OpenWorkspaceTopic` reply from the workspace's host device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenWorkspaceTopicReply {
    pub segment: BotSegment,
    pub chat_id: String,
    /// Number of open topics in the workspace after creating this topic.
    #[serde(default)]
    pub open_topic_count: usize,
    /// Non-blocking soft-cap notice when `open_topic_count > OPEN_TOPICS_SOFT_CAP`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_cap_warning: Option<String>,
}

/// `ArchiveWorkspaceTopic` request parameters (forwardable via `targetDeviceId`
/// to the workspace's host device).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchiveWorkspaceTopicRequest {
    pub bot_id: String,
    pub chat_id: String,
}

/// `ArchiveWorkspaceTopic` reply from the workspace's host device.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveWorkspaceTopicReply {
    pub closed_chat_id: String,
    /// Topic-scoped routines promoted to standing workspace routines
    /// (`topicChatId` cleared) when the topic closed.
    #[serde(default)]
    pub promoted_routine_ids: Vec<String>,
    /// The workspace's active primary topic chat after archiving (`None` when
    /// no open topic remains).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_chat_id: Option<String>,
}

/// `FocusWorkspaceTopic` request parameters (forwardable via `targetDeviceId`
/// to the workspace's host device).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusWorkspaceTopicRequest {
    pub bot_id: String,
    pub chat_id: String,
}

/// `FocusWorkspaceTopic` reply from the workspace's host device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusWorkspaceTopicReply {
    pub primary_chat_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RoutineScope, SaveRoutineParams, Schedule};
    use serde_json::json;

    #[test]
    fn palette_and_colour_helpers_stay_within_bounds() {
        assert_eq!(OPEN_TOPICS_SOFT_CAP, 5);
        assert_eq!(TOPIC_PALETTE.len(), 6);
        assert_eq!(topic_colour_index(0), 0);
        assert_eq!(topic_colour_index(1), 0);
        assert_eq!(topic_colour_index(6), 5);
        assert_eq!(topic_colour_index(7), 0);
        assert_eq!(topic_colours(&[1, 2, 3, 4, 5, 6]), [0, 1, 2, 3, 4, 5]);
        assert_eq!(topic_colours(&[2, 8, 14]), [1, 2, 3]);
    }

    #[test]
    fn topic_status_maps_chat_indicators() {
        assert_eq!(
            TopicStatus::of(ChatIndicator::Working),
            TopicStatus::Working
        );
        assert_eq!(
            TopicStatus::of(ChatIndicator::AwaitingInput),
            TopicStatus::AwaitingInput
        );
        assert_eq!(
            TopicStatus::of(ChatIndicator::Completed),
            TopicStatus::Unread
        );
        assert_eq!(TopicStatus::of(ChatIndicator::Errored), TopicStatus::Unread);
        assert_eq!(TopicStatus::of(ChatIndicator::Idle), TopicStatus::Idle);
        assert!(TopicStatus::Working.is_active());
        assert!(TopicStatus::AwaitingInput.is_active());
        assert!(!TopicStatus::Unread.is_active());
        assert!(!TopicStatus::Idle.is_active());
    }

    #[test]
    fn open_topic_colours_are_stable_under_activity_reordering() {
        let segs: Vec<BotSegment> = [
            json!({"id": "c8", "botId": "b", "chatId": "c8", "seq": 8, "state": "open", "openedAt": 20}),
            json!({"id": "c2", "botId": "b", "chatId": "c2", "seq": 2, "state": "open", "openedAt": 10}),
        ]
        .into_iter()
        .map(|v| serde_json::from_value(v).unwrap())
        .collect();
        let refs_ab: Vec<&BotSegment> = vec![&segs[0], &segs[1]];
        let refs_ba: Vec<&BotSegment> = vec![&segs[1], &segs[0]];
        let map_ab = open_topic_colours(&refs_ab);
        let map_ba = open_topic_colours(&refs_ba);
        assert_eq!(map_ab, map_ba);
        assert_eq!(map_ab.get("c2"), Some(&1));
        assert_eq!(map_ab.get("c8"), Some(&2));
    }

    #[test]
    fn legacy_routine_and_work_and_segment_deserialize_cleanly() {
        let old_routine: BotRoutine = serde_json::from_value(json!({
            "id": "r1",
            "botId": "b1",
            "name": "Daily brief",
            "prompt": "Summarize status",
            "createdAt": 100,
            "updatedAt": 100
        }))
        .unwrap();
        assert_eq!(old_routine.topic_chat_id, None);
        assert_eq!(old_routine.last_seen_run_at, None);
        assert_eq!(old_routine.scope(), RoutineScope::Workspace);
        assert!(!standing_routine_is_unread(&old_routine));
        let wire_routine = serde_json::to_value(&old_routine).unwrap();
        assert!(wire_routine.get("topicChatId").is_none());
        assert!(wire_routine.get("lastSeenRunAt").is_none());

        let old_work: BotWork = serde_json::from_value(json!({
            "id": "w1",
            "botId": "b1",
            "title": "Fix bug",
            "chatId": "c1",
            "createdAt": 100
        }))
        .unwrap();
        assert_eq!(old_work.last_seen_at, None);
        assert!(!old_work.is_unread());
        assert!(
            serde_json::to_value(&old_work)
                .unwrap()
                .get("lastSeenAt")
                .is_none()
        );
        assert!(BotWork::OWNER_FIELDS.contains(&"lastSeenAt"));
        assert!(BotRoutine::OWNER_OPTIONAL_FIELDS.contains(&"topicChatId"));
        assert!(BotRoutine::OWNER_CONTROL_FIELDS.contains(&"lastSeenRunAt"));

        let old_seg: BotSegment = serde_json::from_value(json!({
            "id": "c1",
            "botId": "b1",
            "chatId": "c1",
            "seq": 1,
            "state": "open",
            "openedAt": 100
        }))
        .unwrap();
        assert_eq!(old_seg.worktree_path, None);
        assert!(
            serde_json::to_value(&old_seg)
                .unwrap()
                .get("worktreePath")
                .is_none()
        );
    }

    #[test]
    fn save_routine_params_accept_scope_and_topic_chat_id() {
        let params: SaveRoutineParams = serde_json::from_value(json!({
            "name": "Watch CI",
            "prompt": "Check CI every hour",
            "schedule": { "kind": "interval", "minutes": 60 },
            "topic_chat_id": "c1",
            "scope": "topic",
            "write_memory": true
        }))
        .unwrap();
        assert_eq!(params.topic_chat_id.as_deref(), Some("c1"));
        assert_eq!(params.scope, Some(RoutineScope::Topic));
        assert_eq!(params.write_notes, Some(true));
        assert_eq!(params.schedule, Schedule::Interval { minutes: 60 });

        let camel: SaveRoutineParams = serde_json::from_value(json!({
            "name": "Digest",
            "prompt": "Morning summary",
            "schedule": { "kind": "manual" },
            "topicChatId": "c2",
            "scope": "workspace",
            "writeNotes": false,
            "workDirectly": true
        }))
        .unwrap();
        assert_eq!(camel.topic_chat_id.as_deref(), Some("c2"));
        assert_eq!(camel.scope, Some(RoutineScope::Workspace));
        assert_eq!(camel.write_notes, Some(false));
        assert_eq!(camel.work_directly, Some(true));
    }

    #[test]
    fn parallel_topic_rpc_wire_shapes_round_trip() {
        let open_min: OpenWorkspaceTopicRequest =
            serde_json::from_value(json!({ "botId": "b1" })).unwrap();
        assert_eq!(
            serde_json::to_value(&open_min).unwrap(),
            json!({ "botId": "b1" })
        );
        assert!(
            serde_json::from_value::<OpenWorkspaceTopicRequest>(json!({
                "botId": "b1",
                "unknown": 1
            }))
            .is_err()
        );

        let open_full = OpenWorkspaceTopicRequest {
            bot_id: "b1".into(),
            title: Some("Auth refactor".into()),
            prompt: Some("Start auditing tokens".into()),
            from_routine_id: Some("r1".into()),
            model: Some("openai/gpt-5.4".into()),
            thinking: Some(ReasoningLevel::High),
            fast: Some(true),
        };
        let encoded = serde_json::to_value(&open_full).unwrap();
        assert_eq!(encoded["fromRoutineId"], "r1");
        assert_eq!(encoded["thinking"], "high");
        assert_eq!(
            serde_json::from_value::<OpenWorkspaceTopicRequest>(encoded).unwrap(),
            open_full
        );

        let seg: BotSegment = serde_json::from_value(json!({
            "id": "c2",
            "botId": "b1",
            "chatId": "c2",
            "seq": 2,
            "state": "open",
            "openedAt": 200,
            "worktreePath": "/tmp/wt-c2"
        }))
        .unwrap();
        let open_reply = OpenWorkspaceTopicReply {
            segment: seg,
            chat_id: "c2".into(),
            open_topic_count: 5,
            soft_cap_warning: Some("5 open topics active".into()),
        };
        let encoded = serde_json::to_value(&open_reply).unwrap();
        assert_eq!(encoded["openTopicCount"], 5);
        assert_eq!(encoded["segment"]["worktreePath"], "/tmp/wt-c2");
        assert_eq!(
            serde_json::from_value::<OpenWorkspaceTopicReply>(encoded).unwrap(),
            open_reply
        );

        let archive_req = ArchiveWorkspaceTopicRequest {
            bot_id: "b1".into(),
            chat_id: "c2".into(),
        };
        assert_eq!(
            serde_json::from_value::<ArchiveWorkspaceTopicRequest>(
                serde_json::to_value(&archive_req).unwrap()
            )
            .unwrap(),
            archive_req
        );
        let archive_reply = ArchiveWorkspaceTopicReply {
            closed_chat_id: "c2".into(),
            promoted_routine_ids: vec!["r1".into(), "r2".into()],
            primary_chat_id: Some("c1".into()),
        };
        let encoded = serde_json::to_value(&archive_reply).unwrap();
        assert_eq!(encoded["promotedRoutineIds"], json!(["r1", "r2"]));
        assert_eq!(encoded["primaryChatId"], "c1");
        assert_eq!(
            serde_json::from_value::<ArchiveWorkspaceTopicReply>(encoded).unwrap(),
            archive_reply
        );

        let focus_req = FocusWorkspaceTopicRequest {
            bot_id: "b1".into(),
            chat_id: "c1".into(),
        };
        assert_eq!(
            serde_json::from_value::<FocusWorkspaceTopicRequest>(
                serde_json::to_value(&focus_req).unwrap()
            )
            .unwrap(),
            focus_req
        );
        let focus_reply = FocusWorkspaceTopicReply {
            primary_chat_id: "c1".into(),
        };
        assert_eq!(
            serde_json::from_value::<FocusWorkspaceTopicReply>(
                serde_json::to_value(&focus_reply).unwrap()
            )
            .unwrap(),
            focus_reply
        );
    }
}
