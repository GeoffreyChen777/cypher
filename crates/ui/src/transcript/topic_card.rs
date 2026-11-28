//! A workspace chat's earlier topics in its transcript
//! (docs/design/workspace-segments.md §8.2): above the current topic's
//! first message, one folded card per earlier topic (oldest at the top) and
//! a divider before each topic after the first. They come from the
//! `botSegments` rows alone, so they show with no earlier doc loaded; a
//! card's **Show conversation** asks the shell to open that topic (loaded
//! then, read-only, in the detail panel).
//!
//! The current topic's opening post (`BotPost::Topic`) draws nothing: the
//! divider stands in for its text, which is for shipped clients.
//!
//! Neutral ink only: no accent colour for cards, dividers or counts.

use super::*;

use chrono::TimeZone;
use cypher_proto::{
    Bot, BotDecision, BotSegment, SegmentReason, SummaryState, TimelineItem, card_title,
    segments_of, timeline,
};

/// What leads the current topic's rows: an earlier topic's card, or the
/// divider before a topic.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TopicLead {
    Card(TopicCard),
    Divider(TopicDivider),
}

/// An earlier topic, folded (§8.2 "Folded card").
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TopicCard {
    pub segment_id: String,
    /// The doc that holds it (a legacy range's is the old chat).
    pub chat_id: String,
    pub title: String,
    /// "27 Nov 08:40–22:05".
    pub when: String,
    /// "120 messages", when the row counts them.
    pub size: Option<String>,
    pub summary: Option<String>,
    /// Its close pass is queued or running.
    pub summarizing: bool,
    /// The summary is the engine's fallback: "Summarize again" is offered.
    pub fallback: bool,
    /// Decisions recorded in it.
    pub decisions: usize,
}

/// The hairline before a topic (§8.2 "Divider").
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TopicDivider {
    pub segment_id: String,
    /// "New topic · Thu 28 Nov, 09:12".
    pub label: String,
    /// "after 7 h quiet", "the last one grew long", "you started it".
    pub reason: Option<String>,
    /// The chat whose frozen digest "What the agent started with" shows:
    /// a whole-doc topic's (a legacy range has none).
    pub digest_chat: Option<String>,
}

/// "N min", "N h", "N days": a quiet stretch, in its largest unit.
pub fn quiet_words(ms: i64) -> String {
    let minutes = (ms / 60_000).max(1);
    if minutes < 60 {
        format!("{minutes} min")
    } else if minutes < 48 * 60 {
        format!("{} h", minutes / 60)
    } else {
        format!("{} days", minutes / (24 * 60))
    }
}

/// Why a topic started, in a few words, for its divider. `prev` is the
/// topic before it (the gap of an idle start is measured from its last
/// entry).
pub fn divider_reason(segment: &BotSegment, prev: Option<&BotSegment>) -> Option<String> {
    let gap = || {
        prev.and_then(|p| p.last_at.or(p.closed_at))
            .filter(|last| segment.opened_at > *last)
            .map(|last| format!("after {} quiet", quiet_words(segment.opened_at - last)))
    };
    match segment.reason {
        SegmentReason::Idle => Some(gap().unwrap_or_else(|| "after a quiet stretch".into())),
        SegmentReason::Size => Some("the last one grew long".into()),
        SegmentReason::Owner => Some("you started it".into()),
        // Ranges of the old chat are cut at its quiet stretches.
        SegmentReason::Migration => gap(),
        SegmentReason::First | SegmentReason::Unknown => None,
    }
}

fn local<Tz: TimeZone>(ms: i64, tz: &Tz) -> Option<chrono::DateTime<Tz>> {
    chrono::DateTime::from_timestamp_millis(ms).map(|at| at.with_timezone(tz))
}

/// A topic's span: "27 Nov 08:40–22:05" within a day, "26–27 Nov" within
/// a month, "30 Nov – 2 Dec" across months, "27 Nov 08:40" for one time.
pub fn topic_when<Tz: TimeZone>(first: i64, last: Option<i64>, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let Some(from) = local(first, tz) else {
        return String::new();
    };
    let to = last
        .filter(|last| *last > first)
        .and_then(|ms| local(ms, tz));
    let Some(to) = to else {
        return from.format("%-d %b %H:%M").to_string();
    };
    if from.date_naive() == to.date_naive() {
        format!("{}–{}", from.format("%-d %b %H:%M"), to.format("%H:%M"))
    } else if from.format("%Y-%m").to_string() == to.format("%Y-%m").to_string() {
        format!("{}–{}", from.format("%-d"), to.format("%-d %b"))
    } else {
        format!("{} – {}", from.format("%-d %b"), to.format("%-d %b"))
    }
}

