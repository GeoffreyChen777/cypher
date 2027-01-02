//! A workspace chat's earlier topics in its transcript
//! (docs/design/workspace-segments.md §8.2): above the current topic's
//! first message, one folded card per earlier topic (oldest at the top) and
//! a divider before each topic after the first. They come from the
//! `botSegments` rows alone, so they show with no earlier doc loaded; a
//! card's **Open** asks the shell to open that topic (loaded then,
//! read-only, in the detail panel).
//!
//! A card rests on its date and title on one line, two lines of its summary
//! that end at a sentence, and — when the topic holds decisions — one faint
//! line counting them (the quiet card, `cypher_proto::bot_topics`). The
//! decisions themselves, with the owner's verbatim words, and the topic's
//! size and time range belong to the expanded card, which a click opens.
//! The resting abstract, a decision and the words are plain text
//! (`topic_plain_paragraph`: no `###`, `**` or backticks); the expanded
//! card draws the whole summary as markdown, with the transcript's own
//! renderer at the card's size.
//!
//! Actions show on hover (and on an opened card) as an overlay at the
//! card's top-right that takes no part in layout: the title spans the whole
//! row at all times, and while the actions show, its end fades out under
//! them ([`title_fade_inset`]), so the pointer entering a card moves nothing
//! and a long title reads whole when they don't show.
//!
//! The abstract is cut for the card's own width: each card measures the
//! text width its layout really has when it is painted, and the shared rule
//! gets the columns that width holds ([`abstract_cols`]), so a narrow window
//! shortens the abstract to whole sentences instead of clamping it mid-word.
//!
//! The current topic's opening post (`BotPost::Topic`) draws nothing: the
//! divider stands in for its text, which is for shipped clients.
//!
//! Neutral ink only: no accent colour for cards, dividers or counts.

use super::*;

use chrono::TimeZone;
use cypher_proto::{
    Bot, BotDecision, BotSegment, SegmentReason, SummaryState, TOPIC_ABSTRACT_COLS, TimelineItem,
    card_title, segments_of, timeline, topic_abstract_cols, topic_card_count_line, topic_card_date,
    topic_card_decisions, topic_card_detail, topic_divider_label, topic_divider_reason,
    topic_plain_paragraph, topic_summary_abstract, topic_text_is_chinese,
};

/// How many lines of its summary a resting card shows: the abstract is cut
/// to this many ([`topic_summary_abstract`]) and clamped to it as well, so
/// the two can't drift apart.
const ABSTRACT_LINES: usize = 2;

/// The size a card's abstract is drawn in: what its columns are counted at.
const ABSTRACT_FONT_PX: f32 = 12.5;

/// A card's own insets, each side: its padding and its border. Its text is
/// that much narrower than the reply column the card fills.
const CARD_PAD_X: f32 = 12.0;
const CARD_BORDER: f32 = 1.0;
/// Its padding above and below, and the title's line height.
const CARD_PAD_Y: f32 = 9.0;
const TITLE_LINE_PX: f32 = 17.0;

/// The width a card leaves its text in a reply column `column` px wide.
/// Only the estimate for a card that has not been painted yet: a painted
/// one measures itself ([`TopicUi::text_width`]).
fn abstract_width(column: f32) -> f32 {
    column - 2.0 * (CARD_PAD_X + CARD_BORDER)
}

/// The columns one line of a card's abstract holds in `width` px of text
/// ([`topic_abstract_cols`] at the size it is drawn in), and never more than
/// a wide card's [`TOPIC_ABSTRACT_COLS`].
///
/// The cap is the card's measure, not its room: the full 736 px column
/// leaves the text 710 px, which is 113 columns, but the card the owner
/// approved carried 92 a line, and it keeps saying exactly that much. Below
/// 575 px of text the width is the limit, and the abstract shortens with it.
fn abstract_cols(width: f32) -> usize {
    topic_abstract_cols(f64::from(width), f64::from(ABSTRACT_FONT_PX)).min(TOPIC_ABSTRACT_COLS)
}

/// The hover actions' widths: each is a fixed width, so the room the title
/// keeps clear of them is known before they are drawn.
const OPEN_ACTION_W: f32 = 48.0;
const AGAIN_ACTION_W: f32 = 112.0;
const ACTION_GAP: f32 = 2.0;
/// How far the actions reach past the card's text edge into its padding:
/// their own inner padding, so their labels line up with the text.
const ACTION_OUTSET: f32 = 8.0;

/// How far before the actions a covered title starts to fade: the ramp
/// from full ink to none.
const TITLE_FADE_PX: f32 = 32.0;

/// How far in from the text's right edge the actions reach (Open, and
/// Summarize again on a fallback summary): where a title they cover is
/// faded out by ([`TITLE_FADE_PX`] before it), and stays out past. The
/// title row itself never gives this room up — the fade is paint, not
/// layout.
fn title_fade_inset(fallback: bool) -> f32 {
    let width = if fallback {
        OPEN_ACTION_W + ACTION_GAP + AGAIN_ACTION_W
    } else {
        OPEN_ACTION_W
    };
    width - ACTION_OUTSET
}

/// The expanded card's summary as the transcript's markdown, at the card's
/// own size and in the renderer's muted tone: headings, lists, emphasis,
/// code and links laid out as a reply lays them out, all in the card's
/// secondary ink with neutral markers and no accent or syntax colour.
/// `link` takes a clicked link first.
fn summary_markdown(
    tree: &crate::markdown::parser::BlockTree,
    key: SharedString,
    link: Option<crate::markdown::render::LinkHandler>,
    theme: &Theme,
    window: &Window,
) -> AnyElement {
    let mut card = theme.clone();
    card.markdown = crate::kit::theme::MarkdownMetrics {
        body_size: ABSTRACT_FONT_PX,
        body_line_height: 18.0,
        code_size: ABSTRACT_FONT_PX - 1.0,
        code_line_height: 16.0,
        block_gap: 6.0,
    };
    let mut opts = crate::markdown::render::RenderOptions::settled(key);
    opts.link = link;
    opts.muted = true;
    crate::markdown::render::render_tree(tree, &opts, &card, window, &|_| None)
}

/// What a divider's digest disclosure is called, on its one row.
const DIGEST_LABEL: &str = "What I was handed";

/// What leads the current topic's rows: an earlier topic's card, or the
/// divider before a topic.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TopicLead {
    #[allow(dead_code)]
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
    /// Its one date, beside the title: "5 Dec", "5 Dec 2025"
    /// ([`topic_card_date`]). Empty when the row has no time at all.
    pub date: String,
    /// "120 messages · 08:40–22:05 · 1 decision" ([`topic_card_detail`]):
    /// the expanded card's last line, and nothing the resting one shows.
    pub detail: String,
    /// Its whole summary as written (markdown). The resting card shows an
    /// abstract of it cut for its own width ([`TopicCard::resting_abstract`]),
    /// as plain text; the expanded card draws all of it as markdown.
    pub summary: Option<String>,
    /// The resting card's last, faintest line: "5 decisions · open to read",
    /// "5 项决定 · 展开查看" ([`topic_card_count_line`]); `None` with no decisions.
    pub count_line: Option<String>,
    /// Its close pass is queued or running.
    pub summarizing: bool,
    /// What the card says in place of a summary it doesn't have yet:
    /// "Summarizing…", or that the host will try again
    /// ([`cypher_proto::topic_summary_note`]).
    pub summary_note: Option<&'static str>,
    /// The summary is the engine's fallback: "Summarize again" is offered.
    pub fallback: bool,
    /// Its active decisions, oldest first — the whole list, which the
    /// expanded card shows. The resting card only counts them.
    pub decisions: Vec<TopicCardDecision>,
}

impl TopicCard {
    /// What the resting card shows of its summary when one line of it holds
    /// `cols` columns: [`ABSTRACT_LINES`] lines' worth, ending at a sentence
    /// ([`topic_summary_abstract`]). `None` for no summary, and for a card
    /// with no room for any of it.
    pub fn resting_abstract(&self, cols: usize) -> Option<String> {
        self.summary
            .as_deref()
            .map(|text| topic_summary_abstract(text, ABSTRACT_LINES, cols).0)
            .filter(|text| !text.is_empty())
    }
}

/// One decision as the expanded card lists it (§8.2 "Folded card").
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TopicCardDecision {
    /// What it says: the owner's edit, else what was recorded
    /// ([`BotDecision::shown_text`]), as plain text.
    pub text: String,
    /// The words the owner said it in, as plain text.
    pub words: String,
}

/// The hairline before a topic (§8.2 "Divider").
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TopicDivider {
    pub segment_id: String,
    /// "New topic · Thu 28 Nov, 09:12".
    pub label: String,
    /// "after 7 h quiet", "the last one grew long", "you started it".
    pub reason: Option<String>,
    /// The chat whose frozen digest "What I was handed" shows:
    /// a whole-doc topic's (a legacy range has none).
    pub digest_chat: Option<String>,
}

