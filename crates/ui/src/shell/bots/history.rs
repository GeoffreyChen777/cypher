//! The workspace chat's History panel (docs/design/workspace-segments.md
//! §8.3): a search over every topic of the workspace, answered by its host
//! (`SearchWorkspaceHistory`). Hits come grouped by topic, best first; a
//! choice opens that topic (loading it if needed), scrolls to the entry and
//! highlights the words with the transcript's find highlight. With the host
//! offline the panel says so and filters the topics' titles and summaries
//! here instead.

use std::ops::Range;

use super::panel::PanelHead;
use super::*;
use cypher_proto::{BotSegment, card_title};

/// One `SearchWorkspaceHistory` hit, read leniently (a newer host may add
/// fields).
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::shell) struct TopicHit {
    pub segment_id: String,
    pub chat_id: String,
    #[serde(default)]
    pub seq: u32,
    pub entry_id: String,
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub excerpt: String,
    /// `[start, len]` in UTF-16 units of `excerpt`.
    #[serde(default)]
    pub matches: Vec<[usize; 2]>,
    #[serde(default)]
    pub score: f64,
}

/// `SearchWorkspaceHistory`'s reply.
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(in crate::shell) struct SearchReply {
    pub hits: Vec<TopicHit>,
    /// Topics whose transcripts the host's index doesn't hold.
    pub unstored: usize,
    /// Topics not indexed yet.
    pub not_indexed: usize,
}

/// Where a hit (or a decision's message) opens: the doc to load, a legacy
/// range's bounds, the entry to scroll to; `current` when it is in the
/// topic the chat shows now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::shell) struct JumpTarget {
    pub segment_id: String,
    pub chat_id: String,
    pub range: Option<(String, String)>,
    pub entry_id: String,
    pub current: bool,
}

/// Where `hit` opens, given the workspace's topic rows and its current chat.
pub(in crate::shell) fn jump_target(
    hit: &TopicHit,
    segments: &[BotSegment],
    current_chat: &str,
) -> JumpTarget {
    jump_to(
        &hit.segment_id,
        &hit.chat_id,
        &hit.entry_id,
        segments,
        current_chat,
    )
}

/// [`jump_target`] by its parts (a decision names the same three).
pub(in crate::shell) fn jump_to(
    segment_id: &str,
    chat_id: &str,
    entry_id: &str,
    segments: &[BotSegment],
    current_chat: &str,
) -> JumpTarget {
    let row = segments.iter().find(|s| s.id == segment_id);
    let range = row
        .and_then(|s| s.range.as_ref())
        .map(|r| (r.from.clone(), r.to.clone()));
    JumpTarget {
        segment_id: segment_id.to_string(),
        chat_id: chat_id.to_string(),
        current: chat_id == current_chat && range.is_none(),
        range,
        entry_id: entry_id.to_string(),
    }
}

/// One topic's hits, as the panel lists them.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::shell) struct HitGroup {
    pub segment_id: String,
    /// The topic's title, "This topic" for the current one.
    pub title: String,
    /// Its date, when its row says.
    pub when: Option<String>,
    pub hits: Vec<TopicHit>,
}

/// `hits` grouped by topic, in the order their best hits came (the reply
/// is best first), each group's hits in reply order.
pub(in crate::shell) fn group_hits(
    hits: &[TopicHit],
    segments: &[BotSegment],
    current_chat: &str,
) -> Vec<HitGroup> {
    let mut groups: Vec<HitGroup> = Vec::new();
    for hit in hits {
        if let Some(group) = groups.iter_mut().find(|g| g.segment_id == hit.segment_id) {
            group.hits.push(hit.clone());
            continue;
        }
        let row = segments.iter().find(|s| s.id == hit.segment_id);
        let current = hit.segment_id == current_chat;
        let title = match row {
            _ if current => "This topic".to_string(),
            Some(row) => card_title(row),
            None if hit.seq > 0 => format!("Topic {}", hit.seq),
            None => "Earlier".to_string(),
        };
        let when = row.map(|row| {
            cypher_proto::topic_span(
                row.first_at.unwrap_or(row.opened_at),
                row.last_at.or(row.closed_at),
                &chrono::Local,
            )
        });
        groups.push(HitGroup {
            segment_id: hit.segment_id.clone(),
            title: transcript::single_line(&title),
            when: when.filter(|w| !w.is_empty() && !current),
            hits: vec![hit.clone()],
        });
    }
    groups
}

