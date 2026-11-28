//! Reaching every topic (docs/design/workspace-segments.md §7.3, §8.3): the
//! apps' `SearchWorkspaceHistory`, the agent's `search_history` labelled by
//! topic, `read_history` over a legacy doc's range, all on the FTS index the
//! workspace's chats already have (topics are chats it indexes).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use cypher_doc::{MessageRole, SessionMessageEntry};
use cypher_proto::{self as p, BotSegment, Chat, SegmentRange};

use super::{day, segments};
use crate::EngineError;
use crate::bots::Bots;
use crate::bots::tools::entry_text;
use crate::util::off_runtime;

const LIMIT_DEFAULT: usize = 30;
const LIMIT_MAX: usize = 100;
const EXCERPT_MAX: usize = 300;
const EXCERPT_BEFORE: usize = 100;

/// `SearchWorkspaceHistory` params.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchParams {
    pub bot_id: String,
    pub query: String,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// One hit of `SearchWorkspaceHistory`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub segment_id: String,
    pub chat_id: String,
    pub seq: u32,
    pub entry_id: String,
    pub at: i64,
    /// `user` or `assistant`.
    pub role: String,
    pub excerpt: String,
    /// `[start, len]` in UTF-16 units of `excerpt`.
    pub matches: Vec<[usize; 2]>,
    pub score: f64,
}

/// `SearchWorkspaceHistory`'s reply.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchReply {
    pub hits: Vec<SearchHit>,
    /// Topics whose transcript this device holds no copy of.
    pub unstored: usize,
    /// Topics the index doesn't hold yet (scanned instead).
    pub not_indexed: usize,
}

/// The entries of `range` in a legacy doc's (joined) entries: from its
/// first entry id through its last, inclusive. Empty when the first isn't
/// there; to the end when the last isn't.
pub(crate) fn range_slice<'a>(
    entries: &'a [SessionMessageEntry],
    range: &SegmentRange,
) -> &'a [SessionMessageEntry] {
    let Some(from) = entries.iter().position(|e| e.id == range.from) else {
        return &[];
    };
    let to = entries[from..]
        .iter()
        .position(|e| e.id == range.to)
        .map_or(entries.len() - 1, |i| from + i);
    &entries[from..=to]
}

/// Which topic of `rows` (one doc's) holds the entry at `index`: the range
/// row whose bounds include it, else the doc's whole-topic row.
fn topic_at<'a>(
    rows: &'a [&'a BotSegment],
    entries: &[SessionMessageEntry],
    index: usize,
) -> Option<&'a BotSegment> {
    let position = |id: &str| entries.iter().position(|e| e.id == id);
    rows.iter()
        .copied()
        .find(|row| match &row.range {
            Some(range) => match (position(&range.from), position(&range.to)) {
                (Some(from), Some(to)) => (from..=to).contains(&index),
                (Some(from), None) => index >= from,
                _ => false,
            },
            None => false,
        })
        .or_else(|| rows.iter().copied().find(|row| row.range.is_none()))
}

/// `text` cut to at most [`EXCERPT_MAX`] characters around its first match
/// of `words`, with every match's `[start, len]` in UTF-16 units.
pub(super) fn excerpt(text: &str, words: &[String]) -> (String, Vec<[usize; 2]>) {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    let lower: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let find = |word: &[char], from: usize| -> Option<usize> {
        if word.is_empty() || word.len() > lower.len() {
            return None;
        }
        (from..=lower.len() - word.len()).find(|&i| lower[i..i + word.len()] == *word)
    };
    let needles: Vec<Vec<char>> = words
        .iter()
        .map(|w| w.to_lowercase().chars().collect())
        .filter(|w: &Vec<char>| !w.is_empty())
        .collect();
    let first = needles.iter().filter_map(|w| find(w, 0)).min().unwrap_or(0);
    let start = first.saturating_sub(EXCERPT_BEFORE);
    let end = (start + EXCERPT_MAX).min(chars.len());
    let start = end.saturating_sub(EXCERPT_MAX).min(start);
    let window: String = chars[start..end].iter().collect();
    let units: Vec<usize> = chars[start..end]
        .iter()
        .scan(0, |acc, c| {
            let at = *acc;
            *acc += c.len_utf16();
            Some(at)
        })
        .collect();
    let mut matches = Vec::new();
    for word in &needles {
        let mut at = start;
        while let Some(i) = find(word, at) {
            if i + word.len() > end {
                break;
            }
            let from = units[i - start];
            let len: usize = chars[i..i + word.len()].iter().map(|c| c.len_utf16()).sum();
            matches.push([from, len]);
            at = i + 1;
        }
    }
    matches.sort();
    matches.dedup();
    (window, matches)
}

