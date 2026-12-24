//! A workspace chat in topics (docs/design/workspace-segments.md): the index
//! (`botSegments` rows), the owner's decisions (`botDecisions` rows), the
//! workspace's topic settings and the pure rules both clients and the engine
//! share (protocol/vectors/workspace-topics-v1.json).
//!
//! A topic is a chat of its own. While it is current, `Bot.chat_id` names it
//! and its marker's thread is `Main`; once closed its marker reads
//! [`crate::BotThread::Segment`], which shipped clients decode as `Unknown`
//! (shown nowhere). Every row here is written by the workspace's host only,
//! except a decision's two owner fields ([`BotDecision::OWNER_FIELDS`]).

use serde::{Deserialize, Serialize};

use crate::Bot;

pub const KIND_BOT_SEGMENTS: &str = "botSegments";
pub const KIND_BOT_DECISIONS: &str = "botDecisions";

pub const TOPIC_TITLE_MAX: usize = 120;
pub const TOPIC_SUMMARY_MAX: usize = 1_500;
pub const DECISION_TEXT_MAX: usize = 300;
pub const DECISION_WORDS_MAX: usize = 200;
pub const DECISIONS_ACTIVE_MAX: usize = 300;
/// Parallel topics stay open by default (`0` = off) so stepping away never
/// silently archives an in-progress topic. Owners can opt into an idle
/// auto-archive period in Workspace settings.
pub const DEFAULT_IDLE_MINUTES: u32 = 0;
/// Fallback idle-gap threshold (6 h) used only when splitting a legacy
/// pre-topics monolithic workspace chat into historical ranges.
pub const LEGACY_MIGRATION_IDLE_MINUTES: u32 = 360;
pub const SOFT_BYTES: u64 = 1 << 20;
pub const HARD_BYTES: u64 = 4 << 20;
pub const IDLE_MIN_OWNER_MESSAGES: u32 = 4;
pub const IDLE_MIN_BYTES: u64 = 64 << 10;
pub const SOFT_QUIET_MS: i64 = 15 * 60_000;
/// A migrated range over [`HARD_BYTES`] splits at its largest gap between
/// owner messages when that gap is at least this long (§9.2 rule 3).
pub const SPLIT_MIN_GAP_MS: i64 = 30 * 60_000;
/// The entry id of a topic's opening post: `topic-<segment id>`.
pub const TOPIC_POST_PREFIX: &str = "topic-";

/// The entry id of the post that opens `segment_id`.
pub fn topic_post_id(segment_id: &str) -> String {
    format!("{TOPIC_POST_PREFIX}{segment_id}")
}

/// One topic of a workspace chat (a `botSegments` row). Host-written only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSegment {
    /// The chat id for a whole-doc topic; `<chatId>:<n>` for a range of a legacy doc.
    pub id: String,
    pub bot_id: String,
    /// The doc (chat2 room) that holds it.
    pub chat_id: String,
    /// 1-based order in the workspace.
    pub seq: u32,
    #[serde(default)]
    pub state: SegmentState,
    #[serde(default)]
    pub reason: SegmentReason,
    pub opened_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<i64>,
    /// A legacy doc's range: first and last entry id, inclusive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<SegmentRange>,
    /// First and last entry times (epoch ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_at: Option<i64>,
    #[serde(default)]
    pub entries: u32,
    #[serde(default)]
    pub owner_messages: u32,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub summary_state: SummaryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<TopicPass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal: Option<SegmentSeal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev: Option<String>,
    /// Set when it starts closing: the topic after it (a resumed rollover reuses it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// Linked worktree path created by the host when this topic's direct
    /// project work needed isolation from another open topic writing to the
    /// same checkout. Host-written only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
}

impl BotSegment {
    /// A range of a legacy doc rather than a whole doc.
    pub fn is_range(&self) -> bool {
        self.range.is_some() || self.id != self.chat_id
    }