/// "New topic · Thu 28 Nov, 09:12".
pub fn divider_label<Tz: TimeZone>(at: i64, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match local(at, tz) {
        Some(at) => format!("New topic · {}", at.format("%a %-d %b, %H:%M")),
        None => "New topic".into(),
    }
}

/// A topic's card from its row.
pub fn topic_card<Tz: TimeZone>(
    segment: &BotSegment,
    decisions: &[BotDecision],
    tz: &Tz,
) -> TopicCard
where
    Tz::Offset: std::fmt::Display,
{
    let first = segment.first_at.unwrap_or(segment.opened_at);
    let last = segment.last_at.or(segment.closed_at);
    let size = (segment.entries > 0).then(|| match segment.entries {
        1 => "1 message".to_string(),
        n => format!("{n} messages"),
    });
    let summary = segment
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    TopicCard {
        segment_id: segment.id.clone(),
        chat_id: segment.chat_id.clone(),
        title: single_line(&card_title(segment)),
        when: topic_when(first, last, tz),
        size,
        summary,
        summarizing: matches!(
            segment.summary_state,
            SummaryState::Pending | SummaryState::Running
        ),
        fallback: segment.summary_state == SummaryState::Fallback,
        decisions: decisions
            .iter()
            .filter(|d| d.bot_id == segment.bot_id && d.segment_id == segment.id)
            .count(),
    }
}

/// What leads `bot`'s current topic ([`timeline`] without its `Current`).
/// `current_post` is the current doc's opening post (its time and reason),
/// which names the last divider while the current topic's row is on its
/// way. No earlier topics: nothing.
pub fn topic_lead<Tz: TimeZone>(
    bot: &Bot,
    segments: &[BotSegment],
    decisions: &[BotDecision],
    current_post: Option<(i64, SegmentReason)>,
    tz: &Tz,
) -> Vec<TopicLead>
where
    Tz::Offset: std::fmt::Display,
{
    let mine = segments_of(segments, &bot.id);
    let prev_of = |id: &str| -> Option<&BotSegment> {
        match mine.iter().position(|s| s.id == id) {
            Some(ix) => ix.checked_sub(1).map(|ix| mine[ix]),
            // The current topic without a row yet: after the last one.
            None => mine.iter().rev().find(|s| s.id != bot.chat_id).copied(),
        }
    };
    let mut lead = Vec::new();
    for item in timeline(bot, segments) {
        match item {
            TimelineItem::Card(id) => {
                if let Some(segment) = mine.iter().find(|s| s.id == id) {
                    lead.push(TopicLead::Card(topic_card(segment, decisions, tz)));
                }
            }
            TimelineItem::Divider(id) => {
                let segment = mine.iter().find(|s| s.id == id).copied();
                let prev = prev_of(&id);
                let (at, reason) = match (segment, current_post) {
                    (Some(segment), _) => (segment.opened_at, divider_reason(segment, prev)),
                    (None, Some((at, reason))) => {
                        let stand_in = BotSegment {
                            id: id.clone(),
                            bot_id: bot.id.clone(),
                            chat_id: id.clone(),
                            seq: 0,
                            state: Default::default(),
                            reason,
                            opened_at: at,
                            closed_at: None,
                            range: None,
                            first_at: None,
                            last_at: None,
                            entries: 0,
                            owner_messages: 0,
                            bytes: 0,
                            title: None,
                            summary: None,
                            summary_state: Default::default(),
                            pass: None,
                            seal: None,
                            prev: None,
                            next: None,
                        };
                        (at, divider_reason(&stand_in, prev))
                    }
                    (None, None) => (0, None),
                };
                let digest_chat = match segment {
                    Some(segment) if segment.is_range() => None,
                    Some(segment) => Some(segment.chat_id.clone()),
                    None => Some(id.clone()),
                };
                lead.push(TopicLead::Divider(TopicDivider {
                    segment_id: id,
                    label: if at > 0 {
                        divider_label(at, tz)
                    } else {
                        "New topic".into()
                    },
                    reason,
                    digest_chat,
                }));
            }
            TimelineItem::Current(_) => {}
        }
    }
    lead
}