impl Bots {
    /// The chats of `bot_id`'s topics: its current one, the closed ones and
    /// a migrated legacy doc.
    pub(super) fn topic_chats(&self, bot_id: &str) -> Vec<Chat> {
        self.inner
            .workspace
            .read_chats()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| c.memory.is_none())
            .filter(|c| {
                c.bot.as_ref().is_some_and(|m| {
                    m.bot_id == bot_id
                        && m.origin == p::BotOrigin::Owner
                        && matches!(m.thread, p::BotThread::Main | p::BotThread::Segment)
                })
            })
            .collect()
    }

    /// `SearchWorkspaceHistory` on the workspace's host.
    pub async fn search_workspace_history(
        &self,
        params: &SearchParams,
    ) -> Result<SearchReply, EngineError> {
        let ws = &self.inner.workspace;
        let bot = ws
            .bot(&params.bot_id)?
            .ok_or_else(|| EngineError::Other("No such workspace.".into()))?;
        if bot.host_device_id != ws.device_id() {
            return Err(EngineError::Other(
                "Search runs on the workspace's host device.".into(),
            ));
        }
        let words: Vec<String> = params
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        if words.is_empty() {
            return Ok(SearchReply::default());
        }
        let limit = params.limit.unwrap_or(LIMIT_DEFAULT).clamp(1, LIMIT_MAX);
        let chats = self.topic_chats(&bot.id);
        let ids: Vec<String> = chats.iter().map(|c| c.id.clone()).collect();
        let rows = segments(ws, &bot.id);
        let index = self.inner.index.clone();
        let docs = self.inner.doc_host.clone();
        let current = bot.chat_id.clone();
        let reply = off_runtime(move || {
            let lookup = index.search(&words, &ids).unwrap_or_default();
            let mut transcripts: HashMap<String, Option<Vec<SessionMessageEntry>>> = HashMap::new();
            let mut read = |id: &str| -> Option<Vec<SessionMessageEntry>> {
                transcripts
                    .entry(id.to_string())
                    .or_insert_with(|| docs.read_transcript(id).ok().flatten())
                    .clone()
            };
            let mut reply = SearchReply::default();
            let mut found: Vec<(f64, usize, String, usize)> = lookup
                .hits
                .iter()
                .map(|hit| (hit.score, 0, hit.chat_id.clone(), hit.index))
                .collect();
            for id in &ids {
                match lookup.indexed.get(id) {
                    Some(true) => {}
                    Some(false) => reply.unstored += 1,
                    None => {
                        reply.not_indexed += 1;
                        if let Some(entries) = read(id) {
                            for (i, entry) in entries.iter().enumerate() {
                                let text = entry_text(entry).to_lowercase();
                                if words.iter().all(|w| text.contains(w)) {
                                    found.push((0.0, 1, id.clone(), i));
                                }
                            }
                        }
                    }
                }
            }
            found.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.total_cmp(&b.0)));
            for (score, _, chat_id, index) in found {
                if reply.hits.len() >= limit {
                    break;
                }
                let Some(entries) = read(&chat_id) else {
                    continue;
                };
                let Some(entry) = entries.get(index) else {
                    continue;
                };
                let doc_rows: Vec<&BotSegment> =
                    rows.iter().filter(|r| r.chat_id == chat_id).collect();
                let (segment_id, seq) = match topic_at(&doc_rows, &entries, index) {
                    Some(row) => (row.id.clone(), row.seq),
                    // The current chat before it has a row (an older host).
                    None if chat_id == current => (current.clone(), 0),
                    None => (chat_id.clone(), 0),
                };
                let (excerpt, matches) = excerpt(&entry_text(entry), &words);
                reply.hits.push(SearchHit {
                    segment_id,
                    chat_id: chat_id.clone(),
                    seq,
                    entry_id: entry.id.clone(),
                    at: entry.created_at,
                    role: match entry.role {
                        MessageRole::User => "user",
                        _ => "assistant",
                    }
                    .into(),
                    excerpt,
                    matches,
                    score,
                });
            }
            reply
        })
        .await
        .map_err(EngineError::Other)?;
        Ok(reply)
    }

    /// `search_history`'s header for a hit in `chat` (`None`: not a topic),
    /// or for `segment` of a legacy doc. `caller`: the chat asking, the
    /// current topic when it is one.
    pub(crate) fn topic_label(
        &self,
        chat: &Chat,
        segment: Option<&BotSegment>,
        caller: &str,
    ) -> Option<String> {
        let bot = super::topic_bot(&self.inner.workspace, chat)?;
        let row = segment
            .cloned()
            .or_else(|| super::segment(&self.inner.workspace, &chat.id))?;
        if row.bot_id != bot.id {
            return None;
        }
        if row.id == caller && row.chat_id == caller {
            return Some(format!("this topic (session_id {})", row.id));
        }
        let when = day(row.first_at.unwrap_or(row.opened_at));
        Some(format!(
            "Topic {} · {when} · \"{}\" (session_id {})",
            row.seq,
            p::card_title(&row),
            row.id
        ))
    }

    /// The ranges of a legacy doc `chat_id` (empty for a whole-doc topic).
    pub(crate) fn ranges_of(&self, chat_id: &str) -> Vec<BotSegment> {
        self.inner
            .workspace
            .records::<BotSegment>(p::KIND_BOT_SEGMENTS)
            .into_iter()
            .filter(|s| s.chat_id == chat_id && s.range.is_some())
            .collect()
    }

    /// The entries of topic `segment_id` (a range of `chat`'s doc).
    pub(crate) async fn topic_entries(
        &self,
        chat: &Chat,
        segment_id: &str,
    ) -> Result<Vec<SessionMessageEntry>, EngineError> {
        let row = super::segment(&self.inner.workspace, segment_id)
            .filter(|row| row.chat_id == chat.id)
            .ok_or_else(|| EngineError::Other(format!("No topic \"{segment_id}\".")))?;
        let entries = self.transcript(chat).await?;
        Ok(match &row.range {
            Some(range) => range_slice(&entries, range).to_vec(),
            None => entries,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpts_mark_matches_in_utf16_units() {
        let (text, matches) = excerpt("好的，𠀋 merge 了", &["merge".into()]);
        assert_eq!(text, "好的，𠀋 merge 了");
        assert_eq!(matches, vec![[6, 5]]);
        let long = format!("{} needle {}", "a ".repeat(300), "b ".repeat(300));
        let (text, matches) = excerpt(&long, &["needle".into()]);
        assert!(text.chars().count() <= EXCERPT_MAX);
        assert_eq!(matches.len(), 1);
        let [start, len] = matches[0];
        let units: Vec<u16> = text.encode_utf16().collect();
        assert_eq!(
            String::from_utf16(&units[start..start + len]).unwrap(),
            "needle"
        );
        let (_, both) = excerpt("Merge when green, merge again", &["merge".into()]);
        assert_eq!(both, vec![[0, 5], [18, 5]], "case aside, every match");
    }
}