    pub fn clamp(&mut self) {
        self.title = self
            .title
            .as_deref()
            .map(|t| crate::clip(t, TOPIC_TITLE_MAX))
            .filter(|t| !t.is_empty());
        self.summary = self
            .summary
            .as_deref()
            .map(|s| crate::clip(s, TOPIC_SUMMARY_MAX))
            .filter(|s| !s.is_empty());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentState {
    #[default]
    Open,
    Closing,
    Closed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentReason {
    #[default]
    First,
    Idle,
    Size,
    Owner,
    Migration,
    HostTransfer,
    #[serde(other)]
    Unknown,
}

impl SegmentReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Idle => "idle",
            Self::Size => "size",
            Self::Owner => "owner",
            Self::Migration => "migration",
            Self::HostTransfer => "hostTransfer",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SummaryState {
    #[default]
    None,
    Pending,
    Running,
    Done,
    Fallback,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentRange {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicPass {
    pub chat_id: String,
    pub at: i64,
    pub attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentSeal {
    /// Loro frontiers at the close, hex.
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_seq: Option<u64>,
    pub bytes: u64,
    pub at: i64,
}

/// One decision of the owner's (a `botDecisions` row).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotDecision {
    pub id: String,
    pub bot_id: String,
    /// When the owner said it: their message's time.
    pub at: i64,
    pub recorded_at: i64,
    pub text: String,
    /// The owner's words, verbatim from `entry_id`.
    pub words: String,
    #[serde(default)]
    pub source: DecisionSource,
    pub segment_id: String,
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// Owner-written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<DecisionEdit>,
    /// Owner-written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<DecisionUndo>,
}

impl BotDecision {
    pub const OWNER_FIELDS: &'static [&'static str] = &["edit", "undo"];

    /// What the owner sees and the model is told: their edit, else the text.
    pub fn shown_text(&self) -> &str {
        self.edit
            .as_ref()
            .map(|e| e.text.as_str())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(&self.text)
    }

    /// Not undone and not superseded.
    pub fn is_active(&self) -> bool {
        !self.undo.is_some_and(|u| u.undone) && self.superseded_by.is_none()
    }

    /// When it stopped being active (its undo, else `None` for a superseded
    /// one whose successor's time the caller knows).
    pub fn undone_at(&self) -> Option<i64> {
        self.undo.filter(|u| u.undone).map(|u| u.at)
    }

    pub fn clamp(&mut self) {
        self.text = crate::clip(&self.text, DECISION_TEXT_MAX);
        self.words = crate::clip(&self.words, DECISION_WORDS_MAX);
        if let Some(edit) = &mut self.edit {
            edit.text = crate::clip(&edit.text, DECISION_TEXT_MAX);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DecisionSource {
    #[default]
    Agent,
    Summary,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionEdit {
    pub text: String,
    pub at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionUndo {
    pub undone: bool,
    pub at: i64,
}

/// `Bot.topics`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicSettings {
    /// 0 = never on idle.
    #[serde(default = "default_idle_minutes")]
    pub idle_minutes: u32,
}

fn default_idle_minutes() -> u32 {
    DEFAULT_IDLE_MINUTES
}

impl Default for TopicSettings {
    fn default() -> Self {
        Self {
            idle_minutes: DEFAULT_IDLE_MINUTES,
        }
    }
}

impl TopicSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The idle gap in milliseconds; `None` when the idle trigger is off.
    pub fn idle_ms(&self) -> Option<i64> {
        (self.idle_minutes > 0).then(|| i64::from(self.idle_minutes) * 60_000)
    }
}

/// What the workspace chat view shows, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineItem {
    /// A closed (or closing) topic's card, by topic id.
    Card(String),
    /// The divider before the topic with this id.
    Divider(String),
    /// The current topic's transcript (`Bot.chat_id`).
    Current(String),
}

/// The workspace chat's timeline: `bot`'s non-open topics by `seq`, a divider before
/// each topic after the first, then the current chat. No rows: the current chat only.
/// The current chat's own row is never a card, even while it is closing.
pub fn timeline(bot: &Bot, segments: &[BotSegment]) -> Vec<TimelineItem> {
    let mut cards: Vec<&BotSegment> = segments
        .iter()
        .filter(|s| s.bot_id == bot.id && s.state != SegmentState::Open && s.id != bot.chat_id)
        .collect();
    cards.sort_by(|a, b| a.seq.cmp(&b.seq).then(a.id.cmp(&b.id)));
    let mut items = Vec::with_capacity(cards.len() * 2 + 1);
    for (i, card) in cards.iter().enumerate() {
        if i > 0 {
            items.push(TimelineItem::Divider(card.id.clone()));
        }
        items.push(TimelineItem::Card(card.id.clone()));
    }
    if !cards.is_empty() {
        items.push(TimelineItem::Divider(bot.chat_id.clone()));
    }
    items.push(TimelineItem::Current(bot.chat_id.clone()));
    items
}

/// A topic card's title: `title`, else "Topic {seq}".
pub fn card_title(segment: &BotSegment) -> String {
    match segment.title.as_deref().map(str::trim) {
        Some(title) if !title.is_empty() => title.to_string(),
        _ => format!("Topic {}", segment.seq),
    }
}

// ── Card and divider wording (vector section `labels`; iOS BotTopics.swift) ──

/// A quiet stretch in its largest unit: "N min", "N h", "N days".
pub fn topic_quiet_words(ms: i64) -> String {
    let minutes = (ms / 60_000).max(1);
    if minutes < 60 {
        format!("{minutes} min")
    } else if minutes < 48 * 60 {
        format!("{} h", minutes / 60)
    } else {
        format!("{} days", minutes / (24 * 60))
    }
}

/// Why a topic started, in a few words, for the divider before it: "after
/// 7 h quiet", "the last one grew long", "you started it". `prev` is the
/// topic before it; an idle start's gap is measured from its last entry
/// (else its close). A legacy range says its gap only.
pub fn topic_divider_reason(segment: &BotSegment, prev: Option<&BotSegment>) -> Option<String> {
    let gap = || {
        prev.and_then(|p| p.last_at.or(p.closed_at))
            .filter(|last| segment.opened_at > *last)
            .map(|last| {
                format!(
                    "after {} quiet",
                    topic_quiet_words(segment.opened_at - last)
                )
            })
    };
    match segment.reason {
        SegmentReason::Idle => Some(gap().unwrap_or_else(|| "after a quiet stretch".into())),
        SegmentReason::Size => Some("the last one grew long".into()),
        SegmentReason::Owner => Some("you started it".into()),
        // Ranges of the old chat are cut at its quiet stretches.
        SegmentReason::Migration => gap(),
        SegmentReason::HostTransfer => Some("moved to a new host".into()),
        SegmentReason::First | SegmentReason::Unknown => None,
    }
}

fn local_time<Tz: chrono::TimeZone>(ms: i64, tz: &Tz) -> Option<chrono::DateTime<Tz>> {
    chrono::DateTime::from_timestamp_millis(ms).map(|at| at.with_timezone(tz))
}

/// A topic's span on its card, in `tz`: "27 Nov 08:40–22:05" within a day,
/// "26–27 Nov" within a month, "30 Nov – 2 Dec" across months, "27 Nov
/// 08:40" for one time (or a `last` not after `first`).
pub fn topic_span<Tz: chrono::TimeZone>(first: i64, last: Option<i64>, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let Some(from) = local_time(first, tz) else {
        return String::new();
    };
    let to = last
        .filter(|last| *last > first)
        .and_then(|ms| local_time(ms, tz));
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

/// The divider's label, in `tz`: "New topic · Thu 28 Nov, 09:12"; "New
/// topic" with no time (`at` ≤ 0).
pub fn topic_divider_label<Tz: chrono::TimeZone>(at: i64, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match local_time(at, tz).filter(|_| at > 0) {
        Some(at) => format!("New topic · {}", at.format("%a %-d %b, %H:%M")),
        None => "New topic".into(),
    }
}

/// A card's size: "120 messages", "1 message"; none when the row counts none.
pub fn topic_messages_label(entries: u32) -> Option<String> {
    match entries {
        0 => None,
        1 => Some("1 message".into()),
        n => Some(format!("{n} messages")),
    }
}

/// A card's link to its decisions: "1 decision", "3 decisions".
pub fn topic_decisions_label(n: usize) -> String {
    if n == 1 {
        "1 decision".into()
    } else {
        format!("{n} decisions")
    }
}

// ── The quiet card (vector sections `cardDate`, `abstractCols`,
// `summaryAbstract`, `cardDetail`, `cardDecisions`, `plainText`,
// `cardLanguage`, `countLine`, `restingCard`; iOS BotTopics.swift) ──
//
// A folded topic card rests on its date and title, an abstract of its
// summary that ends at a sentence, and — when the topic holds decisions —
// one faint line that counts them and says that opening the card reads them
// ([`topic_card_count_line`]). The decisions themselves, the topic's size
// and its time range belong to the expanded card ([`topic_card_detail`]).
// Everything a card shows of a summary, a decision or the owner's words is
// plain text ([`topic_plain_text`], [`topic_plain_paragraph`]).

/// Whether a card's own text reads as Chinese, which is the language its
/// count line is worded in: at least one Han character, and no fewer Han
/// characters than Latin words (runs of ASCII letters). So "训练中 DataLoader
/// 把共享内存写满" is Chinese and "We named it 星火 for the demo" is not.
pub fn topic_text_is_chinese(text: &str) -> bool {
    let mut han = 0usize;
    let mut words = 0usize;
    let mut in_word = false;
    for c in text.chars() {
        if matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFD)
        {
            han += 1;
        }
        let letter = c.is_ascii_alphabetic();
        if letter && !in_word {
            words += 1;
        }
        in_word = letter;
    }
    han > 0 && han >= words
}

/// A resting card's last line, when its topic holds decisions: how many,
/// and that opening the card reads them — "5 decisions · open to read",
/// "1 decision · open to read", "5 项决定 · 展开查看" in a card whose text is
/// Chinese ([`topic_text_is_chinese`]). `None` for no decisions: the card
/// then has no such line at all.
pub fn topic_card_count_line(decisions: usize, chinese: bool) -> Option<String> {
    match (decisions, chinese) {
        (0, _) => None,
        (n, true) => Some(format!("{n} 项决定 · 展开查看")),
        (n, false) => Some(format!("{} · open to read", topic_decisions_label(n))),
    }
}

/// A card's one date, in `tz`: "5 Dec", and "5 Dec 2025" when its year is
/// not the year `now` falls in. Empty for no time (`at` ≤ 0). `now` is the
/// clock of the client drawing the card (both are epoch ms), so that a card
/// drawn on New Year's Day starts naming the year.
pub fn topic_card_date<Tz: chrono::TimeZone>(at: i64, now: i64, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let Some(at) = local_time(at, tz).filter(|_| at > 0) else {
        return String::new();
    };
    let this_year = local_time(now, tz).map(|now| now.format("%Y").to_string());
    let year = at.format("%Y").to_string();
    if this_year.is_some_and(|this| this == year) {
        at.format("%-d %b").to_string()
    } else {
        at.format("%-d %b %Y").to_string()
    }
}

/// The columns `c` is taken to draw in: two for a CJK or full-width
/// character, one for everything else. A card's budget is counted in these,
/// so Chinese costs twice as much per character as Latin does.
fn char_cols(c: char) -> usize {
    if is_wide(c) { 2 } else { 1 }
}

/// A character drawn twice as wide as Latin: CJK (ideographs, kana, hangul,
/// their punctuation), the full-width forms, and emoji.
fn is_wide(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF01..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1FAFF
        | 0x20000..=0x3FFFD)
}

/// A topic's card says this in its summary's place while a close pass is
/// queued or running.
pub const TOPIC_SUMMARIZING: &str = "Summarizing\u{2026}";
/// ... and this while a pass failed and the host waits to try again (the
/// engine's retries: minutes, then hours apart), so the card doesn't claim
/// to be summarizing all that time.
pub const TOPIC_SUMMARY_RETRYING: &str = "Summary didn\u{2019}t finish \u{b7} trying again later";

/// What a topic's card and its panel show in place of a summary it doesn't
/// have yet: [`TOPIC_SUMMARIZING`] while its close pass is queued or running,
/// [`TOPIC_SUMMARY_RETRYING`] between a failed pass and the next attempt
/// (`pending`, with a pass that has tried and holds no chat), nothing once it
/// has a summary or no pass is coming. iOS `BotSegment.summaryNote`.
pub fn topic_summary_note(segment: &BotSegment) -> Option<&'static str> {
    if segment
        .summary
        .as_deref()
        .is_some_and(|summary| !summary.trim().is_empty())
    {
        return None;
    }
    match segment.summary_state {
        SummaryState::Running => Some(TOPIC_SUMMARIZING),
        SummaryState::Pending => match &segment.pass {
            Some(pass) if pass.attempts > 0 && pass.chat_id.is_empty() => {
                Some(TOPIC_SUMMARY_RETRYING)
            }
            _ => Some(TOPIC_SUMMARIZING),
        },
        _ => None,
    }
}

/// The columns an abstract cut mid-sentence keeps free for the '…' it ends
/// in: a cell, as a CJK font draws it.
pub const TOPIC_ABSTRACT_ELLIPSIS_COLS: usize = 2;

/// Columns per line of a card's abstract on a wide card: 46 CJK characters,
/// 92 Latin ones. It is what the desktop's resting card has (about 575 px of
/// text at 12.5 px, [`topic_abstract_cols`]) and what the vectors' wide cases
/// pass — not a limit of the rule: a narrow card passes its own number, which
/// is the whole point of [`topic_summary_abstract`]'s `cols`.
pub const TOPIC_ABSTRACT_COLS: usize = 92;

/// The columns one line of `width_px` holds, drawn in `font_px` text.
///
/// A column is half an em: what a Latin character averages in a
/// proportional UI font, and exactly half of a CJK or full-width one (whose
/// advance is one em). So a line holds `floor(2 × width ÷ font)` columns,
/// and a CJK character costs two of them ([`char_cols`]). `0` for a width
/// or a size that is not a positive, finite number.
///
/// Both clients work their card's budget out this way, from the width their
/// own layout really leaves the abstract (the text's width, with the card's
/// insets and anything beside it already taken off) and the point size they
/// draw it in, after whatever text scaling they apply — so the same card
/// gets the same number on both and the text is cut once, by this rule,
/// rather than again by the client. It estimates a proportional font rather
/// than measuring it, so the client's line clamp (with its ellipsis, see
/// `topic_card.rs`) stays the safety net under it.
pub fn topic_abstract_cols(width_px: f64, font_px: f64) -> usize {
    if !width_px.is_finite() || !font_px.is_finite() || width_px <= 0.0 || font_px <= 0.0 {
        return 0;
    }
    let cols = (2.0 * width_px / font_px).floor();
    if cols <= 0.0 {
        0
    } else {
        cols.min(u32::MAX as f64) as usize
    }
}

/// A sentence ends here (ASCII and CJK both, the full-width full stop among
/// them).
fn is_sentence_end(c: char) -> bool {
    matches!(c, '.' | '!' | '?' | '。' | '．' | '！' | '？' | '；' | '…')
}

/// Whether an abstract already ends on a sentence of its own: one of
/// [`is_sentence_end`]'s marks, under any closing quote or bracket it took
/// with it ([`is_closer`]). [`topic_summary_abstract`] appends its '…' only
/// when this is false, so that a cut at a sentence boundary reads "…for the
/// class." and not "…for the class.…".
pub fn topic_abstract_ends_sentence(text: &str) -> bool {
    text.chars()
        .rev()
        .find(|&c| !is_closer(c))
        .is_some_and(is_sentence_end)
}

/// Punctuation that stays with the sentence it closes: a quote or bracket
/// right after its end (`。"`, `."`, `。）`, `.)`).
fn is_closer(c: char) -> bool {
    matches!(
        c,
        '"' | '\'' | ')' | ']' | '”' | '’' | '）' | '】' | '」' | '』' | '》' | '〉'
    )
}

/// Punctuation that never starts a line: it belongs to the character before
/// it, so a cut may not fall between them.
fn is_trailing(c: char) -> bool {
    is_sentence_end(c) || is_closer(c) || matches!(c, ',' | ':' | ';' | '，' | '、' | '：' | '·')
}

// ── Markdown as card text (vector section `plainText`; iOS BotTopics.swift
// `TopicPlain`) ──
//
// A summary, a decision and the owner's words are markdown, and a card draws
// them as plain text: the markers go, the words stay. The rule is a tiny
// tokenizer, not a markdown renderer — it has to be ported to Swift and
// agree with it to the character — so it reads lines and a handful of
// inline marks, and leaves anything it doesn't recognise as written.
//
// Per line (outside a code fence):
// - a fence line (```` ``` ````/`~~~`) is dropped, and the lines inside the
//   fence are kept exactly as written (no inline rule runs on code);
// - a blank line, a thematic break (`---`, `***`, `___`), a setext
//   underline (`===`) and a table's alignment row (`|---|:--:|`) are
//   dropped;
// - the line's leading markers are dropped, repeatedly: block quote `>`,
//   heading `#`–`######` (with any closing `#`s), bullet `-`/`*`/`+`,
//   ordered `1.`/`1)`, and a task box `[ ]`/`[x]` after a bullet — so
//   "### 1. **结论**" is "结论";
// - a table row's cells are joined with " · ".
// Inline, over what is left:
// - `\` before ASCII punctuation keeps that character, as text;
// - a code span keeps its text and loses its backticks (unmatched
//   backticks stay as written);
// - `[text](url)`, `![alt](url)` and `[text][ref]` keep the text; `<url>`
//   keeps the url;
// - emphasis `*`, `**`, `***`, `_`, `__`, `___` and strikethrough `~~` lose
//   their marks when an opening run (not followed by a space) meets a
//   closing run of the same character and length (not preceded by a space)
//   further on. A run between two "word or path" characters (ASCII letters
//   and digits, `/`, `.`, `_`, `-`) is never a mark, nor is an `_` run with
//   a letter or digit on its outer side — so `data/rank_*.pt`,
//   `snake_case_name` and `2 * 3` stay as written, while CJK
//   `用**ViT**模型` loses its marks.
// - where those marks went (a code span's backticks, a link's or image's
//   brackets and target, an autolink's angle brackets, a pair of emphasis
//   or strikethrough runs), the spaces the writer put around them to set the
//   span apart go too where, without the marks, they would stand between two
//   characters Chinese or Japanese sets with no space ([`sets_tight`]), or
//   beside CJK or full-width punctuation ([`tighten`]): "讨论了 `磁盘空间` 和
//   `target/`" reads "讨论了磁盘空间和 target/" — a Latin word beside Chinese
//   keeps its space, as it does unmarked ("第 3 步 DataLoader 把"), and
//   "Run `cargo test` now" keeps all of them. Escapes and block markers are
//   not spans: nothing is tightened for them.

/// One line of a summary as card text, and whether it was a heading.
struct PlainLine {
    text: String,
    heading: bool,
}

/// A fence's opening run: three or more backticks or tildes.
fn fence_of(line: &str) -> Option<(char, usize)> {
    let first = line.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let n = line.chars().take_while(|c| *c == first).count();
    (n >= 3).then_some((first, n))
}

/// A thematic break: three or more of one of `-*_`, spaces between.
fn is_thematic_break(line: &str) -> bool {
    let marks: Vec<char> = line.chars().filter(|c| !c.is_whitespace()).collect();
    marks.len() >= 3 && matches!(marks[0], '-' | '*' | '_') && marks.iter().all(|c| *c == marks[0])
}

/// A table's alignment row: pipes, dashes, colons and spaces, with a pipe
/// and a dash among them.
fn is_table_rule(line: &str) -> bool {
    line.contains('|')
        && line.contains('-')
        && line
            .chars()
            .all(|c| matches!(c, '|' | '-' | ':') || c.is_whitespace())
}

/// `line` without its leading block markers, and whether one was a heading.
fn strip_block_markers(line: &str) -> (&str, bool) {
    let mut rest = line.trim_start();
    let mut heading = false;
    let mut bullet = false;
    loop {
        let before = rest;
        if let Some(after) = rest.strip_prefix('>') {
            rest = after.trim_start();
        }
        let hashes = rest.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) {
            let after = &rest[hashes..];
            if after.is_empty() || after.starts_with(char::is_whitespace) {
                heading = true;
                rest = after.trim_start();
                // A closing sequence: spaces, then only '#'s.
                let body = rest.trim_end();
                let closing = body.trim_end_matches('#');
                if closing.len() < body.len()
                    && (closing.is_empty() || closing.ends_with(char::is_whitespace))
                {
                    rest = closing;
                }
            }
        }
        for mark in ['-', '*', '+'] {
            if let Some(after) = rest.strip_prefix(mark)
                && (after.is_empty() || after.starts_with(char::is_whitespace))
            {
                rest = after.trim_start();
                bullet = true;
            }
        }
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if (1..=9).contains(&digits) {
            let after = &rest[digits..];
            if let Some(after) = after.strip_prefix(['.', ')'])
                && (after.is_empty() || after.starts_with(char::is_whitespace))
            {
                rest = after.trim_start();
            }
        }
        if bullet {
            for boxed in ["[ ]", "[x]", "[X]"] {
                if let Some(after) = rest.strip_prefix(boxed)
                    && (after.is_empty() || after.starts_with(char::is_whitespace))
                {
                    rest = after.trim_start();
                }
            }
        }
        if rest == before {
            return (rest, heading);
        }
    }
}

/// One character of a line on its way to plain text: `lit` ones came out of
/// a code span or an escape, and are never a mark. `opens`/`closes`: the
/// first/last character of what a removed mark held (a code span's text, a
/// link's, an emphasised run), which [`tighten`] reads.
#[derive(Clone, Copy)]
struct Tok {
    c: char,
    lit: bool,
    opens: bool,
    closes: bool,
}

impl Tok {
    fn text(c: char) -> Self {
        Tok {
            c,
            lit: false,
            opens: false,
            closes: false,
        }
    }

    fn lit(c: char) -> Self {
        Tok {
            lit: true,
            ..Tok::text(c)
        }
    }
}

/// Mark `toks` as what a removed mark held: its first character opens the
/// span, its last closes it. Nothing for an empty span.
fn mark_span(toks: &mut [Tok]) {
    if let Some(first) = toks.first_mut() {
        first.opens = true;
    }
    if let Some(last) = toks.last_mut() {
        last.closes = true;
    }
}

/// The index just past the `close` that matches the `open` at `at`
/// (nesting counted, escapes skipped), if there is one.
fn matching(chars: &[char], at: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    let mut n = at;
    while n < chars.len() {
        match chars[n] {
            '\\' => n += 1,
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(n + 1);
                }
            }
            _ => {}
        }
        n += 1;
    }
    None
}

/// A line's characters with code spans, escapes, links and autolinks
/// resolved ([`strip_emphasis`] does the rest).
fn inline_tokens(chars: &[char]) -> Vec<Tok> {
    let mut out = Vec::with_capacity(chars.len());
    let mut n = 0;
    while n < chars.len() {
        let c = chars[n];
        if c == '\\' && chars.get(n + 1).is_some_and(char::is_ascii_punctuation) {
            out.push(Tok::lit(chars[n + 1]));
            n += 2;
            continue;
        }
        if c == '`' {
            let run = chars[n..].iter().take_while(|c| **c == '`').count();
            // The next run of exactly as many backticks closes it.
            let mut m = n + run;
            let mut close = None;
            while m < chars.len() {
                if chars[m] == '`' {
                    let other = chars[m..].iter().take_while(|c| **c == '`').count();
                    if other == run {
                        close = Some(m);
                        break;
                    }
                    m += other;
                } else {
                    m += 1;
                }
            }
            match close {
                Some(end) => {
                    let mut body = &chars[n + run..end];
                    if body.len() >= 2
                        && body[0] == ' '
                        && body[body.len() - 1] == ' '
                        && body.iter().any(|c| *c != ' ')
                    {
                        body = &body[1..body.len() - 1];
                    }
                    let mut span: Vec<Tok> = body.iter().map(|&c| Tok::lit(c)).collect();
                    mark_span(&mut span);
                    out.extend(span);
                    n = end + run;
                }
                None => {
                    out.extend(chars[n..n + run].iter().map(|&c| Tok::lit(c)));
                    n += run;
                }
            }
            continue;
        }
        let image = c == '!' && chars.get(n + 1) == Some(&'[');
        if c == '[' || image {
            let open = if image { n + 1 } else { n };
            if let Some(after) = matching(chars, open, '[', ']') {
                let text = &chars[open + 1..after - 1];
                let target = match chars.get(after) {
                    Some('(') => matching(chars, after, '(', ')'),
                    Some('[') => matching(chars, after, '[', ']'),
                    _ => None,
                };
                if let Some(end) = target {
                    let mut span = inline_tokens(text);
                    mark_span(&mut span);
                    out.extend(span);
                    n = end;
                    continue;
                }
            }
        }
        if c == '<' {
            let rest = &chars[n + 1..];
            if let Some(close) = rest.iter().position(|c| *c == '>') {
                let inner: String = rest[..close].iter().collect();
                let url = ["http://", "https://", "mailto:"]
                    .iter()
                    .any(|scheme| inner.starts_with(scheme));
                if url && !inner.contains(char::is_whitespace) {
                    let mut span: Vec<Tok> = inner.chars().map(Tok::lit).collect();
                    mark_span(&mut span);
                    out.extend(span);
                    n += close + 2;
                    continue;
                }
            }
        }
        out.push(Tok::text(c));
        n += 1;
    }
    out
}

/// A character of a file path or an identifier: a mark between two of
/// these is part of the name, not emphasis.
fn is_word_or_path(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')
}

/// The emphasis passes, in order: the longest runs first, so `***` and `**`
/// pair before the `*`s inside them.
const EMPHASIS_RUNS: [(char, usize); 7] = [
    ('*', 3),
    ('_', 3),
    ('*', 2),
    ('_', 2),
    ('~', 2),
    ('*', 1),
    ('_', 1),
];

/// `toks` without the emphasis and strikethrough marks that pair up.
fn strip_emphasis(mut toks: Vec<Tok>) -> Vec<Tok> {
    // The run of `mark` that starts at `at`, if one does (its length).
    let run_at = |toks: &[Tok], at: usize, mark: char| -> usize {
        if at > 0 && !toks[at - 1].lit && toks[at - 1].c == mark {
            return 0;
        }
        toks[at..]
            .iter()
            .take_while(|t| !t.lit && t.c == mark)
            .count()
    };
    for (mark, len) in EMPHASIS_RUNS {
        let side = |toks: &[Tok], at: usize, end: usize| {
            let prev = at.checked_sub(1).map(|n| toks[n].c);
            let next = toks.get(end).map(|t| t.c);
            let inside = prev.is_some_and(is_word_or_path) && next.is_some_and(is_word_or_path);
            (prev, next, inside)
        };
        let opens = |toks: &[Tok], at: usize| {
            let (prev, next, inside) = side(toks, at, at + len);
            next.is_some_and(|c| !c.is_whitespace())
                && !inside
                && !(mark == '_' && prev.is_some_and(char::is_alphanumeric))
        };
        let closes = |toks: &[Tok], at: usize| {
            let (prev, next, inside) = side(toks, at, at + len);
            prev.is_some_and(|c| !c.is_whitespace())
                && !inside
                && !(mark == '_' && next.is_some_and(char::is_alphanumeric))
        };
        let mut n = 0;
        while n < toks.len() {
            if run_at(&toks, n, mark) != len || !opens(&toks, n) {
                n += 1;
                continue;
            }
            let mut close = None;
            let mut m = n + len + 1;
            while m < toks.len() {
                let run = run_at(&toks, m, mark);
                if run == len && closes(&toks, m) {
                    close = Some(m);
                    break;
                }
                m += run.max(1);
            }
            match close {
                Some(m) => {
                    toks.drain(m..m + len);
                    toks.drain(n..n + len);
                    mark_span(&mut toks[n..m - len]);
                    n = m - len;
                }
                None => n += len,
            }
        }
    }
    toks
}

/// A character Chinese and Japanese set with no space between it and the
/// next such one: an ideograph, kana, bopomofo, CJK punctuation, a full- or
/// half-width form. Not hangul: Korean spaces its words.
fn sets_tight(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x2FFF
        | 0x3001..=0x303F
        | 0x3040..=0x30FF
        | 0x3100..=0x31FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF01..=0xFF9F
        | 0x20000..=0x2FA1F)
}

