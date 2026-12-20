//! What the memory service (`crate::memory`, docs/design/memory.md) uses of
//! the bot track: the search index and transcript rendering behind
//! `search_history` and `read_history`, the taint of peer answers, the
//! activity log, and how a hidden run ended.
//!
//! The caller decides which chats a reader may see; everything here works
//! on the chats it is given.

use std::collections::HashMap;

use chrono::Utc;

use cypher_doc::SessionCommandPayload;
use cypher_proto::{ActivityKind, Bot, BotScope, Chat, ProjectGrant};

use super::Bots;
use super::memory::record_activity;
use super::tools::{View, find, render_session};
use crate::EngineError;
use crate::util::off_runtime;

impl Bots {
    /// A view over exactly `chats`, message text included.
    fn history_view(&self, chats: Vec<Chat>) -> Result<View, EngineError> {
        let workspace = &self.inner.workspace;
        let bot = Bot {
            id: String::new(),
            name: String::new(),
            icon: None,
            color: None,
            host_device_id: workspace.device_id().to_string(),
            chat_id: String::new(),
            instructions: None,
            scope: BotScope {
                projects: ProjectGrant::All,
                include_archived: true,
                transcripts: true,
                ..Default::default()
            },
            capabilities: Default::default(),
            paused: false,
            created_at: Utc::now(),
            plans: Default::default(),
            session_choice: Default::default(),
            topics: Default::default(),
            bot_room_id: None,
            migrated_at: None,
        };
        let sessions = workspace.read_sessions()?;
        Ok(View {
            bot,
            spaces: workspace.read_spaces()?,
            chats,
            sessions: sessions
                .into_iter()
                .map(|s| (s.chat_id.clone(), s))
                .collect::<HashMap<_, _>>(),
            devices: workspace
                .read_devices()?
                .into_iter()
                .map(|d| (d.id, d.name))
                .collect(),
            now: Utc::now(),
        })
    }