/// `matches` (`[start, len]` in UTF-16 units of `text`) as byte ranges of
/// `text`, clipped to it and to character boundaries; empty or
/// out-of-range spans are dropped.
/// What a hit's chat highlights once it opens there: every word the hit
/// matched (each distinct one, case aside, in the order they come), as one
/// find query that matches any of them ([`crate::markdown::find::ANY_OF`]).
/// `None` when it matched nothing it can show.
pub(in crate::shell) fn reveal_words(excerpt: &str, spans: &[Range<usize>]) -> Option<String> {
    let mut words: Vec<&str> = Vec::new();
    for span in spans {
        let Some(word) = excerpt.get(span.clone()).map(str::trim) else {
            continue;
        };
        if !word.is_empty()
            && !words
                .iter()
                .any(|w| w.to_lowercase() == word.to_lowercase())
        {
            words.push(word);
        }
    }
    (!words.is_empty()).then(|| words.join(&crate::markdown::find::ANY_OF.to_string()))
}

pub(in crate::shell) fn utf16_spans(text: &str, matches: &[[usize; 2]]) -> Vec<Range<usize>> {
    // UTF-16 offset → byte offset, at every char boundary.
    let mut bounds: Vec<(usize, usize)> = Vec::with_capacity(text.len() + 1);
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        bounds.push((units, byte));
        units += ch.len_utf16();
    }
    bounds.push((units, text.len()));
    let byte_at = |unit: usize| -> Option<usize> {
        bounds
            .binary_search_by_key(&unit, |(u, _)| *u)
            .ok()
            .map(|ix| bounds[ix].1)
    };
    let mut spans: Vec<Range<usize>> = matches
        .iter()
        .filter(|[_, len]| *len > 0)
        .filter_map(|[start, len]| {
            let from = byte_at(*start)?;
            let to = byte_at((start + len).min(units))?;
            (to > from).then_some(from..to)
        })
        .collect();
    spans.sort_by_key(|r| r.start);
    // Overlaps merge: one highlight run each.
    let mut merged: Vec<Range<usize>> = Vec::new();
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    merged
}

/// The offline fallback: the workspace's earlier topics whose title or
/// summary holds every word of `query` (case-insensitive), newest first.
pub(in crate::shell) fn local_matches<'a>(
    segments: &'a [BotSegment],
    bot_id: &str,
    query: &str,
) -> Vec<&'a BotSegment> {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<&BotSegment> = cypher_proto::segments_of(segments, bot_id)
        .into_iter()
        .filter(|s| {
            let text = format!(
                "{} {}",
                s.title.as_deref().unwrap_or_default(),
                s.summary.as_deref().unwrap_or_default()
            )
            .to_lowercase();
            words.iter().all(|w| text.contains(w))
        })
        .collect();
    found.reverse();
    found
}

/// What the History panel shows under its field.
#[derive(Clone)]
pub(in crate::shell) enum Searched {
    Idle,
    Searching,
    Hits(SearchReply),
    /// The host couldn't answer: why, and the local filter shows instead.
    Failed(String),
}

/// Which view the History panel shows: archived Topics (with search and their
/// attached executed Work) or the cross-topic Work filter tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::shell) enum HistoryTab {
    #[default]
    Topics,
    Work,
}

/// Filter past and live workspace work items across all topics by `query`
/// (case-insensitive whitespace-separated words matching title, instruction,
/// result, or originating topic title), newest activity first.
pub(in crate::shell) fn filter_history_work<'a>(
    works: &'a [cypher_proto::BotWork],
    segments: &[BotSegment],
    bot_id: &str,
    query: &str,
) -> Vec<&'a cypher_proto::BotWork> {
    let words: Vec<String> = query
        .split_whitespace()
        .map(|w| w.to_lowercase())
        .collect();
    let mut rows: Vec<&cypher_proto::BotWork> = works
        .iter()
        .filter(|w| w.bot_id == bot_id)
        .filter(|w| {
            if words.is_empty() {
                return true;
            }
            let topic_title = segments
                .iter()
                .find(|s| s.bot_id == bot_id && s.chat_id == w.chat_id && !s.is_range())
                .map(card_title)
                .unwrap_or_default();
            let hay = format!(
                "{} {} {} {}",
                w.title,
                w.instruction,
                w.result.as_deref().unwrap_or_default(),
                topic_title
            )
            .to_lowercase();
            words.iter().all(|word| hay.contains(word))
        })
        .collect();
    rows.sort_by_key(|w| std::cmp::Reverse(w.ended_at.or(w.started_at).unwrap_or(w.created_at)));
    rows
}