/// Whether `a` and `b` meet with no space between them: two characters
/// that both [`sets_tight`], or either one CJK or full-width punctuation
/// ([`is_wide_punct`]), which carries its own space.
fn meets_tight(a: char, b: char) -> bool {
    (sets_tight(a) && sets_tight(b)) || is_wide_punct(a) || is_wide_punct(b)
}

/// `toks` without the spaces that only set a removed mark's span apart: a
/// run of (unescaped) whitespace with a span starting right after it or
/// ending right before it goes when the two characters it stands between
/// [`meets_tight`]. Spaces beside a Latin word, spaces where no mark was
/// removed, and a code span's own spaces stay.
fn tighten(toks: Vec<Tok>) -> Vec<Tok> {
    let space = |t: &Tok| !t.lit && t.c.is_whitespace();
    let mut out: Vec<Tok> = Vec::with_capacity(toks.len());
    let mut n = 0;
    while n < toks.len() {
        if !space(&toks[n]) {
            out.push(toks[n]);
            n += 1;
            continue;
        }
        let end = n + toks[n..].iter().take_while(|t| space(t)).count();
        let stray = match (n.checked_sub(1).map(|b| toks[b]), toks.get(end)) {
            (Some(before), Some(after)) => {
                (before.closes || after.opens) && meets_tight(before.c, after.c)
            }
            _ => false,
        };
        if !stray {
            out.extend_from_slice(&toks[n..end]);
        }
        n = end;
    }
    out
}