    /// `search_history` from `caller`: `query` over `chats` (newest first),
    /// through the index, best matches first. A hit in a workspace chat's
    /// topic is labelled by topic ("this topic" for the caller's own), and
    /// a legacy doc's hits by the range they fall in, numbered inside it
    /// (docs/design/workspace-segments.md §7.3).
    pub(crate) async fn search_history_from(
        &self,
        caller: &str,
        chats: Vec<Chat>,
        query: &str,
        limit: usize,
    ) -> Result<String, EngineError> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() {
            return Err(EngineError::Other(
                "Give search_history some words to find.".into(),
            ));
        }
        let view = self.history_view(chats)?;
        let candidates = view.chats.clone();
        let index = self.inner.index.clone();
        let docs = self.inner.doc_host.clone();
        let find_words = words.clone();
        let found = off_runtime(move || {
            find(
                &candidates,
                &find_words,
                true,
                limit,
                |words, ids| index.search(words, ids),
                |id| docs.read_transcript(id),
            )
        })
        .await
        .map_err(EngineError::Other)?;
        let mut out = vec![if found.hits.is_empty() {
            format!("No past conversations match \"{}\".", words.join(" "))
        } else {
            format!(
                "Past conversations matching \"{}\" (best first; read one with read_history):",
                words.join(" ")
            )
        }];
        for (chat, excerpts) in &found.hits {
            let ranges = self.ranges_of(&chat.id);
            if !ranges.is_empty() {
                self.push_range_hits(&mut out, chat, &ranges, excerpts, caller);
                continue;
            }
            match self.topic_label(chat, None, caller) {
                Some(label) => out.push(format!("- {label}")),
                None => out.push(format!("- {}", view.header(chat))),
            }
            for line in excerpts {
                out.push(format!("  {line}"));
            }
        }
        if found.unstored > 0 {
            out.push(format!(
                "{} conversation(s) have no copy on this device yet and were matched by title only.",
                found.unstored
            ));
        }
        if found.not_searched > 0 {
            out.push(format!(
                "{} older conversation(s) are not indexed yet; only their titles were searched.",
                found.not_searched
            ));
        }
        Ok(out.join("\n"))
    }

    /// A legacy doc's excerpts under the topic (range) each falls in, its
    /// `#n` counted inside the range, as `read_history` on the range id
    /// counts them.
    fn push_range_hits(
        &self,
        out: &mut Vec<String>,
        chat: &Chat,
        ranges: &[cypher_proto::BotSegment],
        excerpts: &[String],
        caller: &str,
    ) {
        let entries = self
            .inner
            .doc_host
            .read_transcript(&chat.id)
            .ok()
            .flatten()
            .unwrap_or_default();
        let bounds: Vec<(usize, usize, &cypher_proto::BotSegment)> = ranges
            .iter()
            .filter_map(|row| {
                let range = row.range.as_ref()?;
                let from = entries.iter().position(|e| e.id == range.from)?;
                let to = entries
                    .iter()
                    .position(|e| e.id == range.to)
                    .unwrap_or(entries.len().saturating_sub(1));
                Some((from, to, row))
            })
            .collect();
        let mut last: Option<&str> = None;
        for line in excerpts {
            let index = line
                .strip_prefix('#')
                .and_then(|rest| rest.split(' ').next())
                .and_then(|n| n.parse::<usize>().ok());
            let found = index.and_then(|i| {
                bounds
                    .iter()
                    .find(|(from, to, _)| (*from..=*to).contains(&i))
                    .map(|(from, _, row)| (i - from, *row))
            });
            match found {
                Some((inside, row)) => {
                    if last != Some(row.id.as_str()) {
                        let label = self
                            .topic_label(chat, Some(row), caller)
                            .unwrap_or_else(|| row.id.clone());
                        out.push(format!("- {label}"));
                        last = Some(row.id.as_str());
                    }
                    let rest = line.split_once(' ').map_or("", |(_, rest)| rest);
                    out.push(format!("  #{inside} {rest}"));
                }
                None => {
                    if last.is_some() || out.last().is_none_or(|l| !l.starts_with("- ")) {
                        out.push(format!(
                            "- {} (session_id {})",
                            chat.title.as_deref().unwrap_or("(untitled)"),
                            chat.id
                        ));
                        last = None;
                    }
                    out.push(format!("  {line}"));
                }
            }
        }
    }

    /// `read_history` on a legacy doc's topic: only its range, `from`
    /// counted inside it.
    pub(crate) async fn read_topic_history(
        &self,
        chat: Chat,
        segment_id: &str,
        from: Option<usize>,
        limit: Option<usize>,
    ) -> Result<String, EngineError> {
        let entries = self.topic_entries(&chat, segment_id).await?;
        let view = self.history_view(vec![chat.clone()])?;
        let label = self
            .topic_label(
                &chat,
                super::topics::segment_row(&self.inner.workspace, segment_id).as_ref(),
                "",
            )
            .unwrap_or_else(|| segment_id.to_string());
        Ok(format!(
            "{label}\n{}",
            render_session(&view, &chat, &entries, from, limit, "read_history")
        ))
    }

    /// `read_history`: one conversation's messages.
    pub(crate) async fn read_history(
        &self,
        chat: Chat,
        from: Option<usize>,
        limit: Option<usize>,
    ) -> Result<String, EngineError> {
        let view = self.history_view(vec![chat.clone()])?;
        let entries = self.transcript(&chat).await?;
        Ok(render_session(
            &view,
            &chat,
            &entries,
            from,
            limit,
            "read_history",
        ))
    }

    /// Why a workspace thread is tainted by another workspace's answer.
    pub(crate) fn peer_taint(&self, chat_id: &str) -> Option<String> {
        self.inner.taint.reason(chat_id)
    }

    /// One line in a workspace's Activity about its memory.
    pub(crate) fn note_memory_activity(&self, bot_id: &str, text: &str, chat_id: Option<&str>) {
        record_activity(
            &self.inner.workspace,
            bot_id,
            ActivityKind::NoteWritten,
            text,
            chat_id.filter(|id| !id.is_empty()),
            None,
        );
    }

    /// How the run started in `chat_id` at `run_at` ended: `(failed, its
    /// last answer or why it failed)`; `None` while it runs.
    pub(crate) fn run_outcome(&self, chat_id: &str, run_at: i64) -> Option<(bool, Option<String>)> {
        let commands = self
            .inner
            .doc_host
            .read_local_readonly(chat_id, |doc| doc.read_commands().unwrap_or_default())
            .ok()?
            .unwrap_or_default();
        let command = commands.iter().rev().find(|c| {
            c.issued_at >= run_at && matches!(c.payload, SessionCommandPayload::Run { .. })
        });
        let status = self
            .inner
            .doc_host
            .sessions()
            .and_then(|sessions| sessions.session_status(chat_id))
            .map(|session| session.status);
        match super::memory::run_progress(run_at, cypher_proto::now_ms(), command, status) {
            None => None,
            Some((failed, reason)) => {
                let result = self.run_text(chat_id, run_at);
                let failed = failed || result.0.is_none();
                Some(if failed {
                    (
                        true,
                        reason
                            .or(result.1)
                            .or_else(|| Some("The run stopped before it finished.".into())),
                    )
                } else {
                    (false, result.0)
                })
            }
        }
    }
}