/// A topic's card from its row. `now` is the clock of the client drawing it,
/// which is what tells the card's date whether it falls in the current year.
pub fn topic_card<Tz: TimeZone>(
    segment: &BotSegment,
    decisions: &[BotDecision],
    now: i64,
    tz: &Tz,
) -> TopicCard
where
    Tz::Offset: std::fmt::Display,
{
    let first = segment.first_at.unwrap_or(segment.opened_at);
    let summary = segment
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mine = topic_card_decisions(decisions, &segment.bot_id, &segment.id);
    let title = single_line(&card_title(segment));
    // The card's own text, which says what language its count line is in.
    let mut own = format!(
        "{title}\n{}",
        segment.summary.as_deref().unwrap_or_default()
    );
    for decision in &mine {
        own.push('\n');
        own.push_str(decision.shown_text());
    }
    TopicCard {
        segment_id: segment.id.clone(),
        chat_id: segment.chat_id.clone(),
        title,
        date: topic_card_date(first, now, tz),
        detail: topic_card_detail(segment, mine.len(), tz),
        count_line: topic_card_count_line(mine.len(), topic_text_is_chinese(&own)),
        summary,
        summarizing: matches!(
            segment.summary_state,
            SummaryState::Pending | SummaryState::Running
        ),
        summary_note: cypher_proto::topic_summary_note(segment),
        fallback: segment.summary_state == SummaryState::Fallback,
        // One paragraph each, as plain text: a decision is a sentence, and
        // the words are quoted as a fragment, not as the message's layout.
        decisions: mine
            .into_iter()
            .map(|d| TopicCardDecision {
                text: topic_plain_paragraph(d.shown_text()),
                words: topic_plain_paragraph(&d.words),
            })
            .collect(),
    }
}

/// What leads `bot`'s current topic ([`timeline`] without its `Current`).
/// `current_post` is the current doc's opening post (its time and reason),
/// which names the last divider while the current topic's row is on its
/// way. No earlier topics: nothing. `now` is the drawing client's clock
/// (see [`topic_card`]).
#[allow(dead_code)]
pub fn topic_lead<Tz: TimeZone>(
    bot: &Bot,
    segments: &[BotSegment],
    decisions: &[BotDecision],
    current_post: Option<(i64, SegmentReason)>,
    now: i64,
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
                    lead.push(TopicLead::Card(topic_card(segment, decisions, now, tz)));
                }
            }
            TimelineItem::Divider(id) => {
                let segment = mine.iter().find(|s| s.id == id).copied();
                let prev = prev_of(&id);
                let (at, reason) = match (segment, current_post) {
                    (Some(segment), _) => (segment.opened_at, topic_divider_reason(segment, prev)),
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
                            worktree_path: None,
                        };
                        (at, topic_divider_reason(&stand_in, prev))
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
                    label: topic_divider_label(at, tz),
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
    opening_post_detail(entries, chat_id).map(|(at, reason, _)| (at, reason))
}

/// The current doc's opening post: its time, reason, and optional previous
/// segment id.
pub fn opening_post_detail(
    entries: &[SessionMessageEntry],
    chat_id: &str,
) -> Option<(i64, SegmentReason, Option<String>)> {
    entries.iter().take(4).find_map(|entry| {
        entry.parts.iter().find_map(|part| match part {
            MessagePart::Post {
                from:
                    cypher_proto::BotPost::Topic {
                        segment_id,
                        prev_segment_id,
                        reason,
                    },
                ..
            } if segment_id == chat_id => {
                Some((entry.created_at, *reason, prev_segment_id.clone()))
            }
            _ => None,
        })
    })
}

/// Whether `entry` contains only hidden topic-opening post(s) (`BotPost::Topic`),
/// which draw no visible rows in the transcript.
pub fn is_topic_opening_only_entry(entry: &SessionMessageEntry) -> bool {
    !entry.parts.is_empty()
        && entry.parts.iter().all(|part| match part {
            MessagePart::Post { from, .. } => is_topic_post(from),
            _ => false,
        })
}

/// The single divider leading `chat_id` in `bot`'s live transcript when the
/// workspace has any earlier or sibling topic. Returns `None` when this is the
/// workspace's first (and only) topic. Never emits historical `TopicLead::Card`
/// rows (earlier topics live in the History panel).
pub fn current_topic_divider<Tz: TimeZone>(
    bot: &Bot,
    chat_id: &str,
    segments: &[BotSegment],
    current_post: Option<(i64, SegmentReason)>,
    tz: &Tz,
) -> Option<TopicDivider>
where
    Tz::Offset: std::fmt::Display,
{
    let mine = segments_of(segments, &bot.id);
    if !mine.iter().any(|s| s.chat_id != chat_id && s.id != chat_id) {
        return None;
    }
    let current_ix = mine
        .iter()
        .position(|s| s.id == chat_id || s.chat_id == chat_id);
    let segment = current_ix.map(|ix| mine[ix]);
    let prev = match segment.and_then(|s| s.prev.as_deref()) {
        Some(prev_id) => mine.iter().find(|s| s.id == prev_id).copied(),
        None => match current_ix {
            Some(ix) => ix.checked_sub(1).map(|i| mine[i]),
            None => mine
                .iter()
                .rev()
                .find(|s| s.id != chat_id && s.chat_id != chat_id)
                .copied(),
        },
    };
    let (at, reason) = match (segment, current_post) {
        (Some(segment), _) => (segment.opened_at, topic_divider_reason(segment, prev)),
        (None, Some((at, reason))) => {
            let stand_in = BotSegment {
                id: chat_id.to_owned(),
                bot_id: bot.id.clone(),
                chat_id: chat_id.to_owned(),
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
                worktree_path: None,
            };
            (at, topic_divider_reason(&stand_in, prev))
        }
        (None, None) => (0, None),
    };
    let digest_chat = match segment {
        Some(segment) if segment.is_range() => None,
        Some(segment) => Some(segment.chat_id.clone()),
        None => Some(chat_id.to_owned()),
    };
    Some(TopicDivider {
        segment_id: segment.map_or_else(|| chat_id.to_owned(), |s| s.id.clone()),
        label: topic_divider_label(at, tz),
        reason,
        digest_chat,
    })
}

/// Whether a post part draws nothing: a topic's opening post (its divider
/// stands in for it).
pub(super) fn is_topic_post(from: &cypher_proto::BotPost) -> bool {
    matches!(from, cypher_proto::BotPost::Topic { .. })
}

/// The frozen digest a divider's "What I was handed" shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopicDigest {
    Loading,
    /// `None`: the topic's host has no digest for it.
    Text(Option<String>),
    Failed(String),
}

/// Focuses where Tab goes after the last topic card (the composer).
pub type TabOut = std::rc::Rc<dyn Fn(&mut Window, &mut App)>;

/// A card's action focus handles, kept for the card's life so Tab order and
/// focus survive the actions coming and going.
pub(super) struct CardActionFocus {
    open: gpui::FocusHandle,
    again: gpui::FocusHandle,
    /// The card draws Summarize again too.
    fallback: bool,
}

impl CardActionFocus {
    fn shown(&self) -> impl Iterator<Item = &gpui::FocusHandle> {
        std::iter::once(&self.open).chain(self.fallback.then_some(&self.again))
    }
}

/// The transcript's own topic state: which cards show their whole summary,
/// which dividers their digest, and the digests fetched.
#[derive(Default)]
pub(super) struct TopicUi {
    open_summaries: std::collections::HashSet<String>,
    open_digests: std::collections::HashSet<String>,
    digests: HashMap<String, TopicDigest>,
    /// Each opened card's summary, parsed once: the markdown it was parsed
    /// from, and the tree.
    summary_trees: HashMap<String, (String, Arc<crate::markdown::parser::BlockTree>)>,
    /// Each card's focus handle (a tab stop): keyboard focus on a card, or
    /// on one of its actions, shows the actions as hovering it does.
    focus: HashMap<String, gpui::FocusHandle>,
    /// Each card's action handles (tab stops while the actions show) and
    /// how many of them it draws: Open, then Summarize again on a fallback
    /// summary. Shift-Tab onto a card from outside it goes on to the last
    /// one (`reach_back_into_card`).
    action_focus: HashMap<String, CardActionFocus>,
    /// The width a card's text had when one was last painted (px): every
    /// card fills the same column, so one number serves them all. `None`
    /// until a card has been painted.
    text_width: std::rc::Rc<std::cell::Cell<Option<f32>>>,
    /// A search hit or a decision's link to land on once its entry's rows
    /// exist: the entry id and the words to highlight.
    pub(super) reveal: Option<(String, Option<String>)>,
    /// Where Tab goes after the last card's last stop (the chat's composer,
    /// set by the shell): without it the window's tab order wrapped back to
    /// the first card, and the keyboard never left the history.
    tab_out: Option<TabOut>,
    /// A legacy range: only entries from `from` to `to` (ids, inclusive).
    pub(super) range: Option<(String, String)>,
    /// Test-only override allowing card-rendering unit tests (`CardRig`) to
    /// mount `TopicLead::Card` rows directly now that live transcripts only
    /// prepend the current topic's single divider.
    #[cfg(test)]
    pub(super) lead_override: Option<Vec<TopicLead>>,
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
    /// The topic lead of the chat this transcript shows: a single divider for
    /// the current open owner topic whenever the workspace has any other topic
    /// (supporting both the primary topic and parallel open topics, while
    /// excluding hidden threads and read-only archived topic peeks). Never
    /// prepends historical `TopicLead::Card` rows.
    pub(super) fn topic_lead_of(state: &AppState) -> Vec<TopicLead> {
        let Some(chat_id) = state.selected_chat.as_deref() else {
            return Vec::new();
        };
        let records = &state.bot_records;
        let bot = if let Some(chat) = state.chats.iter().find(|c| c.id == chat_id) {
            if !crate::files::roots::is_open_workspace_chat(chat, &state.bots, &records.segments) {
                return Vec::new();
            }
            state.bot_for_chat(chat_id)
        } else {
            // Fallback for minimal states where the chat row hasn't synced yet:
            // match primary `Bot.chat_id` or an open non-range segment, never
            // an archived segment.
            let archived = records.segments.iter().any(|s| {
                (s.id == chat_id || s.chat_id == chat_id)
                    && s.state != cypher_proto::SegmentState::Open
            });
            if archived {
                return Vec::new();
            }
            state.bots.iter().find(|b| {
                b.chat_id == chat_id
                    || records.segments.iter().any(|s| {
                        s.bot_id == b.id
                            && s.chat_id == chat_id
                            && s.state == cypher_proto::SegmentState::Open
                            && !s.is_range()
                    })
            })
        };
        let Some(bot) = bot else {
            return Vec::new();
        };
        current_topic_divider(
            bot,
            chat_id,
            &records.segments,
            opening_post(&state.transcript, chat_id),
            &chrono::Local,
        )
        .map(TopicLead::Divider)
        .into_iter()
        .collect()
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

    /// Where Tab goes after the last topic card's last stop: the chat's
    /// composer, which the shell hands over when it builds the tile.
    pub fn set_tab_out(&mut self, tab_out: TabOut) {
        self.topics.tab_out = Some(tab_out);
    }

    /// The cards' tab stops, in the order Tab walks them: each card in row
    /// order, then the actions it shows.
    fn card_stops(&self) -> Vec<gpui::FocusHandle> {
        let mut stops = Vec::new();
        for row in &self.rows {
            let RowKind::Topic(lead) = &row.kind else {
                continue;
            };
            let TopicLead::Card(card) = lead.as_ref() else {
                continue;
            };
            stops.extend(self.topics.focus.get(&card.segment_id).cloned());
            if let Some(actions) = self.topics.action_focus.get(&card.segment_id) {
                stops.extend(actions.shown().cloned());
            }
        }
        stops
    }

    /// Tab moved focus from one card stop back to an earlier one (or the
    /// same): the window's order wrapped past the last card. Go on to where
    /// the chat continues instead (the composer), so the keyboard is never
    /// trapped among the cards.
    fn leave_cards_forward(
        &mut self,
        before: Option<gpui::FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stops = self.card_stops();
        let at = |handle: Option<&gpui::FocusHandle>| {
            handle.and_then(|handle| stops.iter().position(|stop| stop == handle))
        };
        let (Some(from), Some(to)) = (at(before.as_ref()), at(window.focused(cx).as_ref())) else {
            return;
        };
        if to <= from
            && let Some(tab_out) = self.topics.tab_out.clone()
        {
            tab_out(window, cx);
        }
    }

    /// Tab and Shift-Tab, pressed while focus is in the chat history: the
    /// window's next (previous) tab stop, so the keyboard walks a topic card,
    /// then its actions, then the next card. With a modifier other than
    /// Shift, or while an image fills the view, the key goes on as before.
    pub(super) fn tab_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keys = &event.keystroke;
        let mods = keys.modifiers;
        if keys.key != "tab"
            || mods.control
            || mods.alt
            || mods.platform
            || mods.function
            || self.attachment_preview.is_some()
        {
            return;
        }
        if mods.shift {
            let before = window.focused(cx);
            window.focus_prev(cx);
            self.reach_back_into_card(before, window, cx);
        } else {
            let before = window.focused(cx);
            window.focus_next(cx);
            self.leave_cards_forward(before, window, cx);
        }
        cx.stop_propagation();
    }