/// One line's inline marks resolved, as text.
fn plain_inline(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    tighten(strip_emphasis(inline_tokens(&chars)))
        .into_iter()
        .map(|t| t.c)
        .collect::<String>()
        .trim()
        .to_string()
}

/// A summary's lines as card text (the rule above), blank ones left out.
fn plain_lines(markdown: &str) -> Vec<PlainLine> {
    let mut out = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    for raw in markdown.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if let Some((mark, n)) = fence {
            let closes = fence_of(trimmed)
                .is_some_and(|(m, k)| m == mark && k >= n && trimmed[k..].trim().is_empty());
            if closes {
                fence = None;
            } else if !trimmed.is_empty() {
                out.push(PlainLine {
                    text: line.to_string(),
                    heading: false,
                });
            }
            continue;
        }
        if let Some(opened) = fence_of(trimmed) {
            fence = Some(opened);
            continue;
        }
        // A setext heading's underline says nothing either.
        let underline = trimmed.chars().all(|c| c == '=');
        if trimmed.is_empty() || underline || is_thematic_break(trimmed) || is_table_rule(trimmed) {
            continue;
        }
        let (body, heading) = strip_block_markers(trimmed);
        let text = if body.starts_with('|') {
            body.trim_matches('|')
                .split('|')
                .map(plain_inline)
                .filter(|cell| !cell.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
        } else {
            plain_inline(body)
        };
        if !text.is_empty() {
            out.push(PlainLine { text, heading });
        }
    }
    out
}

