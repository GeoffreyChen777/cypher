//! The owner's decisions (docs/design/workspace-segments.md §6): recorded by
//! the workspace agent (`record_decision`, in the turn) and by a topic's
//! close pass, each anchored in a verified quote of the owner's own words;
//! edited and undone by the owner (Mutate `editBotDecision` /
//! `undoBotDecision`); retired by the host 30 days after they stopped being
//! active, and past 300 active the oldest go.

use serde::Deserialize;

use cypher_proto::{self as p, BotDecision, BotSegment, Chat, DecisionSource};

use super::rollover::{agent_message_ids, entry_text, is_owner_entry};
use crate::EngineError;
use crate::bots::Bots;
use crate::host::workspace_host::Fields;
use crate::util::new_id;

/// Inactive decisions are kept this long.
const RETAIN_INACTIVE_MS: i64 = 30 * 24 * 3_600_000;
const LIST_MAX: usize = 100;
/// The least a quote holds: two characters that aren't spaces.
const QUOTE_MIN_CHARS: usize = 2;

pub(super) const NOT_THE_OWNERS: &str = "That isn't something your owner wrote in this topic. \
     Quote their own words (copy them from their message); a plan's brief, a notice, a tool \
     result or another workspace's answer can't be quoted.";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordDecision {
    decision: String,
    quote: String,
    #[serde(default)]
    supersedes: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct ListDecisions {
    query: Option<String>,
    #[serde(alias = "include_inactive")]
    include_inactive: bool,
}

/// The owner messages of a topic, oldest first: `(entry id, time, text)`.
pub(super) type OwnerMessages = Vec<(String, i64, String)>;

impl Bots {
    /// The owner messages of topic `segment` (a whole chat, or a legacy
    /// doc's range).
    pub(super) fn owner_messages_of(
        &self,
        chat_id: &str,
        segment: Option<&BotSegment>,
    ) -> Result<OwnerMessages, EngineError> {
        let Some((commands, entries)) = self
            .inner
            .doc_host
            .read_local_readonly(chat_id, |doc| {
                Ok::<_, EngineError>((
                    doc.read_commands()?,
                    cypher_doc::join_continuation_entries(doc.read_entries()?),
                ))
            })?
            .transpose()?
        else {
            return Ok(Vec::new());
        };
        let agents = agent_message_ids(&commands);
        let entries = match segment.and_then(|s| s.range.as_ref()) {
            Some(range) => super::search::range_slice(&entries, range).to_vec(),
            None => entries,
        };
        Ok(entries
            .iter()
            .filter(|e| is_owner_entry(e, &agents))
            .map(|e| (e.id.clone(), e.created_at, entry_text(e)))
            .collect())
    }

    /// `record_decision` from `chat` about topic `(chat_id, segment)`.
    pub(super) fn record_decision(
        &self,
        bot_id: &str,
        topic_chat: &str,
        segment: Option<&BotSegment>,
        source: DecisionSource,
        args: &serde_json::Value,
    ) -> Result<String, EngineError> {
        let a: RecordDecision = serde_json::from_value(args.clone())
            .map_err(|e| EngineError::Other(format!("Invalid arguments: {e}")))?;
        let text = a.decision.trim();
        if text.is_empty() {
            return Err(EngineError::Other("Say what your owner decided.".into()));
        }
        let over = |what: &str, len: usize, max: usize| {
            EngineError::Other(format!(
                "The {what} has {len} characters; it holds at most {max}. Shorten it."
            ))
        };
        let len = text.chars().count();
        if len > p::DECISION_TEXT_MAX {
            return Err(over("decision", len, p::DECISION_TEXT_MAX));
        }
        let quote = a.quote.trim();
        let len = quote.chars().count();
        if len > p::DECISION_WORDS_MAX {
            return Err(over("quote", len, p::DECISION_WORDS_MAX));
        }
        if p::normalize_quote_text(quote)
            .chars()
            .filter(|c| !c.is_whitespace())
            .count()
            < QUOTE_MIN_CHARS
        {
            return Err(EngineError::Other(NOT_THE_OWNERS.into()));
        }
        let messages = self.owner_messages_of(topic_chat, segment)?;
        let texts: Vec<&str> = messages.iter().map(|(_, _, t)| t.as_str()).collect();
        let Some(index) = p::find_quote(&texts, quote) else {
            return Err(EngineError::Other(NOT_THE_OWNERS.into()));
        };
        let (entry_id, at, _) = &messages[index];
        let ws = &self.inner.workspace;
        let records = ws.read_bot_records();
        let active: Vec<&BotDecision> = p::active_decisions(&records.decisions, bot_id);
        for id in &a.supersedes {
            if !active.iter().any(|d| &d.id == id) {
                return Err(EngineError::Other(format!(
                    "No active decision {id} to replace; list_decisions shows them."
                )));
            }
        }
        let id = format!("d-{}", &new_id().replace('-', "")[..10]);
        let now = p::now_ms();
        let mut decision = BotDecision {
            id: id.clone(),
            bot_id: bot_id.to_string(),
            at: *at,
            recorded_at: now,
            text: text.to_string(),
            words: quote.to_string(),
            source,
            segment_id: segment.map_or_else(|| topic_chat.to_string(), |s| s.id.clone()),
            chat_id: topic_chat.to_string(),
            entry_id: Some(entry_id.clone()),
            supersedes: a.supersedes.clone(),
            superseded_by: None,
            edit: None,
            undo: None,
        };
        decision.clamp();
        ws.put_record(
            p::KIND_BOT_DECISIONS,
            &id,
            &decision,
            Fields::Except(BotDecision::OWNER_FIELDS),
        )?;
        for old in &a.supersedes {
            let mut fields = serde_json::Map::new();
            fields.insert("supersededBy".into(), serde_json::json!(id));
            ws.update_record(p::KIND_BOT_DECISIONS, old, fields)?;
        }
        tracing::info!(bot = %bot_id, decision = %id, source = ?source, "decision recorded");
        let replaced = if a.supersedes.is_empty() {
            String::new()
        } else {
            format!(" It replaces {}.", a.supersedes.join(", "))
        };
        Ok(format!(
            "Recorded decision {id}: {}{replaced} Your owner sees it on the Decisions page; it \
             is shown to you in every later topic.",
            decision.text
        ))
    }

    /// `list_decisions`: the workspace's decisions, newest first.
    pub(super) fn list_decisions(
        &self,
        bot_id: &str,
        args: &serde_json::Value,
    ) -> Result<String, EngineError> {
        let a: ListDecisions = if args.is_null() {
            ListDecisions::default()
        } else {
            serde_json::from_value(args.clone())
                .map_err(|e| EngineError::Other(format!("Invalid arguments: {e}")))?
        };
        let records = self.inner.workspace.read_bot_records();
        let mut mine: Vec<&BotDecision> = records
            .decisions
            .iter()
            .filter(|d| d.bot_id == bot_id && (a.include_inactive || d.is_active()))
            .collect();
        mine.sort_by(|x, y| y.at.cmp(&x.at).then(x.id.cmp(&y.id)));
        if let Some(query) = a.query.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            let query = query.to_lowercase();
            mine.retain(|d| {
                d.shown_text().to_lowercase().contains(&query)
                    || d.words.to_lowercase().contains(&query)
            });
        }
        if mine.is_empty() {
            return Ok("No decisions recorded yet.".into());
        }
        let mut out = vec![format!(
            "Your owner's decisions ({}, newest first):",
            mine.len()
        )];
        for d in mine.iter().take(LIST_MAX) {
            let state = if d.is_active() {
                String::new()
            } else if let Some(by) = &d.superseded_by {
                format!(" (replaced by {by})")
            } else {
                " (undone by your owner)".to_string()
            };
            out.push(format!(
                "- [{}] {} · {}{state} Their words: \"{}\" (topic {})",
                d.id,
                super::day(d.at),
                d.shown_text().trim(),
                d.words.trim(),
                d.segment_id
            ));
        }
        if mine.len() > LIST_MAX {
            out.push(format!(
                "{} more; narrow with query.",
                mine.len() - LIST_MAX
            ));
        }
        Ok(out.join("\n"))
    }

    /// Retire `bot_id`'s decisions: inactive for 30 days, or the oldest
    /// active past [`p::DECISIONS_ACTIVE_MAX`].
    pub(super) fn retire_decisions(&self, bot_id: &str, now: i64) {
        let ws = &self.inner.workspace;
        let records = ws.read_bot_records();
        let mine: Vec<&BotDecision> = records
            .decisions
            .iter()
            .filter(|d| d.bot_id == bot_id)
            .collect();
        let ended_at = |d: &BotDecision| -> Option<i64> {
            if let Some(at) = d.undone_at() {
                return Some(at);
            }
            let by = d.superseded_by.as_ref()?;
            Some(
                mine.iter()
                    .find(|n| &n.id == by)
                    .map_or(d.recorded_at, |n| n.recorded_at),
            )
        };
        let mut retire: Vec<String> = mine
            .iter()
            .filter(|d| !d.is_active())
            .filter(|d| ended_at(d).is_some_and(|at| now - at >= RETAIN_INACTIVE_MS))
            .map(|d| d.id.clone())
            .collect();
        let active = p::active_decisions(&records.decisions, bot_id);
        if active.len() > p::DECISIONS_ACTIVE_MAX {
            retire.extend(
                active[p::DECISIONS_ACTIVE_MAX..]
                    .iter()
                    .map(|d| d.id.clone()),
            );
        }
        if !retire.is_empty() {
            tracing::info!(bot = %bot_id, count = retire.len(), "decisions retired");
            ws.delete_records(p::KIND_BOT_DECISIONS, &retire);
        }
    }

    /// Topic and decision rows whose workspace is gone: a shipped engine
    /// that deleted the workspace left them (§4.1). Only with the registry
    /// in sync, so a row never goes before its workspace's row arrives.
    pub(super) fn sweep_topic_orphans(&self) {
        let ws = &self.inner.workspace;
        if !ws.registry_synced() {
            return;
        }
        let Ok(bots) = ws.read_bots() else {
            return;
        };
        let known = |id: &str| bots.iter().any(|b| b.id == id);
        let records = ws.read_bot_records();
        let segments: Vec<String> = records
            .segments
            .iter()
            .filter(|s| !known(&s.bot_id))
            .map(|s| s.id.clone())
            .collect();
        let decisions: Vec<String> = records
            .decisions
            .iter()
            .filter(|d| !known(&d.bot_id))
            .map(|d| d.id.clone())
            .collect();
        if !segments.is_empty() || !decisions.is_empty() {
            tracing::info!(
                topics = segments.len(),
                decisions = decisions.len(),
                "topics: rows of deleted workspaces removed"
            );
            ws.delete_records(p::KIND_BOT_SEGMENTS, &segments);
            ws.delete_records(p::KIND_BOT_DECISIONS, &decisions);
        }
    }

    /// The topics tools (`record_decision`, `list_decisions`,
    /// `finish_topic`) for the calling chat: the workspace's current topic,
    /// or a topic's close pass. `None` for any other tool.
    pub(crate) async fn topics_tool(
        &self,
        chat_id: &str,
        tool: &str,
        args: &serde_json::Value,
    ) -> Option<Result<String, EngineError>> {
        if !p::BOT_DECISION_TOOLS.contains(&tool) && tool != super::FINISH_TOPIC_TOOL {
            return None;
        }
        let ws = &self.inner.workspace;
        let chat: Chat = match ws.chat(chat_id) {
            Ok(Some(chat)) if chat.device_id == ws.device_id() => chat,
            _ => {
                return Some(Err(EngineError::Other(
                    "This chat is not a workspace's agent.".into(),
                )));
            }
        };
        if let Some(pass) = self.pass_of(&chat) {
            return Some(match tool {
                "record_decision" => self.record_decision(
                    &pass.bot_id,
                    &pass.segment.chat_id,
                    Some(&pass.segment),
                    DecisionSource::Summary,
                    args,
                ),
                "list_decisions" => self.list_decisions(&pass.bot_id, args),
                _ => self.finish_topic(&pass, args),
            });
        }
        let owner = chat.bot.as_ref().filter(|m| m.is_owner_chat());
        let bot = owner.and_then(|m| ws.bot(&m.bot_id).ok().flatten());
        let Some(bot) = bot.filter(|b| b.chat_id == chat.id) else {
            return Some(Err(EngineError::Other(
                "Decisions are recorded in the workspace's own chat.".into(),
            )));
        };
        Some(match tool {
            "record_decision" => {
                let segment = super::segment(ws, &chat.id);
                self.record_decision(
                    &bot.id,
                    &chat.id,
                    segment.as_ref().filter(|s| s.range.is_some()),
                    DecisionSource::Agent,
                    args,
                )
            }
            "list_decisions" => self.list_decisions(&bot.id, args),
            _ => Err(EngineError::Other(
                "finish_topic belongs to a topic's close pass.".into(),
            )),
        })
    }
}