    /// Shift-Tab landed on a card from outside it, whose actions were not
    /// drawn (they show only while it is hovered, focused or open): go on to
    /// its last action, as Tab coming forward would have left it there. A
    /// focused action shows the actions, so it is drawn from the next frame.
    fn reach_back_into_card(
        &mut self,
        before: Option<gpui::FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((segment, _)) = self
            .topics
            .focus
            .iter()
            .find(|(_, handle)| handle.is_focused(window))
        else {
            return;
        };
        let Some(actions) = self.topics.action_focus.get(segment) else {
            return;
        };
        if before.is_some_and(|before| actions.shown().any(|handle| *handle == before)) {
            // Back from one of its own actions: the card is the right stop.
            return;
        }
        if let Some(last) = actions.shown().last() {
            window.focus(last, cx);
        }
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

    /// The columns one line of a resting card's abstract holds in this
    /// transcript right now ([`abstract_cols`]): from the width a card's text
    /// was last painted at, and before any was, from the column the shell
    /// measured for this tile. With neither (a tile's first frame), a wide
    /// card's, which the first paint then corrects.
    fn topic_abstract_cols(&self, cx: &App) -> usize {
        let width = self.topics.text_width.get().or_else(|| {
            self.viewport_size
                .filter(|(width, _)| *width > 0.0)
                .map(|_| abstract_width(self.preview_column(cx)))
        });
        width.map_or(TOPIC_ABSTRACT_COLS, abstract_cols)
    }

    /// A [`RowKind::Topic`] row.
    pub(super) fn render_topic(
        &mut self,
        row_id: &SharedString,
        lead: &TopicLead,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match lead {
            TopicLead::Card(card) => self.render_topic_card(row_id, card, theme, window, cx),
            TopicLead::Divider(divider) => self.render_topic_divider(row_id, divider, theme, cx),
        }
    }

    /// A folded topic card: its date and title, two lines of its summary,
    /// and one faint line counting the owner's decisions. A click opens it
    /// in place (the whole summary, every decision with its words, and the
    /// forensic line); the actions show while the row is hovered, and on an
    /// opened card, which is how the keyboard reaches them. The card is the
    /// one gesture: nothing on it but its body and those actions takes a
    /// click, the count line included.
    ///
    /// The actions are an overlay at the card's top-right, out of the
    /// layout. The title spans the whole row whether they show or not; while
    /// they do, its end fades out under them ([`title_fade_inset`]), so
    /// showing them moves and re-truncates nothing.
    fn render_topic_card(
        &mut self,
        row_id: &SharedString,
        card: &TopicCard,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.topics.open_summaries.contains(&card.segment_id);
        let hovered = self
            .hovered_entry
            .as_ref()
            .is_some_and(|(row, _)| row == row_id);
        let focus = self
            .topics
            .focus
            .entry(card.segment_id.clone())
            .or_insert_with(|| cx.focus_handle().tab_index(0).tab_stop(true))
            .clone();
        // Keyboard focus on the card or on one of its actions shows them as
        // hover does (focus-visible: a click's focus doesn't, and the mouse
        // moving on hands them back to hover).
        let action_focus = self
            .topics
            .action_focus
            .entry(card.segment_id.clone())
            .or_insert_with(|| CardActionFocus {
                open: cx.focus_handle().tab_index(0).tab_stop(true),
                again: cx.focus_handle().tab_index(0).tab_stop(true),
                fallback: card.fallback,
            });
        action_focus.fallback = card.fallback;
        let (open_focus, again_focus) = (action_focus.open.clone(), action_focus.again.clone());
        // An action focused before it was drawn (Shift-Tab reaching back
        // into the card) counts too: is_focused needs no drawn frame.
        let focused = (focus.contains_focused(window, cx)
            || open_focus.is_focused(window)
            || (card.fallback && again_focus.is_focused(window)))
            && window.last_input_was_keyboard();
        // What one line of the abstract holds at this card's width.
        let cols = self.topic_abstract_cols(cx);
        let summary = match (&card.summary, card.summarizing) {
            (Some(markdown), _) if open => {
                let tree = match self.topics.summary_trees.get(&card.segment_id) {
                    Some((parsed, tree)) if parsed == markdown => tree.clone(),
                    _ => {
                        let tree = Arc::new(crate::markdown::parser::parse_full(markdown));
                        self.topics
                            .summary_trees
                            .insert(card.segment_id.clone(), (markdown.clone(), tree.clone()));
                        tree
                    }
                };
                // A link opens where the transcript's links do, and is not
                // a click on the card: it doesn't fold it.
                let through = self.link_handler.clone();
                let link: crate::markdown::render::LinkHandler =
                    std::rc::Rc::new(move |url: &str, window: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        through
                            .as_ref()
                            .is_some_and(|handler| handler(url, window, cx))
                    });
                Some(
                    div()
                        .w_full()
                        .debug_selector({
                            let key = format!("topic-summary-{}", card.segment_id);
                            move || key.clone()
                        })
                        .child(summary_markdown(
                            &tree,
                            format!("{row_id}-summary").into(),
                            Some(link),
                            theme,
                            window,
                        ))
                        .into_any_element(),
                )
            }
            (Some(_), _) => {
                let text = card.resting_abstract(cols);
                text.map(|text| {
                    div()
                        .text_size(px(ABSTRACT_FONT_PX))
                        .line_height(px(18.0))
                        .text_color(theme.text_muted)
                        // The abstract is cut for this width and ends at a
                        // sentence; its columns estimate a proportional font
                        // though, so the clamp stays as the safety net under
                        // it, and says so with an ellipsis (without one, a
                        // narrow window cut the second line off at the card's
                        // edge mid-character).
                        .line_clamp(ABSTRACT_LINES)
                        .text_ellipsis()
                        .debug_selector({
                            let key = format!("topic-abstract-{}", card.segment_id);
                            move || key.clone()
                        })
                        .child(SharedString::from(text))
                        .into_any_element()
                })
            }
            (None, _) => card.summary_note.map(|note| {
                div()
                    .text_size(px(ABSTRACT_FONT_PX))
                    .text_color(theme.text_faint)
                    .child(note)
                    .into_any_element()
            }),
        };
        let link = |key: String, label: String, theme: &Theme| {
            let key: SharedString = key.into();
            div()
                .id(key.clone())
                .flex_none()
                .h(px(24.0))
                .px(px(ACTION_OUTSET))
                .rounded(px(7.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(px(12.0))
                .text_color(motion::hover_blend(&key, theme.text_muted, theme.text))
                .bg(motion::hover_blend(
                    &key,
                    crate::kit::theme::wash(0.0),
                    crate::kit::theme::wash(0.08),
                ))
                .on_hover(motion::hover_listener(key.clone()))
                // Keyboard focus on an action reads as the pointer over it:
                // the same wash, so Tab shows which one Enter presses.
                .focus_visible(|style| style.bg(crate::kit::theme::wash(0.08)))
                .child(SharedString::from(label))
        };
        let mut actions: Vec<AnyElement> = Vec::new();
        if hovered || focused || open {
            let segment = card.segment_id.clone();
            actions.push(
                link(format!("{row_id}-open"), "Open".into(), theme)
                    .w(px(OPEN_ACTION_W))
                    .role(gpui::Role::Button)
                    .aria_label("Open this topic")
                    .track_focus(&open_focus)
                    .debug_selector({
                        let key = format!("topic-open-{}", card.segment_id);
                        move || key.clone()
                    })
                    .on_click(cx.listener(move |_, _, _, cx| {
                        // The card body toggles: an action is not a toggle.
                        cx.stop_propagation();
                        cx.emit(TranscriptEvent::OpenTopic {
                            segment_id: segment.clone(),
                        })
                    }))
                    .into_any_element(),
            );
            if card.fallback {
                let segment = card.segment_id.clone();
                actions.push(
                    link(format!("{row_id}-again"), "Summarize again".into(), theme)
                        .w(px(AGAIN_ACTION_W))
                        .role(gpui::Role::Button)
                        .aria_label("Summarize again")
                        .track_focus(&again_focus)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            cx.emit(TranscriptEvent::RetryTopicSummary {
                                segment_id: segment.clone(),
                            })
                        }))
                        .into_any_element(),
                );
            }
        }
        // Resting: one faint line that counts the decisions. Plain text —
        // the card it sits on is what a click on it unfolds.
        let count = (!open)
            .then(|| card.count_line.clone())
            .flatten()
            .map(|line| {
                div()
                    .w_full()
                    .truncate()
                    .text_size(px(11.5))
                    .line_height(px(16.0))
                    .text_color(theme.text_faint)
                    .debug_selector({
                        let key = format!("topic-count-{}", card.segment_id);
                        move || key.clone()
                    })
                    .child(SharedString::from(line))
            });
        // Opened: every decision, each with the words the owner said it in,
        // behind a hairline and with room between them.
        let decisions = (open && !card.decisions.is_empty()).then(|| {
            div()
                .w_full()
                .mt(px(4.0))
                .pt(px(10.0))
                .border_t_1()
                .border_color(theme.border)
                .flex()
                .flex_col()
                .gap(px(10.0))
                .debug_selector({
                    let key = format!("topic-decisions-{}", card.segment_id);
                    move || key.clone()
                })
                .children(card.decisions.iter().map(|decision| {
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(18.0))
                                .text_color(theme.text)
                                .child(SharedString::from(decision.text.clone())),
                        )
                        .when(!decision.words.is_empty(), |el| {
                            el.child(
                                div()
                                    .w_full()
                                    .border_l_1()
                                    .border_color(theme.border)
                                    .pl(px(8.0))
                                    .text_size(px(11.5))
                                    .line_height(px(16.0))
                                    .text_color(theme.text_faint)
                                    .child(SharedString::from(decision.words.clone())),
                            )
                        })
                }))
        });
        // The card's own text width, read where it is painted: the header
        // row spans exactly what the abstract below it does. The abstract
        // was cut for the width known when this row was built; when the
        // layout turns out to hold a different number of columns (the window
        // was resized, or this is the first paint), the next frame cuts it
        // again. Painted nowhere and takes no input.
        let measure = {
            let measured = self.topics.text_width.clone();
            let transcript = cx.entity_id();
            gpui::canvas(
                move |bounds, window, _| {
                    let width = f32::from(bounds.size.width);
                    // A row laid out with no room at all says nothing about
                    // the width its card will have.
                    if width <= 0.0 {
                        return;
                    }
                    measured.set(Some(width));
                    if abstract_cols(width) != cols {
                        window.on_next_frame(move |_, cx| cx.notify(transcript));
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        // Opened: how big the topic was, when it ran, how many decisions it
        // holds. A resting card says none of it.
        let detail = (open && !card.detail.is_empty()).then(|| {
            div()
                .text_size(px(11.5))
                .line_height(px(16.0))
                .text_color(theme.text_faint)
                .child(SharedString::from(card.detail.clone()))
        });
        // Date and title, across the whole row whether the actions show or
        // not. While they show, the row fades out before them and stays out
        // under them: paint only (the enclosing scroll fade kept), so the
        // title neither moves nor re-truncates.
        let header = div()
            .relative()
            .w_full()
            .child(measure)
            .flex()
            .flex_row()
            .items_baseline()
            .gap(px(8.0))
            .debug_selector({
                let key = format!("topic-header-{}", card.segment_id);
                move || key.clone()
            })
            .when(!card.date.is_empty(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_size(px(11.5))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(card.date.clone())),
                )
            })
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_size(px(13.0))
                    .line_height(px(TITLE_LINE_PX))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .debug_selector({
                        let key = format!("topic-title-{}", card.segment_id);
                        move || key.clone()
                    })
                    .child(SharedString::from(card.title.clone())),
            );
        let header = crate::kit::edge_fade::edge_faded(TITLE_FADE_PX, false, false, header)
            .fade_right(!actions.is_empty())
            .right_inset(title_fade_inset(card.fallback))
            .within_enclosing();
        let segment = card.segment_id.clone();
        div()
            .id(SharedString::from(format!("{row_id}-card")))
            .role(gpui::Role::Button)
            .aria_label(if open {
                "Fold this topic"
            } else {
                "Unfold this topic"
            })
            .track_focus(&focus)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_summary(&segment, cx)))
            .w_full()
            .relative()
            .rounded(px(12.0))
            .border_1()
            .border_color(theme.border)
            .bg(crate::kit::theme::ink(0.02))
            .px(px(CARD_PAD_X))
            .py(px(CARD_PAD_Y))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(header)
            .children(summary)
            .children(count)
            .children(decisions)
            .children(detail)
            // The actions, over the title row's faded right end: out of the
            // layout, centred on the title's line, their labels' right edge
            // on the text's.
            .when(!actions.is_empty(), |el| {
                el.child(
                    div()
                        .absolute()
                        .top(px(CARD_PAD_Y + TITLE_LINE_PX / 2.0 - 12.0))
                        .right(px(CARD_PAD_X - ACTION_OUTSET))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(ACTION_GAP))
                        .debug_selector({
                            let key = format!("topic-actions-{}", card.segment_id);
                            move || key.clone()
                        })
                        .children(actions),
                )
            })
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
            .items_center()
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
        // The disclosure rides on the divider's own row; only what it opens
        // is a row of its own.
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
                .child(SharedString::from(DIGEST_LABEL));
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
                    .mt(px(2.0))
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
            (toggle.ml(px(2.0)), body)
        });
        let (toggle, body) = match digest {
            Some((toggle, body)) => (Some(toggle), body),
            None => (None, None),
        };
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
                    .child(caption.children(toggle))
                    .child(rule()),
            )
            .children(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    /// The clock the tests draw their cards on: 5 Dec 2026, 12:00 UTC.
    const NOW: i64 = 1_796_558_400_000;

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
                    let card = topic_card(&row, &[], NOW, &Utc);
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
            let lead = topic_lead(&bot, &segments, &[], None, NOW, &Utc);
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

    /// One decision row of `segment_id`, said at `at`.
    fn decision(id: &str, segment_id: &str, at: i64) -> BotDecision {
        serde_json::from_value(serde_json::json!({
            "id": id, "botId": "b", "at": at, "recordedAt": at,
            "text": format!("decision {id}"), "words": format!("words {id}"),
            "segmentId": segment_id, "chatId": segment_id,
        }))
        .unwrap()
    }

    /// A card's resting state: its one date and title, an abstract of its
    /// summary, and the decisions themselves — with the size, the times and
    /// the decision count held back for the expanded card's detail line.
    #[test]
    fn cards_say_when_what_and_how_far_the_summary_got() {
        let mut row = segment("c1", 1, "closed", "idle", 1_764_230_400_000);
        row.first_at = Some(1_764_230_400_000); // 27 Nov 2025 08:00 UTC
        row.last_at = Some(1_764_280_800_000); // 27 Nov 2025 22:00 UTC
        row.entries = 120;
        row.summary_state = SummaryState::Running;
        let card = topic_card(&row, &[], NOW, &Utc);
        assert_eq!(card.title, "Topic 1");
        // Drawn in 2026: a 2025 topic names its year.
        assert_eq!(card.date, "27 Nov 2025");
        // The day is the card's date: the detail line carries the times.
        assert_eq!(card.detail, "120 messages · 08:00–22:00");
        assert!(card.summarizing && !card.fallback);
        assert_eq!(card.summary_note, Some(cypher_proto::TOPIC_SUMMARIZING));
        assert_eq!(card.summary, None);
        assert_eq!(card.resting_abstract(TOPIC_ABSTRACT_COLS), None);
        assert!(card.decisions.is_empty());
        // A pass that failed, waiting for the next attempt: the card says the
        // host will try again instead of "Summarizing…" all that time.
        let mut waiting = row.clone();
        waiting.summary_state = SummaryState::Pending;
        waiting.pass = Some(cypher_proto::TopicPass {
            chat_id: String::new(),
            at: 1_764_281_000_000,
            attempts: 1,
        });
        assert_eq!(
            topic_card(&waiting, &[], NOW, &Utc).summary_note,
            Some(cypher_proto::TOPIC_SUMMARY_RETRYING)
        );
        // A summary the engine fell back to, and two decisions of the
        // owner's: the card carries both decisions and their words, and the
        // count reaches the detail line.
        row.summary = Some("Shipped it.".into());
        row.summary_state = SummaryState::Fallback;
        let card = topic_card(
            &row,
            &[decision("d2", "c1", 200), decision("d1", "c1", 100)],
            NOW,
            &Utc,
        );
        assert_eq!(card.summary.as_deref(), Some("Shipped it."));
        // Short enough to stand whole: the abstract is the summary.
        assert_eq!(
            card.resting_abstract(TOPIC_ABSTRACT_COLS).as_deref(),
            Some("Shipped it.")
        );
        // A card too narrow for any of it shows none of it.
        assert_eq!(card.resting_abstract(0), None);
        assert!(card.fallback && !card.summarizing);
        let said: Vec<&str> = card.decisions.iter().map(|d| d.text.as_str()).collect();
        assert_eq!(said, ["decision d1", "decision d2"], "oldest first");
        // At rest they are one faint line that counts them.
        assert_eq!(
            card.count_line.as_deref(),
            Some("2 decisions · open to read")
        );
        let words: Vec<&str> = card.decisions.iter().map(|d| d.words.as_str()).collect();
        assert_eq!(words, ["words d1", "words d2"]);
        assert_eq!(card.detail, "120 messages · 08:00–22:00 · 2 decisions");
        // A topic with no time at all shows no date and says nothing.
        let empty = segment("c2", 2, "closed", "idle", 0);
        let card = topic_card(&empty, &[], NOW, &Utc);
        assert_eq!(card.date, "");
        assert_eq!(card.detail, "");
        // No decisions: no count line at all.
        assert_eq!(card.count_line, None);
    }

    /// The vector's quiet-card sections as the desktop card carries them:
    /// the date, the abstract at each case's own width, the detail line (fed
    /// by the card's own decision count) and the decisions it lists (iOS
    /// reads the same cases; the rules themselves are cypher_proto's).
    #[test]
    fn quiet_card_vectors() {
        let vector = vector();
        let tz = |case: &serde_json::Value| {
            chrono::FixedOffset::east_opt(case["utcOffsetMinutes"].as_i64().unwrap() as i32 * 60)
                .unwrap()
        };
        for case in vector["cardDate"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let at = case["at"].as_i64().unwrap();
            let mut row = segment("c1", 1, "closed", "idle", at);
            row.first_at = Some(at);
            let now = case["now"].as_i64().unwrap();
            assert_eq!(
                topic_card(&row, &[], now, &tz(case)).date,
                case["expect"],
                "{name}"
            );
        }
        // Every row of the table, at the columns the row names: a row of
        // the card's own line count through the card, any other through the
        // rule the card calls. No row is compared against another's width.
        let wide = abstract_cols(abstract_width(MAX_CONTENT_WIDTH));
        let mut card_widths = std::collections::BTreeSet::new();
        for case in vector["summaryAbstract"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let lines = case["lines"].as_u64().unwrap() as usize;
            let cols = case["cols"].as_u64().unwrap() as usize;
            let summary = case["summary"].as_str();
            let want = case["expect"].as_str().unwrap();
            if lines != ABSTRACT_LINES {
                assert_eq!(
                    topic_summary_abstract(summary.unwrap_or_default(), lines, cols).0,
                    want,
                    "{name}"
                );
                continue;
            }
            let mut row = segment("c1", 1, "closed", "idle", 1);
            row.summary = summary.map(str::to_owned);
            let card = topic_card(&row, &[], NOW, &Utc);
            assert_eq!(
                card.resting_abstract(cols).as_deref(),
                (!want.is_empty()).then_some(want),
                "{name}"
            );
            card_widths.insert(cols);
            // The card in the full column is a wide card: it says what the
            // table's wide rows say.
            if cols == TOPIC_ABSTRACT_COLS {
                assert_eq!(
                    card.resting_abstract(wide).as_deref(),
                    (!want.is_empty()).then_some(want),
                    "{name}: in the full column"
                );
            }
        }
        // The table holds the card at its wide size and at narrower ones.
        assert!(
            card_widths.contains(&TOPIC_ABSTRACT_COLS),
            "{card_widths:?}"
        );
        assert!(
            card_widths
                .iter()
                .any(|cols| (1..TOPIC_ABSTRACT_COLS).contains(cols)),
            "{card_widths:?}"
        );
        // The width arithmetic, where a case is drawn at the card's size:
        // the card's columns are the rule's, up to a wide card's.
        let mut at_card_size = 0;
        for case in vector["abstractCols"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            if case["fontPx"].as_f64() != Some(f64::from(ABSTRACT_FONT_PX)) {
                continue;
            }
            at_card_size += 1;
            let want = (case["expect"].as_u64().unwrap() as usize).min(TOPIC_ABSTRACT_COLS);
            assert_eq!(
                abstract_cols(case["widthPx"].as_f64().unwrap() as f32),
                want,
                "{name}"
            );
        }
        assert!(at_card_size > 0, "no abstractCols case at the card's size");
        for case in vector["cardDetail"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let row: BotSegment = serde_json::from_value(case["segment"].clone()).unwrap();
            let decisions: Vec<BotDecision> = (0..case["decisions"].as_u64().unwrap())
                .map(|n| decision(&format!("d{n}"), &row.id, 100 + n as i64))
                .collect();
            let card = topic_card(&row, &decisions, NOW, &tz(case));
            assert_eq!(card.detail, case["expect"], "{name}");
        }
        for case in vector["cardDecisions"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let decisions: Vec<BotDecision> =
                serde_json::from_value(case["decisions"].clone()).unwrap();
            let row = segment(case["segmentId"].as_str().unwrap(), 1, "closed", "idle", 1);
            let card = topic_card(&row, &decisions, NOW, &Utc);
            // The card holds them all, in order, with the words under them.
            let texts: Vec<String> = card.decisions.iter().map(|d| d.text.clone()).collect();
            let want: Vec<String> = case["expect"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| format!("decision {}", id.as_str().unwrap()))
                .collect();
            assert_eq!(texts, want, "{name}");
            // Resting, it only counts them — and says nothing with none.
            assert_eq!(card.count_line.is_none(), texts.is_empty(), "{name}");
        }
        // Markdown as card text: what a resting card cuts its abstract
        // from (the opened card draws the markdown itself).
        for case in vector["plainText"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let mut row = segment("c1", 1, "closed", "idle", 1);
            row.summary = case["markdown"].as_str().map(str::to_owned);
            let card = topic_card(&row, &[], NOW, &Utc);
            let want = case["paragraph"].as_str().unwrap();
            // A budget that holds the whole paragraph: the abstract is it.
            let whole = card.resting_abstract(4 * want.chars().count() + 8);
            assert_eq!(whole.as_deref().unwrap_or(""), want, "{name}");
        }
        // The whole resting shape, as iOS reads it too.
        for case in vector["restingCard"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let mut row = segment("c1", 1, "closed", "idle", 1);
            row.title = case["title"].as_str().map(str::to_owned);
            row.summary = case["summary"].as_str().map(str::to_owned);
            let decisions: Vec<BotDecision> = case["decisions"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(n, d)| {
                    serde_json::from_value(serde_json::json!({
                        "id": format!("d{n}"), "botId": "b", "at": n + 1, "recordedAt": n + 1,
                        "text": d["text"], "words": d["words"], "segmentId": "c1", "chatId": "c1",
                    }))
                    .unwrap()
                })
                .collect();
            let card = topic_card(&row, &decisions, NOW, &Utc);
            let expect = &case["expect"];
            assert_eq!(card.title, case["title"], "{name}");
            let cols = case["cols"].as_u64().unwrap() as usize;
            assert_eq!(
                serde_json::json!(card.resting_abstract(cols)),
                expect["abstract"],
                "{name}: abstract"
            );
            assert_eq!(
                serde_json::json!(card.count_line),
                expect["countLine"],
                "{name}: count line"
            );
            let shown: Vec<serde_json::Value> = card
                .decisions
                .iter()
                .map(|d| serde_json::json!({"text": d.text, "words": d.words}))
                .collect();
            assert_eq!(
                serde_json::Value::Array(shown),
                expect["decisions"],
                "{name}: decisions"
            );
        }
    }

    /// A card's columns from its width: the full column is a wide card (and
    /// no more than one, though it has room for 113), and under 575 px of
    /// text every 6.25 px is a column less.
    #[test]
    fn a_cards_columns_follow_its_width() {
        assert_eq!(abstract_width(MAX_CONTENT_WIDTH), 710.0);
        assert_eq!(topic_abstract_cols(710.0, f64::from(ABSTRACT_FONT_PX)), 113);
        assert_eq!(abstract_cols(710.0), TOPIC_ABSTRACT_COLS);
        assert_eq!(abstract_cols(575.0), TOPIC_ABSTRACT_COLS);
        assert_eq!(abstract_cols(574.0), 91);
        assert_eq!(abstract_cols(378.0), 60);
        assert_eq!(abstract_cols(6.0), 0);
        assert_eq!(abstract_cols(0.0), 0);
        assert_eq!(abstract_cols(-26.0), 0);
        // Narrower says less, and never by cutting a sentence the wider
        // card finished.
        let mut row = segment("c1", 1, "closed", "idle", 1);
        row.summary = Some(SUMMARY.into());
        let card = topic_card(&row, &[], NOW, &Utc);
        let wide = card.resting_abstract(TOPIC_ABSTRACT_COLS).unwrap();
        let narrow = card.resting_abstract(60).unwrap();
        assert_eq!(
            wide,
            "The idle bill came from alarms the rooms kept setting for themselves. \
             The heartbeat each device sent every thirty seconds made up the rest of it."
        );
        assert_eq!(
            narrow,
            "The idle bill came from alarms the rooms kept setting for themselves."
        );
    }

    /// A summary of three sentences: 69, 75 and 65 columns.
    const SUMMARY: &str = "The idle bill came from alarms the rooms kept setting for themselves. \
        The heartbeat each device sent every thirty seconds made up the rest of it. \
        Both are gone now, and the phone stops polling in the background.";

    /// A transcript in a window `width` px wide whose workspace has one
    /// earlier topic (`c1`, with [`SUMMARY`] and four decisions) above the
    /// current one.
    struct CardRig {
        transcript: Entity<Transcript>,
        visual: gpui::VisualTestContext,
    }

    impl CardRig {
        fn new(cx: &mut gpui::TestAppContext, width: f32) -> Self {
            Self::with(cx, width, SummaryState::Done, None, SUMMARY)
        }

        /// A rig whose card's summary is in `state` (`Fallback` offers
        /// Summarize again beside Open), with `title` if given.
        fn with(
            cx: &mut gpui::TestAppContext,
            width: f32,
            summary_state: SummaryState,
            title: Option<&str>,
            summary: &str,
        ) -> Self {
            let state = cx.update(|cx| {
                cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
                let state = cx.new(|_| AppState::new());
                state.update(cx, |s, _| {
                    let mut closed = segment("c1", 1, "closed", "first", 1_764_230_400_000);
                    closed.summary = Some(summary.into());
                    closed.summary_state = summary_state;
                    closed.title = title.map(str::to_owned);
                    s.bots = vec![bot("b", "c2")];
                    s.bot_records.segments =
                        vec![closed, segment("c2", 2, "open", "idle", 1_764_316_800_000)];
                    s.bot_records.decisions = (0..4)
                        .map(|n| decision(&format!("d{n}"), "c1", 100 + n))
                        .collect();
                    s.selected_chat = Some("c2".into());
                    s.set_transcript(vec![SessionMessageEntry {
                        id: "m1".into(),
                        role: MessageRole::User,
                        parts: vec![MessagePart::Text {
                            id: "m1#t".into(),
                            text: "hello".into(),
                            agent_text: None,
                        }],
                        ..crate::test_fixtures::entry()
                    }]);
                });
                state
            });
            let window = cx.open_window(gpui::size(px(width), px(600.0)), |_, cx| {
                Transcript::new(state.clone(), gpui::WeakEntity::new_invalid(), cx)
            });
            let transcript = window.root(cx).unwrap();
            let mut rig = CardRig {
                transcript,
                visual: gpui::VisualTestContext::from_window(window.into(), cx),
            };
            rig.transcript.update(&mut rig.visual, |t, cx| {
                let s = state.read(cx);
                let bot = s.bots.first().expect("bot");
                t.topics.lead_override = Some(topic_lead(
                    bot,
                    &s.bot_records.segments,
                    &s.bot_records.decisions,
                    None,
                    NOW,
                    &chrono::Utc,
                ));
                t.sync(cx);
            });
            rig.frames(4);
            rig
        }

        fn frames(&mut self, n: usize) {
            for _ in 0..n {
                self.visual.update(|w, cx| {
                    w.simulate_next_frame(cx);
                });
                self.visual.run_until_parked();
                self.visual.update(|w, cx| {
                    w.refresh();
                    w.draw(cx).clear();
                });
                self.visual.run_until_parked();
            }
        }

        /// The columns the card cuts its abstract for, and the width it
        /// measured them from.
        fn cols(&mut self) -> (usize, Option<f32>) {
            self.transcript.update(&mut self.visual, |t, cx| {
                (t.topic_abstract_cols(cx), t.topics.text_width.get())
            })
        }

        /// The painted abstract's width.
        fn abstract_px(&mut self) -> f32 {
            f32::from(
                self.visual
                    .debug_bounds("topic-abstract-c1")
                    .expect("the card draws its abstract")
                    .size
                    .width,
            )
        }
    }

    /// The card cuts its abstract for the width its own layout gives the
    /// text — with nothing but that layout to tell it (no shell here sets a
    /// viewport size) — and cuts it again when the window is resized.
    #[gpui::test]
    fn the_card_measures_the_width_it_cuts_its_abstract_for(cx: &mut gpui::TestAppContext) {
        // A window with room for the whole column: a wide card.
        let mut rig = CardRig::new(cx, 900.0);
        let painted = rig.abstract_px();
        assert_eq!(
            painted,
            abstract_width(MAX_CONTENT_WIDTH),
            "the full column"
        );
        assert_eq!(rig.cols(), (TOPIC_ABSTRACT_COLS, Some(painted)));
        // Narrowed: the columns are the ones the painted text really has.
        rig.visual.simulate_resize(gpui::size(px(500.0), px(600.0)));
        rig.frames(4);
        let painted = rig.abstract_px();
        // The window less the row's gutters and the card's own insets.
        assert_eq!(painted, abstract_width(500.0 - 2.0 * 48.0));
        let (cols, measured) = rig.cols();
        assert_eq!(measured, Some(painted));
        assert_eq!(cols, 60);
        assert_eq!(
            cols,
            topic_abstract_cols(f64::from(painted), f64::from(ABSTRACT_FONT_PX))
        );
        // And widened again, it is a wide card again.
        rig.visual.simulate_resize(gpui::size(px(900.0), px(600.0)));
        rig.frames(4);
        assert_eq!(rig.cols().0, TOPIC_ABSTRACT_COLS);
    }

    /// A tile the shell has measured cuts its first frame's abstract for
    /// that width already: the column less the card's insets.
    #[gpui::test]
    fn an_unpainted_card_goes_by_the_tiles_column(cx: &mut gpui::TestAppContext) {
        let mut rig = CardRig::new(cx, 500.0);
        rig.transcript.update(&mut rig.visual, |t, cx| {
            t.topics.text_width.set(None);
            assert_eq!(t.topic_abstract_cols(cx), TOPIC_ABSTRACT_COLS);
            t.set_viewport_size(500.0, 600.0, cx);
            assert_eq!(t.topic_abstract_cols(cx), 60);
        });
    }

    /// The card is the one gesture: a click on its count line is a click on
    /// the card and unfolds it, where every decision is listed; nothing else
    /// on a resting card takes a click, and Open is not drawn until the row
    /// is hovered.
    #[gpui::test]
    fn the_count_line_is_the_cards_own_click(cx: &mut gpui::TestAppContext) {
        let mut rig = CardRig::new(cx, 900.0);
        let events = std::rc::Rc::new(std::cell::Cell::new(0usize));
        rig.visual.update(|_, cx| {
            let events = events.clone();
            cx.subscribe(&rig.transcript, move |_, _: &TranscriptEvent, _| {
                events.set(events.get() + 1)
            })
            .detach();
        });
        assert!(rig.visual.debug_bounds("topic-open-c1").is_none());
        // At rest: no decision is drawn, only the line that counts them.
        assert!(rig.visual.debug_bounds("topic-decisions-c1").is_none());
        let count = rig
            .visual
            .debug_bounds("topic-count-c1")
            .expect("four decisions, counted on one line");
        rig.visual
            .simulate_click(count.center(), gpui::Modifiers::none());
        rig.frames(2);
        let open = rig
            .transcript
            .read_with(&rig.visual, |t, _| t.topics.open_summaries.contains("c1"));
        assert!(open, "a click on the count line unfolds the card");
        assert_eq!(events.get(), 0, "and does nothing else");
        // Unfolded, every decision is listed and nothing is left to count.
        assert!(rig.visual.debug_bounds("topic-count-c1").is_none());
        assert!(rig.visual.debug_bounds("topic-decisions-c1").is_some());
        assert!(rig.visual.debug_bounds("topic-open-c1").is_some());
    }

    /// Hovering a card draws its actions over the end of its title row and
    /// moves nothing: the header, the title and the abstract keep their
    /// bounds to the pixel, with one action (Open) and with two (Open and
    /// Summarize again). The title spans the whole row, hovered or not —
    /// nothing is held back for the actions — and they cover its end, where
    /// the title has faded out by the time they begin.
    #[gpui::test]
    fn hovering_a_card_moves_nothing(cx: &mut gpui::TestAppContext) {
        let long = "A long title that runs well past the width of the card so that it \
                    has to be truncated somewhere near the actions at its right end";
        for (summary_state, actions) in [(SummaryState::Done, 1), (SummaryState::Fallback, 2)] {
            let fallback = actions == 2;
            let mut rig = CardRig::with(cx, 900.0, summary_state, Some(long), SUMMARY);
            let bounds = |rig: &mut CardRig| {
                ["topic-header-c1", "topic-title-c1", "topic-abstract-c1"]
                    .map(|key| rig.visual.debug_bounds(key).expect(key))
            };
            let resting = bounds(&mut rig);
            assert!(rig.visual.debug_bounds("topic-actions-c1").is_none());
            let card = rig.visual.debug_bounds("topic-header-c1").unwrap();
            rig.visual
                .simulate_mouse_move(card.center(), None, gpui::Modifiers::none());
            rig.frames(2);
            let hovered = rig
                .transcript
                .read_with(&rig.visual, |t, _| t.hovered_entry.clone());
            assert_eq!(
                hovered.map(|(row, _)| row.to_string()).as_deref(),
                Some("topic-card:c1"),
                "the pointer is over the card"
            );
            let drawn = rig
                .visual
                .debug_bounds("topic-actions-c1")
                .expect("hovered: the actions show");
            assert!(
                rig.visual.debug_bounds("topic-open-c1").is_some(),
                "{actions} action(s)"
            );
            assert_eq!(
                bounds(&mut rig),
                resting,
                "{actions} action(s): nothing moved"
            );
            let [header, title, _] = resting;
            let right = |b: gpui::Bounds<gpui::Pixels>| f32::from(b.origin.x + b.size.width);
            // The title runs to the row's end: no room is kept for the
            // actions.
            assert_eq!(
                right(title),
                right(header),
                "{actions} action(s): the title spans the row"
            );
            // The actions cover the title's end, and the title is faded out
            // exactly where they begin.
            let start = f32::from(drawn.origin.x);
            assert!(
                start < right(title) && right(drawn) >= right(title),
                "{actions} action(s): {drawn:?} covers the end of {title:?}"
            );
            assert!(
                (right(header) - title_fade_inset(fallback) - start).abs() < 0.5,
                "{actions} action(s): the fade ends at {}, the actions start at {start}",
                right(header) - title_fade_inset(fallback)
            );
            // And they sit on the title's line.
            assert!(drawn.origin.y < header.origin.y + header.size.height);
            assert!(drawn.origin.y + drawn.size.height > header.origin.y);
        }
    }

    /// Enter pressed and released: gpui's keyboard click on the focused
    /// element.
    fn press_enter(rig: &mut CardRig) {
        use gpui::InputEvent as _;
        let keystroke = gpui::Keystroke::parse("enter").unwrap();
        rig.visual.simulate_keystrokes("enter");
        rig.visual.update(|window, cx| {
            window.dispatch_event(gpui::KeyUpEvent { keystroke }.to_platform_input(), cx);
        });
        rig.visual.run_until_parked();
    }

    /// Keyboard focus on a resting card shows its actions exactly as hover
    /// does: the same overlay at the same bounds, nothing else moved. Tab
    /// goes on to each action (Enter there is the action's click) and
    /// Shift-Tab comes back to the card; once the mouse moves, focus alone
    /// no longer shows them.
    #[gpui::test]
    fn keyboard_focus_shows_the_actions_as_hover_does(cx: &mut gpui::TestAppContext) {
        let long = "A long title that runs well past the width of the card so that it \
                    has to be truncated somewhere near the actions at its right end";
        for (summary_state, actions) in [(SummaryState::Done, 1), (SummaryState::Fallback, 2)] {
            let keys = [
                "topic-header-c1",
                "topic-title-c1",
                "topic-abstract-c1",
                "topic-actions-c1",
                "topic-open-c1",
            ];
            let bounds = |rig: &mut CardRig| keys.map(|key| rig.visual.debug_bounds(key));
            // Hovered, in a rig of its own.
            let mut hover = CardRig::with(cx, 900.0, summary_state, Some(long), SUMMARY);
            let resting = bounds(&mut hover);
            assert!(resting[3].is_none(), "{actions} action(s): none at rest");
            let header = hover.visual.debug_bounds("topic-header-c1").unwrap();
            hover
                .visual
                .simulate_mouse_move(header.center(), None, gpui::Modifiers::none());
            hover.frames(2);
            let hovered = bounds(&mut hover);
            assert!(
                hovered[3].is_some(),
                "{actions} action(s): hover shows them"
            );

            // Focused from the keyboard, with the pointer nowhere near.
            let mut rig = CardRig::with(cx, 900.0, summary_state, Some(long), SUMMARY);
            let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
            rig.visual.update(|_, cx| {
                let events = events.clone();
                cx.subscribe(&rig.transcript, move |_, event: &TranscriptEvent, _| {
                    events.borrow_mut().push(match event {
                        TranscriptEvent::OpenTopic { segment_id } => format!("open {segment_id}"),
                        TranscriptEvent::RetryTopicSummary { segment_id } => {
                            format!("again {segment_id}")
                        }
                        _ => "other".into(),
                    })
                })
                .detach();
            });
            let (history, card) = rig.transcript.read_with(&rig.visual, |t, _| {
                (t.focus.clone(), t.topics.focus.get("c1").cloned())
            });
            let card = card.expect("the card has its focus handle");
            // A click in the history focuses it; Tab goes on from there.
            rig.visual.update(|window, cx| window.focus(&history, cx));
            rig.visual.simulate_keystrokes("tab");
            rig.frames(2);
            let on_card = rig.visual.update(|window, _| card.is_focused(window));
            assert!(on_card, "{actions} action(s): Tab reaches the card");
            assert_eq!(
                bounds(&mut rig),
                hovered,
                "{actions} action(s): focus draws what hover draws, where hover draws it"
            );
            assert_eq!(
                bounds(&mut rig)[..3],
                resting[..3],
                "{actions} action(s): nothing moved"
            );
            let open = rig
                .transcript
                .read_with(&rig.visual, |t, _| t.topics.open_summaries.contains("c1"));
            assert!(!open, "focus doesn't unfold the card");

            // Tab: Open, then (on a fallback summary) Summarize again, each
            // inside the card, with the actions still shown.
            rig.visual.simulate_keystrokes("tab");
            rig.frames(2);
            let inside = rig
                .visual
                .update(|window, cx| card.contains_focused(window, cx) && !card.is_focused(window));
            assert!(inside, "{actions} action(s): Tab reaches Open");
            assert!(rig.visual.debug_bounds("topic-actions-c1").is_some());
            press_enter(&mut rig);
            rig.frames(2);
            assert_eq!(*events.borrow(), vec!["open c1".to_string()]);
            if actions == 2 {
                rig.visual.simulate_keystrokes("tab");
                rig.frames(2);
                assert!(rig.visual.debug_bounds("topic-actions-c1").is_some());
                press_enter(&mut rig);
                rig.frames(2);
                assert_eq!(
                    *events.borrow(),
                    vec!["open c1".to_string(), "again c1".to_string()],
                    "Tab reaches Summarize again"
                );
                rig.visual.simulate_keystrokes("shift-tab");
                rig.frames(2);
            }
            // Tab past the last card's last action moves on to where the
            // chat goes on (the shell's composer; here a stand-in), instead
            // of wrapping back to the first card.
            let out = rig.visual.update(|_, cx| cx.focus_handle());
            rig.transcript.update(&mut rig.visual, |t, _| {
                let out = out.clone();
                t.set_tab_out(std::rc::Rc::new(move |window, cx| window.focus(&out, cx)));
            });
            if actions == 2 {
                // On to Summarize again, the card's last stop.
                rig.visual.simulate_keystrokes("tab");
                rig.frames(2);
            }
            rig.visual.simulate_keystrokes("tab");
            rig.frames(2);
            let moved_on = rig
                .visual
                .update(|window, cx| out.is_focused(window) && !card.contains_focused(window, cx));
            assert!(
                moved_on,
                "{actions} action(s): Tab after the last card moves on"
            );
            // Back on the card, and Tab to Open again.
            rig.visual.update(|window, cx| window.focus(&card, cx));
            rig.frames(2);
            rig.visual.simulate_keystrokes("tab");
            rig.frames(2);
            // Shift-Tab: back on the card.
            rig.visual.simulate_keystrokes("shift-tab");
            rig.frames(2);
            let on_card = rig.visual.update(|window, _| card.is_focused(window));
            assert!(on_card, "{actions} action(s): Shift-Tab comes back");
            assert!(rig.visual.debug_bounds("topic-actions-c1").is_some());
            // The mouse moves, away from the card: hover decides again.
            rig.visual.simulate_mouse_move(
                gpui::point(px(450.0), px(590.0)),
                None,
                gpui::Modifiers::none(),
            );
            rig.frames(2);
            assert!(
                rig.visual.debug_bounds("topic-actions-c1").is_none(),
                "{actions} action(s): a mouse move hands the actions back to hover"
            );
            // Shift-Tab onto the card from outside it (the history: the
            // card is the last stop while its actions are hidden) goes on to
            // its last action, where Tab coming forward would have left it.
            rig.visual.update(|window, cx| window.focus(&history, cx));
            rig.frames(2);
            rig.visual.simulate_keystrokes("shift-tab");
            rig.frames(2);
            let inside = rig
                .visual
                .update(|window, cx| card.contains_focused(window, cx) && !card.is_focused(window));
            assert!(
                inside,
                "{actions} action(s): Shift-Tab from outside reaches the last action"
            );
            assert!(rig.visual.debug_bounds("topic-actions-c1").is_some());
            press_enter(&mut rig);
            rig.frames(2);
            let last = if actions == 2 { "again c1" } else { "open c1" };
            assert_eq!(
                events.borrow().last().map(String::as_str),
                Some(last),
                "{actions} action(s): Enter there is the last action's click"
            );
            // Shift-Tab from there: back on the card, not on to a stop
            // before it.
            rig.visual.simulate_keystrokes("shift-tab");
            rig.frames(2);
            if actions == 2 {
                rig.visual.simulate_keystrokes("shift-tab");
                rig.frames(2);
            }
            let on_card = rig.visual.update(|window, _| card.is_focused(window));
            assert!(
                on_card,
                "{actions} action(s): Shift-Tab walks back to the card"
            );
            // Enter on the card is its own click: it unfolds, and folds again.
            let unfolded = |rig: &mut CardRig| {
                rig.transcript
                    .read_with(&rig.visual, |t, _| t.topics.open_summaries.contains("c1"))
            };
            press_enter(&mut rig);
            rig.frames(2);
            assert!(
                unfolded(&mut rig),
                "{actions} action(s): Enter unfolds the card"
            );
            press_enter(&mut rig);
            rig.frames(2);
            assert!(
                !unfolded(&mut rig),
                "{actions} action(s): Enter folds it again"
            );
        }
    }

    /// The opened card draws its summary as markdown, and a link in it is
    /// the link's click, not the card's: it opens (through the transcript's
    /// own link handler) and the card stays open.
    #[gpui::test]
    fn an_opened_summary_is_markdown_and_its_links_are_their_own(cx: &mut gpui::TestAppContext) {
        let summary = "[Report](https://example.com/r) ends it.\n\n### Next\n\n- one\n- `two`";
        let mut rig = CardRig::with(cx, 900.0, SummaryState::Done, None, summary);
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        rig.transcript.update(&mut rig.visual, |t, _| {
            let opened = opened.clone();
            t.set_link_handler(std::rc::Rc::new(move |url, _, _| {
                opened.borrow_mut().push(url.to_string());
                true
            }));
        });
        // Resting: the plain abstract, no markdown.
        assert!(rig.visual.debug_bounds("topic-summary-c1").is_none());
        let abstract_ = rig.visual.debug_bounds("topic-abstract-c1").unwrap();
        rig.visual
            .simulate_click(abstract_.center(), gpui::Modifiers::none());
        rig.frames(2);
        let is_open = |rig: &mut CardRig| {
            rig.transcript
                .read_with(&rig.visual, |t, _| t.topics.open_summaries.contains("c1"))
        };
        assert!(is_open(&mut rig), "a click unfolds the card");
        assert!(rig.visual.debug_bounds("topic-abstract-c1").is_none());
        let drawn = rig
            .visual
            .debug_bounds("topic-summary-c1")
            .expect("opened: the summary, as markdown");
        // Four blocks (a paragraph, a heading, a list of two) stand taller
        // than the two lines the abstract had.
        assert!(
            drawn.size.height > abstract_.size.height + px(30.0),
            "{drawn:?} vs {abstract_:?}"
        );
        let parsed = rig.transcript.read_with(&rig.visual, |t, _| {
            t.topics
                .summary_trees
                .get("c1")
                .map(|(_, tree)| tree.blocks.len())
        });
        assert_eq!(parsed, Some(3), "paragraph, heading, list");
        // The link is the summary's first word.
        let on_link = drawn.origin + gpui::point(px(12.0), px(9.0));
        rig.visual.simulate_click(on_link, gpui::Modifiers::none());
        rig.frames(2);
        assert_eq!(*opened.borrow(), vec!["https://example.com/r".to_string()]);
        assert!(is_open(&mut rig), "a link doesn't fold the card");
        // Anywhere else on it, a click still folds it.
        let below = rig.visual.debug_bounds("topic-header-c1").unwrap().center();
        rig.visual.simulate_click(below, gpui::Modifiers::none());
        rig.frames(2);
        assert!(!is_open(&mut rig), "the card's own click folds it");
    }

    /// The vector's `labels` as the desktop shows them: the span and size in
    /// the topic panel's note (a card keeps them for its detail line alone,
    /// `quiet_card_vectors`), the divider's label and reason in the lead
    /// (the words are cypher_proto's; iOS reads the same cases).
    #[test]
    fn labels_vectors() {
        let labels = &vector()["labels"];
        let tz = |case: &serde_json::Value| {
            chrono::FixedOffset::east_opt(case["utcOffsetMinutes"].as_i64().unwrap() as i32 * 60)
                .unwrap()
        };
        for case in labels["spans"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let row = segment("c1", 1, "closed", "idle", case["first"].as_i64().unwrap());
            assert_eq!(
                cypher_proto::topic_span(row.opened_at, case["last"].as_i64(), &tz(case)),
                case["expect"],
                "{name}"
            );
        }
        for case in labels["dividers"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let rows = [
                segment("c1", 1, "closed", "first", 0),
                segment("c2", 2, "open", "idle", case["at"].as_i64().unwrap()),
            ];
            let lead = topic_lead(&bot("b", "c2"), &rows, &[], None, NOW, &tz(case));
            let Some(TopicLead::Divider(divider)) = lead.get(1) else {
                panic!("{name}: no divider");
            };
            assert_eq!(divider.label, case["expect"], "{name}");
        }
        for case in labels["reasons"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let current: BotSegment = serde_json::from_value(case["segment"].clone()).unwrap();
            let Some(prev) =
                serde_json::from_value::<Option<BotSegment>>(case["prev"].clone()).unwrap()
            else {
                continue;
            };
            let mut open = current.clone();
            open.state = cypher_proto::SegmentState::Open;
            let lead = topic_lead(&bot("b", &open.id), &[prev, open], &[], None, NOW, &Utc);
            let Some(TopicLead::Divider(divider)) = lead.get(1) else {
                panic!("{name}: no divider");
            };
            assert_eq!(divider.reason.as_deref(), case["expect"].as_str(), "{name}");
        }
        for case in labels["counts"].as_array().unwrap() {
            if let Some(n) = case["messages"].as_u64() {
                assert_eq!(
                    cypher_proto::topic_messages_label(n as u32).as_deref(),
                    case["expect"].as_str(),
                    "{n}"
                );
            }
        }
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
            NOW,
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
        let lead = topic_lead(&bot, &[range, second], &[], None, NOW, &Utc);
        let TopicLead::Divider(between) = &lead[1] else {
            panic!("no divider");
        };
        assert_eq!(between.digest_chat, None);
    }

    #[test]
    fn host_transfer_divider_reads_moved_to_a_new_host() {
        let bot = bot("b", "c2");
        let prev = segment("c1", 1, "closed", "first", 1_000);
        let cur = segment("c2", 2, "open", "hostTransfer", 2_000);
        let lead = topic_lead(&bot, &[prev.clone(), cur], &[], None, NOW, &Utc);
        let TopicLead::Divider(divider) = &lead[1] else {
            panic!("expected divider for hostTransfer segment");
        };
        assert_eq!(divider.segment_id, "c2");
        assert_eq!(divider.reason.as_deref(), Some("moved to a new host"));
        assert_eq!(divider.digest_chat.as_deref(), Some("c2"));

        // Before the new segment row arrives, the opening post still names the
        // host transfer divider cleanly.
        let post_entry = SessionMessageEntry {
            id: "topic-c2".into(),
            role: cypher_doc::MessageRole::Assistant,
            created_at: 2_000,
            parts: vec![MessagePart::Post {
                id: "p".into(),
                text: "Workspace moved from MacBook Pro to Linux Box.".into(),
                from: cypher_proto::BotPost::Topic {
                    segment_id: "c2".into(),
                    prev_segment_id: Some("c1".into()),
                    reason: SegmentReason::HostTransfer,
                },
            }],
            ..crate::test_fixtures::entry()
        };
        let post = opening_post(&[post_entry], "c2");
        assert_eq!(post, Some((2_000, SegmentReason::HostTransfer)));
        let lead = topic_lead(&bot, &[prev], &[], post, NOW, &Utc);
        let TopicLead::Divider(divider) = &lead[1] else {
            panic!("expected divider from opening post");
        };
        assert_eq!(divider.reason.as_deref(), Some("moved to a new host"));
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

    #[test]
    fn live_topic_lead_returns_only_current_divider_for_open_topics() {
        let mut state = AppState::new();
        let make_chat = |id: &str, bot: cypher_proto::BotChat| {
            let mut c = crate::test_fixtures::chat();
            c.id = id.into();
            c.bot = Some(bot);
            c
        };
        let main_chat = make_chat("c2", cypher_proto::BotChat::owner("b"));
        let parallel_chat = make_chat("c3", cypher_proto::BotChat::owner("b"));
        let archived_chat = make_chat(
            "c1",
            cypher_proto::BotChat::thread(
                "b",
                cypher_proto::BotOrigin::Owner,
                cypher_proto::BotThread::Segment,
            ),
        );
        let hidden_chat = make_chat(
            "work-1",
            cypher_proto::BotChat::thread(
                "b",
                cypher_proto::BotOrigin::Owner,
                cypher_proto::BotThread::Work {
                    work_id: "w1".into(),
                },
            ),
        );
        state.chats = vec![main_chat, parallel_chat, archived_chat, hidden_chat];
        state.bots = vec![bot("b", "c2")];
        state.bot_records.segments = vec![
            segment("c1", 1, "closed", "first", 1_764_230_400_000),
            segment("c2", 2, "open", "idle", 1_764_316_800_000),
            segment("c3", 3, "open", "owner", 1_764_320_400_000),
        ];

        // Primary open topic: only its own divider, never historical cards.
        state.selected_chat = Some("c2".into());
        let primary = Transcript::topic_lead_of(&state);
        assert_eq!(primary.len(), 1);
        match &primary[0] {
            TopicLead::Divider(d) => {
                assert_eq!(d.segment_id, "c2");
                assert_eq!(d.digest_chat.as_deref(), Some("c2"));
            }
            TopicLead::Card(_) => panic!("live transcript must not emit historical cards"),
        }

        // Parallel open topic (chat_id != bot.chat_id): also gets its own single divider.
        state.selected_chat = Some("c3".into());
        let parallel = Transcript::topic_lead_of(&state);
        assert_eq!(parallel.len(), 1);
        match &parallel[0] {
            TopicLead::Divider(d) => {
                assert_eq!(d.segment_id, "c3");
                assert_eq!(d.reason.as_deref(), Some("you started it"));
                assert_eq!(d.digest_chat.as_deref(), Some("c3"));
            }
            TopicLead::Card(_) => panic!("live transcript must not emit historical cards"),
        }

        // Archived read-only peek and hidden threads get no topic lead.
        state.selected_chat = Some("c1".into());
        assert!(Transcript::topic_lead_of(&state).is_empty());
        state.selected_chat = Some("work-1".into());
        assert!(Transcript::topic_lead_of(&state).is_empty());

        // First/only topic of a workspace gets no divider.
        state.bot_records.segments = vec![segment("c2", 1, "open", "first", 1_764_316_800_000)];
        state.selected_chat = Some("c2".into());
        assert!(Transcript::topic_lead_of(&state).is_empty());
    }
}