/// The current doc's opening post: its time and why the topic started.
pub fn opening_post(
    entries: &[SessionMessageEntry],
    chat_id: &str,
) -> Option<(i64, SegmentReason)> {
    entries.iter().take(4).find_map(|entry| {
        entry.parts.iter().find_map(|part| match part {
            MessagePart::Post {
                from:
                    cypher_proto::BotPost::Topic {
                        segment_id, reason, ..
                    },
                ..
            } if segment_id == chat_id => Some((entry.created_at, *reason)),
            _ => None,
        })
    })
}

/// Whether a post part draws nothing: a topic's opening post (its divider
/// stands in for it).
pub(super) fn is_topic_post(from: &cypher_proto::BotPost) -> bool {
    matches!(from, cypher_proto::BotPost::Topic { .. })
}

/// The frozen digest a divider's "What the agent started with" shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopicDigest {
    Loading,
    /// `None`: the topic's host has no digest for it.
    Text(Option<String>),
    Failed(String),
}

/// The transcript's own topic state: which cards show their whole summary,
/// which dividers their digest, and the digests fetched.
#[derive(Default)]
pub(super) struct TopicUi {
    open_summaries: std::collections::HashSet<String>,
    open_digests: std::collections::HashSet<String>,
    digests: HashMap<String, TopicDigest>,
    /// A search hit or a decision's link to land on once its entry's rows
    /// exist: the entry id and the words to highlight.
    pub(super) reveal: Option<(String, Option<String>)>,
    /// A legacy range: only entries from `from` to `to` (ids, inclusive).
    pub(super) range: Option<(String, String)>,
}

impl TopicUi {
    fn key(&self, lead: &TopicLead) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(lead, &mut hasher);
        match lead {
            TopicLead::Card(card) => {
                self.open_summaries
                    .contains(&card.segment_id)
                    .hash(&mut hasher);
            }
            TopicLead::Divider(divider) => {
                let open = self.open_digests.contains(&divider.segment_id);
                open.hash(&mut hasher);
                if open {
                    format!(
                        "{:?}",
                        divider
                            .digest_chat
                            .as_ref()
                            .and_then(|chat| self.digests.get(chat))
                    )
                    .hash(&mut hasher);
                }
            }
        }
        std::hash::Hasher::finish(&hasher)
    }
}

use std::hash::Hash as _;

/// The rows [`TopicLead`] items draw: one each, ahead of the current topic.
pub(super) fn lead_rows(lead: &[TopicLead], ui: &TopicUi) -> Vec<Row> {
    lead.iter()
        .map(|item| {
            let id: SharedString = match item {
                TopicLead::Card(card) => format!("topic-card:{}", card.segment_id),
                TopicLead::Divider(divider) => format!("topic-divider:{}", divider.segment_id),
            }
            .into();
            Row {
                id: id.clone(),
                version: ui.key(item),
                turn_start: true,
                kind: RowKind::Topic(Arc::new(item.clone())),
                entry_id: id,
                role: MessageRole::System,
                timestamp: None,
                answered: None,
                translation: None,
            }
        })
        .collect()
}

/// `entries` from `from` to `to` (entry ids, inclusive): a legacy range of
/// an old chat. An id the doc doesn't have yet keeps the rest out (its rows
/// are still on their way), never the whole doc in.
pub fn range_entries(
    entries: &[SessionMessageEntry],
    from: &str,
    to: &str,
) -> Vec<SessionMessageEntry> {
    let Some(start) = entries.iter().position(|e| e.id == from) else {
        return Vec::new();
    };
    let end = entries[start..]
        .iter()
        .position(|e| e.id == to)
        .map_or(entries.len(), |ix| start + ix + 1);
    entries[start..end].to_vec()
}