/// Markdown as a card's plain text, one line per line that says something
/// (the rule above this function's section): what an expanded card shows of
/// a summary.
pub fn topic_plain_text(markdown: &str) -> String {
    plain_lines(markdown)
        .into_iter()
        .map(|line| line.text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// CJK and full-width punctuation (`。，：「」…` and the like): no space follows
/// it where two lines are joined.
fn is_wide_punct(c: char) -> bool {
    matches!(c as u32,
        0x3000..=0x303F
        | 0xFE30..=0xFE4F
        | 0xFF01..=0xFF0F
        | 0xFF1A..=0xFF20
        | 0xFF3B..=0xFF40
        | 0xFF5B..=0xFF65)
}

/// Markdown as one paragraph of plain text: [`topic_plain_text`]'s lines
/// joined by single spaces (every whitespace run one space) — except after
/// CJK or full-width punctuation, or between two CJK characters, where
/// Chinese takes no space ("一致。数据配比", not "一致。 数据配比"). A heading
/// introduces what follows it, so one that doesn't end on punctuation of
/// its own takes a colon — `：` after a CJK character, `:` otherwise — and
/// "### 1. `/dev/shm` 耗尽" over its paragraph reads "/dev/shm 耗尽：…". What a
/// resting card's abstract is cut from, and how a decision and the owner's
/// words are shown.
pub fn topic_plain_paragraph(markdown: &str) -> String {
    let lines = plain_lines(markdown);
    let count = lines.len();
    let mut joined = String::new();
    for (n, line) in lines.into_iter().enumerate() {
        let last = joined.chars().last();
        let first = line.text.chars().next();
        let tight =
            last.is_some_and(|c| is_wide_punct(c) || (is_wide(c) && first.is_some_and(is_wide)));
        if n > 0 && !tight {
            joined.push(' ');
        }
        joined.push_str(&line.text);
        let last = line.text.chars().last();
        if line.heading && n + 1 < count && !last.is_some_and(is_trailing) {
            joined.push(if last.is_some_and(is_wide) {
                '：'
            } else {
                ':'
            });
        }
    }
    one_paragraph(&joined)
}

/// A summary as one paragraph: every whitespace run (line breaks and the
/// blank lines between a summary's bullets included) becomes one space, and
/// the ends are trimmed. Nothing else is touched: this text is shown.
fn one_paragraph(summary: &str) -> String {
    let mut out = String::with_capacity(summary.len());
    for c in summary.trim().chars() {
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// A topic's summary as a card's abstract, and whether anything was cut.
///
/// The summary is markdown, and is read as one paragraph of plain text
/// ([`topic_plain_paragraph`]: no `###`, `**` or backticks) measured in
/// columns — `cols` of them per line, `lines` lines, a CJK or full-width
/// character costing two and every other one ([`char_cols`]) — and the
/// abstract is the longest run of whole sentences that fits that budget. A
/// sentence ends at `.!?` or `。．！？；…`, taking any closing quote or
/// bracket with it; an ASCII end also needs a space or the end of the text
/// after it, so "0.4.11" and "e.g." are not sentence ends.
///
/// `cols` is what the card drawing it really has per line, which it works
/// out from its own layout with [`topic_abstract_cols`]: a phone's card
/// holds about half a wide one's ([`TOPIC_ABSTRACT_COLS`]), and passing the
/// wide number there is what made a phone cut the abstract a second time,
/// mid-word.
///
/// When even the first sentence is longer than the budget, the abstract is
/// cut at the budget instead — on a character boundary, never inside a Latin
/// word (it falls back to the last space), and never between a character and
/// the punctuation that trails it.
///
/// Lines are filled as a client wraps them, a CJK cell never straddling a
/// line's end (a column it leaves at the end of a line is used), and a text
/// cut mid-sentence keeps
/// [`TOPIC_ABSTRACT_ELLIPSIS_COLS`] free for the '…' it ends in: without them
/// a card's own clamp cut the rule's text again at some widths (the full
/// stop of a whole sentence, or the rule's last character, became gpui's
/// '…').
///
/// A cut abstract reports `true` and ends in '…', unless it already ends on
/// a sentence's own mark ([`topic_abstract_ends_sentence`]), which no '…'
/// follows. So `true` is the only honest answer to "was anything left out":
/// the text itself says so only where it broke off mid-sentence.
///
/// Nothing here measures layout: the clients still clamp what they draw,
/// with an ellipsis, so an overshooting budget still ends in one.
pub fn topic_summary_abstract(summary: &str, lines: usize, cols: usize) -> (String, bool) {
    let text = topic_plain_paragraph(summary);
    if text.is_empty() {
        return (String::new(), false);
    }
    let per_line = cols;
    let budget = lines.saturating_mul(per_line);
    if budget == 0 {
        return (String::new(), true);
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let char_at = |n: usize| chars.get(n).map(|&(_, c)| c);
    // Where each character ends, in columns counted line after line: a
    // CJK cell never straddles a line's end, so one that doesn't fit what is
    // left of a line starts the next and the column it leaves counts as
    // used (two 45-column lines hold 44 CJK columns each, not 90 between
    // them). Latin is counted a column a character, as before.
    let mut cols = Vec::with_capacity(chars.len());
    let (mut line, mut x) = (0usize, 0usize);
    for &(_, c) in &chars {
        let width = char_cols(c);
        if x > 0 && x + width > per_line {
            line += 1;
            x = 0;
        }
        x += width;
        cols.push(line.saturating_mul(per_line).saturating_add(x));
    }
    let total = cols.last().copied().unwrap_or(0);
    let ends_at = |n: usize| chars.get(n + 1).map_or(text.len(), |&(byte, _)| byte);
    if total <= budget {
        return (text, false);
    }
    // A text cut mid-sentence ends in the rule's '…', which a CJK font
    // draws a cell wide: room for it, so the client's clamp never takes the
    // rule's last character for its own ellipsis
    // ([`TOPIC_ABSTRACT_ELLIPSIS_COLS`]). Whole sentences end on their own
    // mark and need no such room.
    let cut_budget = budget.saturating_sub(TOPIC_ABSTRACT_ELLIPSIS_COLS);
    // Where whole sentences end: the sentence end plus the closers it takes.
    let mut sentence: Option<usize> = None;
    for n in 0..chars.len() {
        if !is_sentence_end(chars[n].1) {
            continue;
        }
        let mut last = n;
        while char_at(last + 1).is_some_and(is_closer) {
            last += 1;
        }
        // An ASCII end needs a space or the text's end after it, and the
        // word it closes must be two characters or more and hold no further
        // '.': "0.4.11" and "e.g." are not sentence ends.
        if chars[n].1.is_ascii() {
            if !char_at(last + 1).is_none_or(char::is_whitespace) {
                continue;
            }
            let word = chars[..n]
                .iter()
                .rev()
                .take_while(|(_, c)| !c.is_whitespace())
                .map(|&(_, c)| c);
            let (letters, dots) = word.fold((0usize, 0usize), |(letters, dots), c| {
                (letters + 1, dots + usize::from(c == '.'))
            });
            if letters < 2 || dots > 0 {
                continue;
            }
        }
        if cols[last] > budget {
            break;
        }
        sentence = Some(ends_at(last));
    }
    // Failing that, the last character inside the budget that doesn't leave
    // the punctuation trailing it behind, and the last space before it.
    let mut cut: Option<usize> = None;
    let mut space: Option<usize> = None;
    for n in 0..chars.len() {
        if cols[n] > cut_budget {
            break;
        }
        if chars[n].1 == ' ' {
            space = Some(chars[n].0);
        }
        if !char_at(n + 1).is_some_and(is_trailing) {
            cut = Some(ends_at(n));
        }
    }
    let end = match (sentence, cut) {
        (Some(end), _) => end,
        // A Latin word is never cut in half.
        (None, Some(end)) => {
            let mid_word = text[end..].chars().next().is_some_and(|c| {
                !c.is_whitespace() && !is_wide(c) && !text[..end].ends_with(char::is_whitespace)
            });
            match space.filter(|_| mid_word) {
                Some(space) => space,
                None => end,
            }
        }
        (None, None) => return (String::new(), true),
    };
    let mut out = text[..end].trim_end().to_string();
    if !topic_abstract_ends_sentence(&out) {
        out.push('…');
    }
    (out, true)
}

/// A card's times, in `tz`: "23:20–23:40" within a local day, one time when
/// that is all the row has, and [`topic_span`]'s form across days. Empty
/// when the row has no first entry time.
fn topic_card_times<Tz: chrono::TimeZone>(first: Option<i64>, last: Option<i64>, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let Some(from) = first
        .filter(|first| *first > 0)
        .and_then(|ms| local_time(ms, tz))
    else {
        return String::new();
    };
    let to = last
        .filter(|last| Some(*last) > first)
        .and_then(|ms| local_time(ms, tz));
    match to {
        Some(to) if to.date_naive() == from.date_naive() => {
            format!("{}–{}", from.format("%H:%M"), to.format("%H:%M"))
        }
        Some(_) => topic_span(first.unwrap_or_default(), last, tz),
        None => from.format("%H:%M").to_string(),
    }
}

/// The forensic line of an expanded card, in `tz`: "14 messages · 23:20–23:40
/// · 1 decision". Each part is left out when the row doesn't have it (no
/// entries counted, no first entry time, no active decision), so an empty
/// row says nothing at all.
///
/// `decisions` is the count of [`topic_card_decisions`]: a `botSegments` row
/// doesn't hold one, so the caller passes it.
pub fn topic_card_detail<Tz: chrono::TimeZone>(
    segment: &BotSegment,
    decisions: usize,
    tz: &Tz,
) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let mut parts: Vec<String> = Vec::with_capacity(3);
    parts.extend(topic_messages_label(segment.entries));
    let times = topic_card_times(segment.first_at, segment.last_at, tz);
    if !times.is_empty() {
        parts.push(times);
    }
    if decisions > 0 {
        parts.push(topic_decisions_label(decisions));
    }
    parts.join(" · ")
}

/// The decisions a topic's card stands for: `segment_id`'s active ones
/// (neither undone nor superseded, like [`active_decisions`]), oldest first,
/// ties by id. The whole list: the expanded card lists every one, and the
/// resting card counts them ([`topic_card_count_line`]).
pub fn topic_card_decisions<'a>(
    decisions: &'a [BotDecision],
    bot_id: &str,
    segment_id: &str,
) -> Vec<&'a BotDecision> {
    let mut mine: Vec<&BotDecision> = decisions
        .iter()
        .filter(|d| d.bot_id == bot_id && d.segment_id == segment_id && d.is_active())
        .collect();
    mine.sort_by(|a, b| a.at.cmp(&b.at).then(a.id.cmp(&b.id)));
    mine
}

/// `bot_id`'s topics, by `seq`.
pub fn segments_of<'a>(segments: &'a [BotSegment], bot_id: &str) -> Vec<&'a BotSegment> {
    let mut mine: Vec<&BotSegment> = segments.iter().filter(|s| s.bot_id == bot_id).collect();
    mine.sort_by(|a, b| a.seq.cmp(&b.seq).then(a.id.cmp(&b.id)));
    mine
}