/// Archived topics of `bot_id`, newest first, for browsing in History.
pub(in crate::shell) fn archived_topics<'a>(
    segments: &'a [BotSegment],
    bot_id: &str,
) -> Vec<&'a BotSegment> {
    let mut rows: Vec<&BotSegment> = segments
        .iter()
        .filter(|s| s.bot_id == bot_id && s.state != cypher_proto::SegmentState::Open)
        .collect();
    rows.sort_by(|a, b| {
        b.closed_at
            .or(b.last_at)
            .unwrap_or(b.opened_at)
            .cmp(&a.closed_at.or(a.last_at).unwrap_or(a.opened_at))
            .then_with(|| b.seq.cmp(&a.seq))
            .then_with(|| a.id.cmp(&b.id))
    });
    rows
}

/// The History panel's field and its last search.
pub(in crate::shell) struct HistoryUi {
    pub input: Entity<TextInput>,
    pub tab: HistoryTab,
    pub query: String,
    pub searched: Searched,
    /// The debounce before searching what was typed, and the call.
    task: Option<Task<()>>,
    focus_pending: bool,
    _events: Subscription,
}

/// How long typing rests before the search goes out.
const SEARCH_DEBOUNCE_MS: u64 = 300;

impl Shell {
    /// The History panel, opened on its field (the header's search button,
    /// ⇧⌘F).
    pub(in crate::shell) fn open_history(&mut self, cx: &mut Context<Self>) {
        if self.board.topics.history.is_none() {
            let input = cx.new(|cx| TextInput::new("Search this workspace's history", cx));
            let events = cx.subscribe(&input, |this: &mut Shell, input, event, cx| {
                let query = input.read(cx).text().trim().to_string();
                match event {
                    TextInputEvent::Submitted => this.search_history(query, false, cx),
                    TextInputEvent::Edited => this.search_history(query, true, cx),
                    _ => {}
                }
            });
            self.board.topics.history = Some(HistoryUi {
                input,
                tab: HistoryTab::Topics,
                query: String::new(),
                searched: Searched::Idle,
                task: None,
                focus_pending: true,
                _events: events,
            });
        } else if let Some(history) = self.board.topics.history.as_mut() {
            history.focus_pending = true;
        }
        self.show_panel(PanelItem::History, cx);
    }