impl Transcript {
    /// The topic lead of the chat this transcript shows: earlier topics'
    /// cards when it is a workspace's current topic.
    pub(super) fn topic_lead_of(state: &AppState) -> Vec<TopicLead> {
        let Some(chat_id) = state.selected_chat.as_deref() else {
            return Vec::new();
        };
        let Some(bot) = state.bots.iter().find(|b| b.chat_id == chat_id) else {
            return Vec::new();
        };
        let records = &state.bot_records;
        if !records.segments.iter().any(|s| s.bot_id == bot.id) {
            return Vec::new();
        }
        topic_lead(
            bot,
            &records.segments,
            &records.decisions,
            opening_post(&state.transcript, chat_id),
            &chrono::Local,
        )
    }

    /// Show only a legacy range's entries (`None`: the whole doc).
    pub fn set_entry_range(&mut self, range: Option<(String, String)>, cx: &mut Context<Self>) {
        if self.topics.range == range {
            return;
        }
        self.topics.range = range;
        self.synced_revision = None;
        self.sync(cx);
    }

    /// Scroll to `entry_id` once its rows exist (a search hit, a decision's
    /// message), highlighting `words` with the find highlight.
    pub fn reveal_entry(&mut self, entry_id: &str, words: Option<&str>, cx: &mut Context<Self>) {
        self.topics.reveal = Some((
            entry_id.to_string(),
            words
                .map(str::trim)
                .filter(|w| !w.is_empty())
                .map(str::to_owned),
        ));
        self.try_reveal(cx);
    }

    /// Land a pending [`Self::reveal_entry`] when its entry is in the rows.
    pub(super) fn try_reveal(&mut self, cx: &mut Context<Self>) {
        let Some(ix) = self.topics.reveal.as_ref().and_then(|(entry, _)| {
            self.rows
                .iter()
                .position(|row| row.entry_id.as_ref() == entry)
        }) else {
            return;
        };
        let Some((_, words)) = self.topics.reveal.take() else {
            return;
        };
        if let Some(words) = words {
            self.open_find(cx);
            if let Some(find) = &mut self.find {
                find.query = words;
                find.memo.clear();
                find.active = 0;
            }
            self.reindex_find();
            if let Some(find) = &mut self.find {
                let at = find.prefix.get(ix).copied().unwrap_or(0) as usize;
                if at < find.total() {
                    find.active = at;
                }
            }
        }
        // An explicit move: let go of the bottom pin and any own-turn hold.
        self.pinned = false;
        self.own_turn = None;
        self.own_turn_kick = false;
        self.own_turn_last_tick = None;
        self.spring.reset();
        self.spring_last_tick = None;
        self.spring_settled_at = None;
        self.spring_kick = false;
        self.list.scroll_to(ListOffset {
            item_ix: ix,
            offset_in_item: px(0.0),
        });
        let inset = if self.embedded {
            EMBEDDED_TOP_INSET_PX
        } else {
            OWN_SEND_TOP_INSET_PX
        };
        self.list.scroll_by(px(-inset));
        cx.notify();
    }

    /// The digest the shell fetched for `chat_id` (`GetTopicDigest`).
    pub fn set_topic_digest(&mut self, chat_id: &str, digest: TopicDigest, cx: &mut Context<Self>) {
        self.topics.digests.insert(chat_id.to_string(), digest);
        self.synced_revision = None;
        self.sync(cx);
    }

    fn toggle_summary(&mut self, segment_id: &str, cx: &mut Context<Self>) {
        if !self.topics.open_summaries.remove(segment_id) {
            self.topics.open_summaries.insert(segment_id.to_string());
        }
        self.synced_revision = None;
        self.sync(cx);
    }

    fn toggle_digest(&mut self, divider: &TopicDivider, cx: &mut Context<Self>) {
        let opening = !self.topics.open_digests.remove(&divider.segment_id);
        if opening {
            self.topics.open_digests.insert(divider.segment_id.clone());
            if let Some(chat) = &divider.digest_chat
                && !matches!(
                    self.topics.digests.get(chat),
                    Some(TopicDigest::Text(_) | TopicDigest::Loading)
                )
            {
                self.topics
                    .digests
                    .insert(chat.clone(), TopicDigest::Loading);
                cx.emit(TranscriptEvent::TopicDigest {
                    chat_id: chat.clone(),
                });
            }
        }
        self.synced_revision = None;
        self.sync(cx);
    }