/// `bot_id`'s active decisions, newest `at` first, ties by id.
pub fn active_decisions<'a>(decisions: &'a [BotDecision], bot_id: &str) -> Vec<&'a BotDecision> {
    let mut active: Vec<&BotDecision> = decisions
        .iter()
        .filter(|d| d.bot_id == bot_id && d.is_active())
        .collect();
    active.sort_by(|a, b| b.at.cmp(&a.at).then(a.id.cmp(&b.id)));
    active
}

/// One entry of a legacy doc, as the cut sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutEntry {
    pub id: String,
    pub at: i64,
    /// An owner message (§3.1).
    pub owner: bool,
    pub bytes: u64,
}

/// One range of the cut: entry indexes, inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutRange {
    pub from: usize,
    pub to: usize,
}

/// The cut of §9.2 over a legacy doc's entries:
/// 1. a boundary before every owner message at least `idle_minutes` after
///    the previous owner message (everything else stays with the owner
///    message before it; entries before the first owner message open the
///    first range);
/// 2. a range with fewer than [`IDLE_MIN_OWNER_MESSAGES`] owner messages and
///    under [`IDLE_MIN_BYTES`] merges into the next one (the last into the
///    one before);
/// 3. a range over [`HARD_BYTES`] splits before the owner message after its
///    largest gap of at least [`SPLIT_MIN_GAP_MS`], repeatedly; failing that,
///    before the owner message nearest its byte midpoint.
///
/// `idle_minutes == 0` sets no idle boundary. No entries: no ranges.
pub fn cut_ranges(entries: &[CutEntry], idle_minutes: u32) -> Vec<CutRange> {
    if entries.is_empty() {
        return Vec::new();
    }
    let idle_ms = i64::from(idle_minutes) * 60_000;
    // Rule 1.
    let mut starts = vec![0usize];
    let mut last_owner: Option<i64> = None;
    for (i, entry) in entries.iter().enumerate() {
        if !entry.owner {
            continue;
        }
        if let Some(prev) = last_owner
            && idle_ms > 0
            && entry.at - prev >= idle_ms
            && i > 0
        {
            starts.push(i);
        }
        last_owner = Some(entry.at);
    }
    let mut ranges: Vec<CutRange> = starts
        .iter()
        .enumerate()
        .map(|(n, &from)| CutRange {
            from,
            to: starts.get(n + 1).map_or(entries.len() - 1, |next| next - 1),
        })
        .collect();
    // Rule 2.
    let small = |r: &CutRange| {
        let slice = &entries[r.from..=r.to];
        let owners = slice.iter().filter(|e| e.owner).count() as u32;
        let bytes: u64 = slice.iter().map(|e| e.bytes).sum();
        owners < IDLE_MIN_OWNER_MESSAGES && bytes < IDLE_MIN_BYTES
    };
    let mut i = 0;
    while i < ranges.len() {
        if ranges.len() > 1 && small(&ranges[i]) {
            if i + 1 < ranges.len() {
                ranges[i + 1].from = ranges[i].from;
                ranges.remove(i);
                continue;
            }
            ranges[i - 1].to = ranges[i].to;
            ranges.remove(i);
            continue;
        }
        i += 1;
    }
    // Rule 3.
    let mut out = Vec::with_capacity(ranges.len());
    let mut stack: Vec<CutRange> = ranges.into_iter().rev().collect();
    while let Some(range) = stack.pop() {
        match split_point(entries, range) {
            Some(at) => {
                stack.push(CutRange {
                    from: at,
                    to: range.to,
                });
                stack.push(CutRange {
                    from: range.from,
                    to: at - 1,
                });
            }
            None => out.push(range),
        }
    }
    out
}