    /// Search the workspace's topics on its host for `query` (after the
    /// debounce when `typed`).
    fn search_history(&mut self, query: String, typed: bool, cx: &mut Context<Self>) {
        let Some(bot) = ({
            let state = self.state.read(cx);
            current_bot(&state.bots, self.settings.botboard_bot.as_deref()).cloned()
        }) else {
            return;
        };
        let Some(history) = self.board.topics.history.as_mut() else {
            return;
        };
        if typed && query == history.query {
            return;
        }
        history.query = query.clone();
        if query.is_empty() {
            history.task = None;
            history.searched = Searched::Idle;
            cx.notify();
            return;
        }
        history.searched = Searched::Searching;
        let engine = self.state.read(cx).engine().cloned();
        let params = serde_json::json!({
            "botId": bot.id,
            "query": query,
            "limit": 30,
            "targetDeviceId": bot.host_device_id,
        });
        history.task = Some(cx.spawn(async move |this, cx| {
            if typed {
                cx.background_executor()
                    .timer(Duration::from_millis(SEARCH_DEBOUNCE_MS))
                    .await;
            }
            let result = match engine {
                Some(engine) => engine
                    .client()
                    .call(methods::SEARCH_WORKSPACE_HISTORY, params)
                    .await
                    .map_err(|err| err.to_string())
                    .and_then(|value| {
                        serde_json::from_value::<SearchReply>(value).map_err(|e| e.to_string())
                    }),
                None => Err("Engine not connected".to_string()),
            };
            this.update(cx, |this, cx| {
                let Some(history) = this.board.topics.history.as_mut() else {
                    return;
                };
                if history.query != query {
                    return;
                }
                history.searched = match result {
                    Ok(reply) => Searched::Hits(reply),
                    Err(why) => Searched::Failed(why),
                };
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Open a hit (or any entry of a topic): in the current topic, scroll
    /// the chat to it; in an earlier one, open that topic and land there.
    pub(in crate::shell) fn jump_to_entry(
        &mut self,
        target: JumpTarget,
        words: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if target.current {
            if let Some(transcript) = self
                .board
                .slot
                .and_then(|sid| self.tiles.slots.get(&sid))
                .map(|slot| slot.transcript.clone())
            {
                transcript.update(cx, |t, cx| {
                    t.reveal_entry(&target.entry_id, words.as_deref(), cx)
                });
            }
            return;
        }
        self.board.topics.reveal = Some((target.segment_id.clone(), target.entry_id, words));
        self.show_panel(PanelItem::Topic(target.segment_id), cx);
        cx.notify();
    }

    fn set_history_tab(&mut self, tab: HistoryTab, cx: &mut Context<Self>) {
        if let Some(history) = self.board.topics.history.as_mut() {
            history.tab = tab;
            cx.notify();
        }
    }

    pub(super) fn render_history_panel(
        &mut self,
        bot: &Bot,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(PanelHead, gpui::Div)> {
        let history = self.board.topics.history.as_mut()?;
        if std::mem::take(&mut history.focus_pending) {
            let handle = history.input.focus_handle(cx);
            window.focus(&handle, cx);
        }
        let tab = history.tab;
        let query = history.query.clone();
        let searched = history.searched.clone();
        let field = popover::dialog_field(history.input.clone().into_any_element());
        let focused_chat = self
            .focused_topic_chat(&bot.id, cx)
            .unwrap_or_else(|| bot.chat_id.clone());
        let (segments, works, host) = {
            let state = self.state.read(cx);
            (
                state.bot_records.segments.clone(),
                state.bot_records.work.clone(),
                state
                    .device_name(&bot.host_device_id)
                    .unwrap_or("its device")
                    .to_string(),
            )
        };
        let tabs = super::parts::segmented(
            "history-tab",
            &[(HistoryTab::Topics, "Topics"), (HistoryTab::Work, "Work")],
            tab,
            Self::set_history_tab,
            theme,
            cx,
        );
        let mut body = div()
            .px(px(16.0))
            .py(px(12.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(tabs)
            .child(field);
        let quiet = |text: String| {
            div()
                .text_size(px(12.5))
                .text_color(theme.text_muted)
                .child(SharedString::from(text))
        };
        let ticker = self.pulse_ticker.entity_id();
        let now = Utc::now();
        match tab {
            HistoryTab::Work => {
                let matching = filter_history_work(&works, &segments, &bot.id, &query);
                if matching.is_empty() {
                    body = body.child(quiet(if query.is_empty() {
                        "No past or active plans in this workspace yet.".into()
                    } else {
                        format!("No plans match \u{201C}{query}\u{201D}.")
                    }));
                } else {
                    let state = self.state.read(cx);
                    let mut list = div().flex().flex_col().gap(px(2.0));
                    for w in matching {
                        let work_id = w.id.clone();
                        let key = format!("history-work-{work_id}");
                        let selector = key.clone();
                        let topic_ctx =
                            super::topics::topic_badge_for_chat(state, &bot.id, &w.chat_id);
                        let when = super::items::ago(
                            w.ended_at.or(w.started_at).unwrap_or(w.created_at),
                            now,
                        );
                        list = list.child(
                            super::items::item_row(&key, false)
                                .debug_selector(move || selector.clone())
                                .items_start()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_bot_work(&work_id, cx);
                                }))
                                .child(
                                    div()
                                        .pt(px(2.0))
                                        .child(super::items::mark_cell(super::items::work_mark(
                                            w, ticker, theme,
                                        ))),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(13.0))
                                                .text_color(theme.text)
                                                .child(SharedString::from(
                                                    transcript::single_line(&w.title),
                                                )),
                                        )
                                        .when_some(topic_ctx, |el, (colour, topic_title)| {
                                            el.child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(5.0))
                                                    .children(colour.map(|ix| {
                                                        super::topics::topic_dot(ix, theme)
                                                    }))
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_size(px(11.5))
                                                            .text_color(theme.text_muted)
                                                            .child(SharedString::from(topic_title)),
                                                    ),
                                            )
                                        }),
                                )
                                .child(super::items::trailing(when, theme.text_faint))
                                .child(div().pt(px(4.0)).child(super::items::arrow_in(&key, theme))),
                        );
                    }
                    body = body.child(list);
                }
            }
            HistoryTab::Topics => match &searched {
                Searched::Idle => {
                    let archived = archived_topics(&segments, &bot.id);
                    if archived.is_empty() {
                        body = body.child(quiet(
                            "Searches every topic of this chat, the earlier ones too.".into(),
                        ));
                    } else {
                        let mut list = div().flex().flex_col().gap(px(6.0));
                        for segment in archived {
                            let seg_id = segment.id.clone();
                            let key = format!("history-archived-{}", segment.id);
                            let selector = key.clone();
                            let when = cypher_proto::topic_span(
                                segment.first_at.unwrap_or(segment.opened_at),
                                segment.last_at.or(segment.closed_at),
                                &chrono::Local,
                            );
                            let attached_works = super::topics::topic_executed_works(
                                &works,
                                &bot.id,
                                &segment.chat_id,
                            );
                            let mut group = div().flex().flex_col().gap(px(2.0)).child(
                                super::items::item_row(&key, false)
                                    .debug_selector(move || selector.clone())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.show_panel(PanelItem::Topic(seg_id.clone()), cx)
                                    }))
                                    .child(super::items::mark_cell(
                                        icon(icons::CHAT_ROUND_LINE)
                                            .size(px(13.0))
                                            .text_color(theme.text_muted),
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(13.0))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .child(SharedString::from(card_title(segment))),
                                    )
                                    .when(!when.is_empty(), |el| {
                                        el.child(super::items::trailing(when, theme.text_faint))
                                    })
                                    .child(super::items::arrow_in(&key, theme)),
                            );
                            if !attached_works.is_empty() {
                                let mut work_rows = div()
                                    .ml(px(15.0))
                                    .pl(px(10.0))
                                    .border_l_1()
                                    .border_color(crate::kit::theme::hairline(0.10))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0));
                                for w in attached_works {
                                    let work_id = w.id.clone();
                                    let wkey = format!("history-topic-work-{work_id}");
                                    let wsel = wkey.clone();
                                    let wwhen = super::items::ago(
                                        w.ended_at.or(w.started_at).unwrap_or(w.created_at),
                                        now,
                                    );
                                    work_rows = work_rows.child(
                                        super::items::item_row(&wkey, false)
                                            .debug_selector(move || wsel.clone())
                                            .py(px(4.0))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.open_bot_work(&work_id, cx);
                                            }))
                                            .child(super::items::mark_cell(
                                                super::items::work_mark(w, ticker, theme),
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(px(12.0))
                                                    .text_color(theme.text_muted)
                                                    .child(SharedString::from(
                                                        transcript::single_line(&w.title),
                                                    )),
                                            )
                                            .child(super::items::trailing(wwhen, theme.text_faint)),
                                    );
                                }
                                group = group.child(work_rows);
                            }
                            list = list.child(group);
                        }
                        body = body.child(list);
                    }
                }
                Searched::Searching => body = body.child(quiet("Searching…".into())),
                Searched::Failed(why) => {
                    let local = local_matches(&segments, &bot.id, &query);
                    body = body.child(quiet(
                        if why.to_lowercase().contains("offline")
                            || why.to_lowercase().contains("not connected")
                            || why.to_lowercase().contains("unreachable")
                        {
                            format!("Search needs {host} online. Topic titles and summaries here:")
                        } else {
                            format!("Search didn't work: {why}. Topic titles and summaries here:")
                        },
                    ));
                    for segment in local {
                        let id = segment.id.clone();
                        let key = format!("history-local-{}", segment.id);
                        body = body.child(
                            super::items::item_row(&key, false)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.show_panel(PanelItem::Topic(id.clone()), cx)
                                }))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(13.0))
                                        .text_color(theme.text)
                                        .child(SharedString::from(card_title(segment))),
                                ),
                        );
                    }
                }
                Searched::Hits(reply) => {
                    let groups = group_hits(&reply.hits, &segments, &focused_chat);
                    if groups.is_empty() {
                        body =
                            body.child(quiet(format!("Nothing matches \u{201C}{query}\u{201D}.")));
                    }
                    for group in groups {
                        body = body.child(self.render_hit_group(
                            &group,
                            &segments,
                            &focused_chat,
                            theme,
                            cx,
                        ));
                    }
                    let missing = reply.unstored + reply.not_indexed;
                    if missing > 0 {
                        body = body.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme.text_faint)
                                .child(SharedString::from(match missing {
                                    1 => "1 topic isn't searchable yet.".to_string(),
                                    n => format!("{n} topics aren't searchable yet."),
                                })),
                        );
                    }
                }
            },
        }
        Some((
            PanelHead {
                glyph: icons::MAGNIFER,
                tint: None,
                title: "History".into(),
            },
            body,
        ))
    }

    fn render_hit_group(
        &self,
        group: &HitGroup,
        segments: &[BotSegment],
        focused_chat: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let head = div()
            .flex()
            .flex_row()
            .items_baseline()
            .gap(px(8.0))
            .px(px(8.0))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(SharedString::from(group.title.clone())),
            )
            .children(group.when.clone().map(|when| {
                div()
                    .flex_none()
                    .text_size(px(11.5))
                    .text_color(theme.text_faint)
                    .child(SharedString::from(when))
            }));
        let mut column = div().flex().flex_col().gap(px(2.0)).child(head);
        for (ix, hit) in group.hits.iter().enumerate() {
            let spans = utf16_spans(&hit.excerpt, &hit.matches);
            let words = reveal_words(&hit.excerpt, &spans);
            let strong = gpui::HighlightStyle {
                color: Some(theme.text),
                font_weight: Some(gpui::FontWeight::SEMIBOLD),
                ..Default::default()
            };
            let text = gpui::StyledText::new(SharedString::from(hit.excerpt.clone()))
                .with_highlights(spans.into_iter().map(|span| (span, strong)));
            let target = jump_target(hit, segments, focused_chat);
            let key = format!("history-hit-{}-{ix}", group.segment_id);
            column = column.child(
                super::items::item_row(&key, false)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.jump_to_entry(target.clone(), words.clone(), cx)
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .line_height(px(17.0))
                            .text_color(theme.text_muted)
                            .line_clamp(3)
                            .child(text),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.0))
                            .text_color(theme.text_faint)
                            .child(SharedString::from(if hit.role == "user" {
                                "You"
                            } else {
                                "Agent"
                            })),
                    ),
            );
        }
        column.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(segment: &str, entry: &str) -> TopicHit {
        TopicHit {
            segment_id: segment.into(),
            chat_id: segment.split(':').next().unwrap().into(),
            seq: 0,
            entry_id: entry.into(),
            at: 0,
            role: "user".into(),
            excerpt: "merge when green".into(),
            matches: vec![[0, 5]],
            score: -1.0,
        }
    }

    fn segment(id: &str, seq: u32, title: Option<&str>) -> BotSegment {
        let mut row: BotSegment = serde_json::from_value(serde_json::json!({
            "id": id, "botId": "b", "chatId": id.split(':').next().unwrap(), "seq": seq,
            "state": "closed", "openedAt": 1_764_230_400_000_i64,
        }))
        .unwrap();
        row.title = title.map(Into::into);
        row
    }

    /// The panel's groups: by topic in best-hit order, the current topic
    /// named "This topic", earlier ones by their card title.
    #[test]
    fn hits_group_by_topic_best_first() {
        let rows = vec![
            segment("c1", 1, Some("Release prep")),
            segment("x0:3", 3, None),
        ];
        let hits = vec![
            hit("x0:3", "m-250"),
            hit("cur", "m-1"),
            hit("x0:3", "m-260"),
            hit("c1", "m-3"),
        ];
        let groups = group_hits(&hits, &rows, "cur");
        let names: Vec<(&str, usize)> = groups
            .iter()
            .map(|g| (g.title.as_str(), g.hits.len()))
            .collect();
        assert_eq!(
            names,
            [("Topic 3", 2), ("This topic", 1), ("Release prep", 1)]
        );
        assert_eq!(groups[1].when, None);
        assert!(groups[0].when.is_some());
    }

    /// A hit in the current topic scrolls the chat; one in an earlier topic
    /// opens it, a legacy range with its bounds.
    #[test]
    fn a_choice_opens_the_topic_at_the_entry() {
        let mut range = segment("x0:3", 3, None);
        range.range = Some(cypher_proto::SegmentRange {
            from: "m-200".into(),
            to: "m-311".into(),
        });
        let rows = vec![range, segment("c1", 1, None)];
        let here = jump_target(&hit("cur", "m-1"), &rows, "cur");
        assert!(here.current);
        let old = jump_target(&hit("x0:3", "m-250"), &rows, "cur");
        assert!(!old.current);
        assert_eq!(old.chat_id, "x0");
        assert_eq!(old.range, Some(("m-200".into(), "m-311".into())));
        assert_eq!(old.entry_id, "m-250");
        let whole = jump_target(&hit("c1", "m-3"), &rows, "cur");
        assert_eq!((whole.chat_id.as_str(), whole.range.clone()), ("c1", None));
    }

    /// Matches arrive in UTF-16 units (both clients index strings that way):
    /// a CJK excerpt with a character outside the BMP still highlights the
    /// right bytes.
    #[test]
    fn match_spans_count_utf16_units() {
        let vector: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../protocol/vectors/workspace-topics-v1.json"
        ))
        .unwrap();
        let case = vector["searchHits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["hit"]["excerpt"].as_str().unwrap().contains('\u{2000B}'))
            .expect("the CJK case");
        let hit: TopicHit = serde_json::from_value(case["hit"].clone()).unwrap();
        let spans = utf16_spans(&hit.excerpt, &hit.matches);
        assert_eq!(spans.len(), 1);
        assert_eq!(&hit.excerpt[spans[0].clone()], "merge");
        // Out of range, empty and mid-surrogate spans are dropped; overlaps merge.
        assert!(utf16_spans("ab", &[[5, 2], [0, 0]]).is_empty());
        assert!(utf16_spans("\u{2000B}x", &[[1, 1]]).is_empty());
        assert_eq!(utf16_spans("abcdef", &[[0, 3], [2, 2]]), vec![0..4]);
    }

    /// A hit opens its chat with EVERY word it matched highlighted (it was
    /// only the first): each distinct word once, in order, as one query that
    /// matches any of them, which the transcript's find counts and paints.
    #[test]
    fn a_hit_highlights_every_word_it_matched() {
        let excerpt = "Merge the release branch, then release notes on the Branch.";
        let matches = [[6, 3], [10, 7], [18, 6], [31, 7], [52, 6]];
        let spans = utf16_spans(excerpt, &matches);
        let words = reveal_words(excerpt, &spans).unwrap();
        assert_eq!(words, "the\nrelease\nbranch");
        let found: Vec<&str> = crate::markdown::find::match_ranges(excerpt, &words)
            .into_iter()
            .map(|r| &excerpt[r])
            .collect();
        assert_eq!(
            found,
            // Substrings, as any find: "then" holds "the".
            [
                "the", "release", "branch", "the", "release", "the", "Branch"
            ]
        );
        assert_eq!(reveal_words(excerpt, &[]), None);
    }

    /// Every search hit of the vector opens where it says.
    #[test]
    fn search_hit_vectors() {
        let vector: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../protocol/vectors/workspace-topics-v1.json"
        ))
        .unwrap();
        let rows: Vec<BotSegment> = vector["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|case| case["kind"] == "botSegments")
            .map(|case| serde_json::from_value(case["fields"].clone()).unwrap())
            .collect();
        for case in vector["searchHits"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let hit: TopicHit = serde_json::from_value(case["hit"].clone()).unwrap();
            let target = jump_target(&hit, &rows, "current-chat");
            let expect = &case["expect"];
            assert_eq!(target.chat_id, expect["open"].as_str().unwrap(), "{name}");
            assert_eq!(
                target.entry_id,
                expect["scrollTo"].as_str().unwrap(),
                "{name}"
            );
            let range = target
                .range
                .map(|(from, to)| serde_json::json!([from, to]))
                .unwrap_or(serde_json::Value::Null);
            assert_eq!(range, expect["range"], "{name}");
        }
    }

    #[test]
    fn offline_search_filters_titles_and_summaries() {
        let mut a = segment("c1", 1, Some("Release prep"));
        a.summary = Some("Merged the PR when checks passed.".into());
        let b = segment("c2", 2, Some("Phone sends"));
        let rows = vec![a, b];
        let ids = |q: &str| -> Vec<String> {
            local_matches(&rows, "b", q)
                .into_iter()
                .map(|s| s.id.clone())
                .collect()
        };
        assert_eq!(ids("merged pr"), ["c1"]);
        assert_eq!(ids("PHONE"), ["c2"]);
        assert!(ids("  ").is_empty());
        assert!(local_matches(&rows, "other", "phone").is_empty());
    }
}