    /// A [`RowKind::Topic`] row.
    pub(super) fn render_topic(
        &mut self,
        row_id: &SharedString,
        lead: &TopicLead,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match lead {
            TopicLead::Card(card) => self.render_topic_card(row_id, card, theme, cx),
            TopicLead::Divider(divider) => self.render_topic_divider(row_id, divider, theme, cx),
        }
    }

    fn render_topic_card(
        &mut self,
        row_id: &SharedString,
        card: &TopicCard,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.topics.open_summaries.contains(&card.segment_id);
        let mut facts = vec![card.when.clone()];
        facts.extend(card.size.clone());
        let facts = facts
            .into_iter()
            .filter(|f| !f.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let summary_key: SharedString = format!("{row_id}-summary").into();
        let summary = match (&card.summary, card.summarizing) {
            (Some(text), _) => {
                let segment = card.segment_id.clone();
                Some(
                    div()
                        .id(summary_key.clone())
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .text_color(theme.text_muted)
                        .when(!open, |el| el.line_clamp(3))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.toggle_summary(&segment, cx)),
                        )
                        .child(SharedString::from(text.clone()))
                        .into_any_element(),
                )
            }
            (None, true) => Some(
                div()
                    .text_size(px(12.5))
                    .text_color(theme.text_faint)
                    .child("Summarizing…")
                    .into_any_element(),
            ),
            (None, false) => None,
        };
        let link = |key: String, label: String, theme: &Theme| {
            let key: SharedString = key.into();
            div()
                .id(key.clone())
                .flex_none()
                .h(px(24.0))
                .px(px(8.0))
                .rounded(px(7.0))
                .flex()
                .items_center()
                .cursor_pointer()
                .text_size(px(12.0))
                .text_color(motion::hover_blend(&key, theme.text_muted, theme.text))
                .bg(motion::hover_blend(
                    &key,
                    crate::kit::theme::wash(0.0),
                    crate::kit::theme::wash(0.08),
                ))
                .on_hover(motion::hover_listener(key.clone()))
                .child(SharedString::from(label))
        };
        let segment = card.segment_id.clone();
        let show = link(format!("{row_id}-show"), "Show conversation".into(), theme)
            .debug_selector({
                let key = format!("topic-show-{}", card.segment_id);
                move || key.clone()
            })
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(TranscriptEvent::OpenTopic {
                    segment_id: segment.clone(),
                })
            }));
        let decisions = (card.decisions > 0).then(|| {
            let segment = card.segment_id.clone();
            let label = match card.decisions {
                1 => "1 decision".to_string(),
                n => format!("{n} decisions"),
            };
            link(format!("{row_id}-decisions"), label, theme).on_click(cx.listener(
                move |_, _, _, cx| {
                    cx.emit(TranscriptEvent::TopicDecisions {
                        segment_id: segment.clone(),
                    })
                },
            ))
        });
        let again = card.fallback.then(|| {
            let segment = card.segment_id.clone();
            link(format!("{row_id}-again"), "Summarize again".into(), theme).on_click(cx.listener(
                move |_, _, _, cx| {
                    cx.emit(TranscriptEvent::RetryTopicSummary {
                        segment_id: segment.clone(),
                    })
                },
            ))
        });
        div()
            .w_full()
            .rounded(px(12.0))
            .border_1()
            .border_color(theme.border)
            .bg(crate::kit::theme::ink(0.02))
            .px(px(12.0))
            .pt(px(9.0))
            .pb(px(6.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .gap(px(8.0))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.0))
                            .line_height(px(17.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(SharedString::from(card.title.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.5))
                            .text_color(theme.text_faint)
                            .child(SharedString::from(facts)),
                    ),
            )
            .children(summary)
            .child(
                div()
                    .ml(px(-8.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(2.0))
                    .child(show)
                    .children(decisions)
                    .children(again),
            )
            .into_any_element()
    }

    fn render_topic_divider(
        &mut self,
        row_id: &SharedString,
        divider: &TopicDivider,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.topics.open_digests.contains(&divider.segment_id);
        let rule = || div().flex_1().h(px(1.0)).bg(theme.border);
        let mut caption = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_baseline()
            .gap(px(6.0))
            .text_size(px(11.5))
            .child(
                div()
                    .text_color(theme.text_muted)
                    .child(SharedString::from(divider.label.clone())),
            );
        if let Some(reason) = &divider.reason {
            caption = caption.child(
                div()
                    .text_color(theme.text_faint)
                    .child(SharedString::from(reason.clone())),
            );
        }
        let digest = divider.digest_chat.as_ref().map(|chat| {
            let key: SharedString = format!("{row_id}-digest").into();
            let toggle_with = divider.clone();
            let toggle = div()
                .id(key.clone())
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .cursor_pointer()
                .text_size(px(11.5))
                .text_color(motion::hover_blend(
                    &key,
                    theme.text_faint,
                    theme.text_muted,
                ))
                .on_hover(motion::hover_listener(key.clone()))
                .debug_selector({
                    let key = format!("topic-digest-{}", divider.segment_id);
                    move || key.clone()
                })
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_digest(&toggle_with, cx)))
                .child(
                    crate::kit::icons::icon(if open {
                        crate::kit::icons::ALT_ARROW_DOWN
                    } else {
                        crate::kit::icons::ALT_ARROW_RIGHT
                    })
                    .size(px(10.0))
                    .text_color(theme.text_faint),
                )
                .child(SharedString::from("What the agent started with"));
            let body = open.then(|| {
                let text = match self.topics.digests.get(chat) {
                    Some(TopicDigest::Text(Some(text))) => text.clone(),
                    Some(TopicDigest::Text(None)) => {
                        "Nothing: this topic started without a digest.".into()
                    }
                    Some(TopicDigest::Failed(why)) => why.clone(),
                    Some(TopicDigest::Loading) | None => "Loading…".into(),
                };
                div()
                    .mt(px(6.0))
                    .w_full()
                    .rounded(px(10.0))
                    .bg(crate::kit::theme::ink(0.03))
                    .px(px(12.0))
                    .py(px(8.0))
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(text))
            });
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .child(toggle)
                .children(body)
        });
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(rule())
                    .child(caption)
                    .child(rule()),
            )
            .children(digest)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn vector() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../protocol/vectors/workspace-topics-v1.json"
        ))
        .unwrap()
    }

    fn bot(id: &str, chat_id: &str) -> Bot {
        Bot {
            id: id.into(),
            chat_id: chat_id.into(),
            ..crate::test_fixtures::bot()
        }
    }

    fn segment(id: &str, seq: u32, state: &str, reason: &str, opened_at: i64) -> BotSegment {
        serde_json::from_value(serde_json::json!({
            "id": id, "botId": "b", "chatId": id, "seq": seq, "state": state,
            "reason": reason, "openedAt": opened_at,
        }))
        .unwrap()
    }

    /// The vector's sections the transcript reads: rows decode and derive
    /// as written, markers and posts, the timeline and the lead drawn from
    /// it, the decisions' order (search hits: `shell::bots::topics`).
    #[test]
    fn topics_vectors() {
        let vector = vector();
        for case in vector["rows"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let expect = &case["expect"];
            match case["kind"].as_str().unwrap() {
                "botSegments" => {
                    let row: BotSegment = serde_json::from_value(case["fields"].clone()).unwrap();
                    assert_eq!(card_title(&row), expect["cardTitle"], "{name}");
                    let card = topic_card(&row, &[], &Utc);
                    assert_eq!(card.title, expect["cardTitle"], "{name}");
                    for (field, value) in [
                        ("state", serde_json::to_value(row.state).unwrap()),
                        ("reason", serde_json::to_value(row.reason).unwrap()),
                        (
                            "summaryState",
                            serde_json::to_value(row.summary_state).unwrap(),
                        ),
                    ] {
                        if let Some(want) = expect.get(field) {
                            assert_eq!(&value, want, "{name}: {field}");
                        }
                    }
                }
                "botDecisions" => {
                    let row: BotDecision = serde_json::from_value(case["fields"].clone()).unwrap();
                    assert_eq!(row.shown_text(), expect["shownText"], "{name}");
                    assert_eq!(row.is_active(), expect["active"], "{name}");
                    if let Some(source) = expect.get("source") {
                        assert_eq!(&serde_json::to_value(row.source).unwrap(), source, "{name}");
                    }
                }
                other => panic!("{name}: kind {other}"),
            }
        }
        for case in vector["threads"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let marker: cypher_proto::BotChat =
                serde_json::from_value(case["bot"].clone()).unwrap();
            let expect = &case["expect"];
            assert_eq!(marker.is_main(), expect["isMain"], "{name}");
            assert_eq!(marker.is_bot_thread(), expect["isBotThread"], "{name}");
            let segment = matches!(marker.thread, cypher_proto::BotThread::Segment);
            assert_eq!(segment, expect["thread"] == "segment", "{name}");
        }
        for case in vector["posts"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let part: MessagePart = serde_json::from_value(case["part"].clone()).unwrap();
            let MessagePart::Post { from, .. } = &part else {
                panic!("{name}: not a post");
            };
            let cypher_proto::BotPost::Topic { segment_id, .. } = from else {
                panic!("{name}: not a topic post");
            };
            assert_eq!(segment_id, case["expect"]["divider"].as_str().unwrap());
            assert!(is_topic_post(from), "{name}");
            assert_eq!(case["expect"]["showText"], false);
            // Draws no row of its own: the divider stands in.
            let entry = SessionMessageEntry {
                id: "topic-entry".into(),
                role: MessageRole::Assistant,
                parts: vec![part.clone()],
                ..crate::test_fixtures::entry()
            };
            let rows = entry_rows(
                &entry,
                false,
                &super::super::memory_card::MemoryCards::default(),
                &super::super::bot_plan::PlanCalls::default(),
                &mut |_, text| parse_full(text).into(),
            );
            assert!(rows.is_empty(), "{name}: {}", rows.len());
        }
        for case in vector["timeline"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let bot = bot(
                case["bot"]["id"].as_str().unwrap(),
                case["bot"]["chatId"].as_str().unwrap(),
            );
            let segments: Vec<BotSegment> =
                serde_json::from_value(case["segments"].clone()).unwrap();
            let got: Vec<serde_json::Value> = timeline(&bot, &segments)
                .into_iter()
                .map(|item| match item {
                    TimelineItem::Card(id) => serde_json::json!(["card", id]),
                    TimelineItem::Divider(id) => serde_json::json!(["divider", id]),
                    TimelineItem::Current(id) => serde_json::json!(["current", id]),
                })
                .collect();
            assert_eq!(serde_json::Value::Array(got), case["expect"], "{name}");
            // The lead is the timeline without its current transcript.
            let lead = topic_lead(&bot, &segments, &[], None, &Utc);
            let ids: Vec<serde_json::Value> = lead
                .iter()
                .map(|item| match item {
                    TopicLead::Card(card) => serde_json::json!(["card", card.segment_id]),
                    TopicLead::Divider(d) => serde_json::json!(["divider", d.segment_id]),
                })
                .collect();
            let want: Vec<serde_json::Value> = case["expect"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item[0] != "current")
                .cloned()
                .collect();
            assert_eq!(ids, want, "{name}: lead");
        }
        for case in vector["decisionsOrder"].as_array().unwrap() {
            let decisions: Vec<BotDecision> =
                serde_json::from_value(case["decisions"].clone()).unwrap();
            let got: Vec<&str> =
                cypher_proto::active_decisions(&decisions, case["bot"].as_str().unwrap())
                    .into_iter()
                    .map(|d| d.id.as_str())
                    .collect();
            let want: Vec<&str> = case["expect"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn cards_say_when_what_and_how_far_the_summary_got() {
        let mut row = segment("c1", 1, "closed", "idle", 1_764_230_400_000);
        row.first_at = Some(1_764_230_400_000); // 27 Nov 08:00 UTC
        row.last_at = Some(1_764_280_800_000); // 27 Nov 22:00 UTC
        row.entries = 120;
        row.summary_state = SummaryState::Running;
        let card = topic_card(&row, &[], &Utc);
        assert_eq!(card.title, "Topic 1");
        assert_eq!(card.when, "27 Nov 08:00–22:00");
        assert_eq!(card.size.as_deref(), Some("120 messages"));
        assert!(card.summarizing && !card.fallback);
        row.summary = Some("Shipped it.".into());
        row.summary_state = SummaryState::Fallback;
        let decision: BotDecision = serde_json::from_value(serde_json::json!({
            "id": "d", "botId": "b", "at": 1, "recordedAt": 1, "text": "t", "words": "w",
            "segmentId": "c1", "chatId": "c1",
        }))
        .unwrap();
        let card = topic_card(&row, &[decision], &Utc);
        assert_eq!(card.summary.as_deref(), Some("Shipped it."));
        assert!(card.fallback && !card.summarizing);
        assert_eq!(card.decisions, 1);
    }

    #[test]
    fn spans_read_by_day_month_and_across_months() {
        let day = 86_400_000;
        let t = 1_764_230_400_000; // Thu 27 Nov 2025 08:00 UTC
        assert_eq!(topic_when(t, None, &Utc), "27 Nov 08:00");
        assert_eq!(topic_when(t, Some(t + day), &Utc), "27–28 Nov");
        assert_eq!(topic_when(t, Some(t + 5 * day), &Utc), "27 Nov – 2 Dec");
        assert_eq!(divider_label(t, &Utc), "New topic · Thu 27 Nov, 08:00");
    }

    #[test]
    fn dividers_say_why_a_topic_started() {
        let mut prev = segment("c1", 1, "closed", "first", 0);
        prev.last_at = Some(10 * 3_600_000);
        let idle = segment("c2", 2, "open", "idle", 17 * 3_600_000);
        assert_eq!(
            divider_reason(&idle, Some(&prev)).as_deref(),
            Some("after 7 h quiet")
        );
        assert_eq!(
            divider_reason(&idle, None).as_deref(),
            Some("after a quiet stretch")
        );
        let owner = segment("c2", 2, "open", "owner", 1);
        assert_eq!(
            divider_reason(&owner, None).as_deref(),
            Some("you started it")
        );
        let size = segment("c2", 2, "open", "size", 1);
        assert_eq!(
            divider_reason(&size, None).as_deref(),
            Some("the last one grew long")
        );
        assert_eq!(divider_reason(&prev, None), None);
        assert_eq!(quiet_words(30 * 60_000), "30 min");
        assert_eq!(quiet_words(72 * 3_600_000), "3 days");
    }

    /// The current topic's divider follows its row, else its opening post
    /// while the row is on its way; a legacy range has no digest.
    #[test]
    fn the_last_divider_names_the_current_topic() {
        let bot = bot("b", "c3");
        let mut range: BotSegment = serde_json::from_value(serde_json::json!({
            "id": "x0:1", "botId": "b", "chatId": "x0", "seq": 1, "state": "closed",
            "reason": "migration", "openedAt": 1, "range": {"from": "m-1", "to": "m-9"},
        }))
        .unwrap();
        range.last_at = Some(3_600_000);
        let lead = topic_lead(
            &bot,
            std::slice::from_ref(&range),
            &[],
            Some((3 * 3_600_000, SegmentReason::Idle)),
            &Utc,
        );
        assert_eq!(lead.len(), 2);
        let TopicLead::Divider(divider) = &lead[1] else {
            panic!("no divider");
        };
        assert_eq!(divider.segment_id, "c3");
        assert_eq!(divider.reason.as_deref(), Some("after 2 h quiet"));
        assert_eq!(divider.digest_chat.as_deref(), Some("c3"));
        // Two ranges: the divider between them offers no digest.
        let mut second = range.clone();
        second.id = "x0:2".into();
        second.seq = 2;
        let lead = topic_lead(&bot, &[range, second], &[], None, &Utc);
        let TopicLead::Divider(between) = &lead[1] else {
            panic!("no divider");
        };
        assert_eq!(between.digest_chat, None);
    }

    #[test]
    fn a_legacy_range_shows_only_its_entries() {
        let entries: Vec<SessionMessageEntry> = (0..6)
            .map(|i| SessionMessageEntry {
                id: format!("m-{i}"),
                ..crate::test_fixtures::entry()
            })
            .collect();
        let ids = |list: Vec<SessionMessageEntry>| -> Vec<String> {
            list.into_iter().map(|e| e.id).collect()
        };
        assert_eq!(
            ids(range_entries(&entries, "m-2", "m-4")),
            ["m-2", "m-3", "m-4"]
        );
        // The end not loaded yet: up to what is there.
        assert_eq!(ids(range_entries(&entries, "m-4", "m-9")), ["m-4", "m-5"]);
        // The start not loaded yet: nothing, never the whole doc.
        assert!(range_entries(&entries, "m-7", "m-9").is_empty());
    }
}