/// Where rule 3 splits `range` (the index the second half starts at), or
/// `None` when it is small enough or has no owner message to split before.
fn split_point(entries: &[CutEntry], range: CutRange) -> Option<usize> {
    let slice = &entries[range.from..=range.to];
    let total: u64 = slice.iter().map(|e| e.bytes).sum();
    if total <= HARD_BYTES {
        return None;
    }
    // Owner messages after the range's first entry: a split before one
    // leaves something on both sides.
    let owners: Vec<usize> = (range.from + 1..=range.to)
        .filter(|&i| entries[i].owner)
        .collect();
    if owners.is_empty() {
        return None;
    }
    // The largest gap between consecutive owner messages, ≥ 30 min.
    let mut prev_owner = (range.from..=range.to).find(|&i| entries[i].owner);
    let mut best: Option<(i64, usize)> = None;
    for &i in &owners {
        if let Some(prev) = prev_owner
            && prev < i
        {
            let gap = entries[i].at - entries[prev].at;
            if gap >= SPLIT_MIN_GAP_MS && best.is_none_or(|(g, _)| gap > g) {
                best = Some((gap, i));
            }
        }
        prev_owner = Some(i);
    }
    if let Some((_, at)) = best {
        return Some(at);
    }
    // Before the owner message nearest the byte midpoint (ties: the earlier).
    let half = total / 2;
    let mut offset = 0u64;
    let mut offsets = Vec::with_capacity(slice.len());
    for e in slice {
        offsets.push(offset);
        offset += e.bytes;
    }
    owners
        .into_iter()
        .min_by_key(|&i| (offsets[i - range.from].abs_diff(half), i))
}

/// The text a quote is matched in (§6.2): whitespace runs collapsed to one
/// space and trimmed, full-width ASCII forms and the ideographic space read
/// as their ASCII twins, and no space kept beside a CJK character (models
/// add and drop those freely: "pr给main" quotes "pr 给 main").
pub fn normalize_quote_text(text: &str) -> String {
    let mapped: Vec<char> = text
        .chars()
        .map(|c| match c {
            '\u{3000}' => ' ',
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            c => c,
        })
        .collect();
    let mut collapsed: Vec<char> = Vec::with_capacity(mapped.len());
    for c in mapped {
        if c.is_whitespace() {
            if collapsed.last().is_some_and(|last| *last != ' ') {
                collapsed.push(' ');
            }
        } else {
            collapsed.push(c);
        }
    }
    while collapsed.last() == Some(&' ') {
        collapsed.pop();
    }
    let mut out = String::with_capacity(collapsed.len());
    for (i, &c) in collapsed.iter().enumerate() {
        if c == ' ' {
            let before = i.checked_sub(1).map(|j| collapsed[j]);
            let after = collapsed.get(i + 1).copied();
            if before.is_some_and(is_cjk) || after.is_some_and(is_cjk) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// A CJK ideograph, kana, hangul or CJK punctuation.
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x2FFF
        | 0x3001..=0x303F
        | 0x3040..=0x30FF
        | 0x3100..=0x31FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF61..=0xFF9F
        | 0x20000..=0x2FA1F)
}

/// The newest of `messages` (oldest first) that holds `quote`, after
/// [`normalize_quote_text`] on both. An empty quote matches nothing.
pub fn find_quote<S: AsRef<str>>(messages: &[S], quote: &str) -> Option<usize> {
    let needle = normalize_quote_text(quote);
    if needle.is_empty() {
        return None;
    }
    messages
        .iter()
        .rposition(|m| normalize_quote_text(m.as_ref()).contains(&needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(id: usize, hours: f64) -> CutEntry {
        CutEntry {
            id: format!("e{id}"),
            at: (hours * 3_600_000.0) as i64,
            owner: true,
            bytes: 2_000,
        }
    }

    #[test]
    fn a_range_with_one_owner_message_is_never_split() {
        let entries = vec![
            CutEntry {
                bytes: HARD_BYTES * 2,
                ..owner(0, 0.0)
            },
            CutEntry {
                owner: false,
                bytes: HARD_BYTES,
                ..owner(1, 0.1)
            },
        ];
        assert_eq!(cut_ranges(&entries, 360), [CutRange { from: 0, to: 1 }]);
    }

    #[test]
    fn idle_off_sets_no_boundary() {
        let entries: Vec<CutEntry> = (0..8).map(|i| owner(i, i as f64 * 10.0)).collect();
        assert_eq!(cut_ranges(&entries, 0), [CutRange { from: 0, to: 7 }]);
        // Eight one-message days merge forward until each range has four.
        assert_eq!(
            cut_ranges(&entries, 360),
            [CutRange { from: 0, to: 3 }, CutRange { from: 4, to: 7 }]
        );
    }

    #[test]
    fn entries_before_the_first_owner_message_open_the_first_range() {
        let mut entries = vec![CutEntry {
            owner: false,
            ..owner(0, 0.0)
        }];
        entries.extend((1..=4).map(|i| owner(i, i as f64)));
        entries.extend((5..=8).map(|i| owner(i, 20.0 + i as f64)));
        assert_eq!(
            cut_ranges(&entries, 360),
            [CutRange { from: 0, to: 4 }, CutRange { from: 5, to: 8 }]
        );
    }

    #[test]
    fn decisions_read_their_owner_fields() {
        let mut d = BotDecision {
            id: "d".into(),
            bot_id: "b".into(),
            at: 1,
            recorded_at: 2,
            text: "t".repeat(DECISION_TEXT_MAX + 5),
            words: "w".into(),
            source: DecisionSource::Agent,
            segment_id: "c".into(),
            chat_id: "c".into(),
            entry_id: None,
            supersedes: vec![],
            superseded_by: None,
            edit: Some(DecisionEdit {
                text: "  ".into(),
                at: 3,
            }),
            undo: None,
        };
        d.clamp();
        assert_eq!(d.text.chars().count(), DECISION_TEXT_MAX);
        assert_eq!(d.shown_text(), d.text, "a blank edit shows the text");
        assert!(d.is_active());
        d.undo = Some(DecisionUndo {
            undone: true,
            at: 4,
        });
        assert!(!d.is_active());
        assert_eq!(d.undone_at(), Some(4));
    }

    #[test]
    fn a_cards_columns_come_from_its_own_width() {
        // The desktop's resting card, and an iPhone's: half as many.
        assert_eq!(topic_abstract_cols(575.0, 12.5), TOPIC_ABSTRACT_COLS);
        assert_eq!(topic_abstract_cols(337.0, 13.0), 51);
        // A part of a column is no column, and nothing is drawn in nothing.
        assert_eq!(topic_abstract_cols(6.0, 13.0), 0);
        assert_eq!(topic_abstract_cols(0.0, 13.0), 0);
        assert_eq!(topic_abstract_cols(300.0, 0.0), 0);
        assert_eq!(topic_abstract_cols(f64::NAN, 13.0), 0);
        assert_eq!(topic_abstract_cols(f64::INFINITY, 13.0), 0);
    }

    #[test]
    fn a_cut_at_a_sentence_end_adds_no_ellipsis() {
        let two = "We ship it today. The rest waits for the next version.";
        assert_eq!(
            topic_summary_abstract(two, 1, 20),
            ("We ship it today.".into(), true),
            "never \"today.…\""
        );
        // A mark of its own under its closers, and the CJK marks.
        assert!(topic_abstract_ends_sentence("先合并到 main。"));
        assert!(topic_abstract_ends_sentence("你说“先合并”。"));
        assert!(topic_abstract_ends_sentence("这一步只改规则．"));
        assert!(topic_abstract_ends_sentence("ship it (today.)"));
        assert!(!topic_abstract_ends_sentence("我们照着做了，"));
        assert!(!topic_abstract_ends_sentence("read from"));
        assert!(!topic_abstract_ends_sentence(""));
        // Mid-sentence, the cut says so — once.
        let (text, cut) = topic_summary_abstract(two, 1, 12);
        assert_eq!((text.as_str(), cut), ("We ship it…", true));
    }

    /// The owner's screenshot: "### 1. `/dev/shm` 耗尽…" and "1. **ViT 谱取证…**"
    /// read as prose, the paths and identifiers in them untouched.
    #[test]
    fn a_cards_text_has_no_markdown_markers() {
        let summary = "### 1. `/dev/shm` 耗尽\n\nDataLoader 把共享内存写满。\n\n\
                       1. **ViT 谱取证**：`data/rank_*.pt` 里的 num_workers_per_rank 不变。";
        assert_eq!(
            topic_plain_text(summary),
            "/dev/shm 耗尽\nDataLoader 把共享内存写满。\nViT 谱取证：data/rank_*.pt 里的 num_workers_per_rank 不变。"
        );
        assert_eq!(
            topic_plain_paragraph(summary),
            "/dev/shm 耗尽：DataLoader 把共享内存写满。ViT 谱取证：data/rank_*.pt 里的 num_workers_per_rank 不变。"
        );
        // Still cut at a sentence, from the prose.
        assert_eq!(
            topic_summary_abstract(summary, 1, 42),
            ("/dev/shm 耗尽：DataLoader 把共享内存写满。".into(), true)
        );
        // An unpaired or in-word mark is text.
        assert_eq!(
            topic_plain_paragraph("rank_*.pt and 2 * 3"),
            "rank_*.pt and 2 * 3"
        );
        assert_eq!(topic_plain_paragraph("a **b** c"), "a b c");
    }

    #[test]
    fn the_count_line_counts_in_the_cards_language() {
        assert_eq!(topic_card_count_line(0, false), None);
        assert_eq!(
            topic_card_count_line(1, false).as_deref(),
            Some("1 decision · open to read")
        );
        assert_eq!(
            topic_card_count_line(5, true).as_deref(),
            Some("5 项决定 · 展开查看")
        );
        assert!(topic_text_is_chinese("训练中 DataLoader 把共享内存写满"));
        assert!(!topic_text_is_chinese("We named it 星火 for the demo"));
    }

    #[test]
    fn topic_settings_default_and_off() {
        let parsed: TopicSettings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(parsed.is_default());
        assert_eq!(parsed.idle_minutes, 0);
        assert_eq!(parsed.idle_ms(), None);
        let opt_in = TopicSettings { idle_minutes: 4320 };
        assert!(!opt_in.is_default());
        assert_eq!(opt_in.idle_ms(), Some(4320 * 60_000));
    }
}
