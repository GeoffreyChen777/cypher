//! The doc side of a workspace chat in topics
//! (docs/design/workspace-segments.md): a topic doc's size and version, the
//! seal's final checkpoint, and forwarding a send that lands in a closed
//! topic to the current one (§3.5). The rules live in `crate::bots::topics`;
//! this is what needs the doc handles.

use super::*;
use cypher_doc::ForwardedFrom;
use cypher_proto::BotThread;

/// The resolution of a person's send moved to the current topic.
pub const FORWARDED: &str = "Sent in the current topic";
/// An agent's message to a closed topic.
pub const TOPIC_CLOSED: &str = "This topic is closed.";
/// An answer to a question in a closed topic (a topic never closes with
/// one open).
pub const QUESTION_SETTLED: &str = "This question was already settled.";
/// `/topic` sent to a topic that closed meanwhile: the new one is there.
pub const TOPIC_STARTED: &str = "A new topic started already.";

/// A doc's version as hex: its Loro frontiers (as the memory store's
/// `version_hex` writes them).
pub(crate) fn version_hex(doc: &loro::LoroDoc) -> String {
    doc.oplog_frontiers()
        .encode()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl DocHost {
    /// `chat_id`'s doc size: its full snapshot's bytes.
    pub fn doc_bytes(&self, chat_id: &str) -> Result<u64, EngineError> {
        let handle = self.open(chat_id)?;
        Ok(handle.doc.export_snapshot()?.len() as u64)
    }

    /// `chat_id`'s doc version (hex frontiers).
    pub fn doc_version(&self, chat_id: &str) -> Result<String, EngineError> {
        let handle = self.open(chat_id)?;
        Ok(version_hex(handle.doc.doc()))
    }

    /// Post a full checkpoint of `chat_id`'s room now and wait for it: the
    /// seal of a closed topic (§4.3). The row seq it covers, or `None`
    /// without an Edge, a joined room, or when the post failed.
    pub async fn seal_checkpoint(&self, chat_id: &str) -> Option<u64> {
        use base64::Engine as _;
        let edge = self.inner.config.edge.clone()?;
        let handle = self.open(chat_id).ok()?;
        let stats = lock(&handle.chat2).as_ref().map(|client| client.stats())?;
        let snapshot = handle.doc.export_snapshot().ok()?;
        let frontier = handle.doc.doc().oplog_vv().encode();
        let seq_covered = stats.cursor;
        // An encrypted topic seals its checkpoint into its `e2e1` room.
        let cipher = lock(&handle.e2e_cipher).clone();
        let (room, snapshot, frontier) = match &cipher {
            None => ("chat2", snapshot, frontier),
            Some(cipher) => {
                let sealed = cipher.seal_checkpoint(seq_covered, &frontier, &snapshot)?;
                (cypher_e2e::envelope::ROOM, sealed.body, sealed.frontier)
            }
        };
        let bearer = edge.bearer().await?;
        let url = format!(
            "{}/{}/{}/checkpoint?seqCovered={}",
            edge.url.trim_end_matches('/'),
            room,
            chat_id,
            seq_covered
        );
        let size = snapshot.len() as u64;
        let http = self.inner.http.get().clone();
        match http
            .post(&url)
            .bearer_auth(&bearer)
            .header(
                "x-chat2-frontier",
                base64::engine::general_purpose::STANDARD.encode(&frontier),
            )
            .body(snapshot)
            .send()
            .await
        {
            Ok(res) if res.status().is_success() => {
                tracing::info!(chat = %chat_id, seq_covered, "topic sealed with a checkpoint");
                if let Some(client) = &*lock(&handle.chat2) {
                    client.note_checkpoint(seq_covered, size);
                }
                Some(seq_covered)
            }
            Ok(res) => {
                tracing::warn!(chat = %chat_id, status = res.status().as_u16(),
                    "topic seal checkpoint rejected");
                None
            }
            Err(err) => {
                tracing::warn!(chat = %chat_id, error = %err, "topic seal checkpoint failed");
                None
            }
        }
    }

    /// Whether `chat_id` is a closed topic of a workspace chat: its marker
    /// says so (written by the host in the rollover's one batch).
    pub(crate) fn is_closed_topic(&self, chat_id: &str) -> bool {
        self.workspace()
            .and_then(|ws| ws.chat(chat_id).ok().flatten())
            .and_then(|chat| chat.bot)
            .is_some_and(|marker| marker.thread == BotThread::Segment)
    }

    /// What the host does instead of executing `entry` in a closed topic
    /// (§3.5); `None` when `handle`'s chat is not one. A person's Run or
    /// Steer moves to the current topic as a Run with the same words, signed
    /// by this host and carrying where it came from; an agent's is refused;
    /// a Stop has nothing to stop; an answer has no question left.
    pub(super) fn closed_topic_outcome(
        &self,
        handle: &Arc<ChatDocHandle>,
        entry: &SessionCommandEntry,
    ) -> Option<Result<(SessionCommandStatus, Option<String>), EngineError>> {
        if !self.is_closed_topic(&handle.chat_id) {
            return None;
        }
        use crate::bots::topics::{ForwardAction, forward_action};
        let outcome = |status, text: &str| Some(Ok((status, Some(text.to_string()))));
        match forward_action(entry.kind(), entry.author.is_some()) {
            ForwardAction::Nothing => outcome(SessionCommandStatus::Applied, "nothing to stop"),
            ForwardAction::RejectSettled => {
                outcome(SessionCommandStatus::Rejected, QUESTION_SETTLED)
            }
            ForwardAction::RejectClosed => outcome(SessionCommandStatus::Rejected, TOPIC_CLOSED),
            // A `/topic` that raced the rollover asked for what happened.
            ForwardAction::Forward
                if match &entry.payload {
                    SessionCommandPayload::Run { request, .. } => Some(request.prompt.as_str()),
                    SessionCommandPayload::Steer { prompt, .. } => Some(prompt.as_str()),
                    _ => None,
                }
                .and_then(crate::commands::engine_command_name)
                    == Some("topic") =>
            {
                outcome(SessionCommandStatus::Applied, TOPIC_STARTED)
            }
            ForwardAction::Forward => {
                Some(self.forward_to_current_topic(handle, entry).map(|target| {
                    tracing::info!(from = %handle.chat_id, to = %target, command = %entry.id,
                        "send to a closed topic forwarded");
                    (SessionCommandStatus::Applied, Some(FORWARDED.to_string()))
                }))
            }
        }
    }

    /// Queue `entry`'s message in the workspace's current topic; its chat id.
    fn forward_to_current_topic(
        &self,
        handle: &Arc<ChatDocHandle>,
        entry: &SessionCommandEntry,
    ) -> Result<String, EngineError> {
        let ws = self
            .workspace()
            .ok_or_else(|| EngineError::Other("no workspace".into()))?;
        let marker = ws
            .chat(&handle.chat_id)?
            .and_then(|chat| chat.bot)
            .ok_or_else(|| EngineError::Other("not a workspace chat".into()))?;
        let bot = ws
            .bot(&marker.bot_id)?
            .ok_or_else(|| EngineError::Other("This workspace has been deleted.".into()))?;
        let target = bot.chat_id.clone();
        if target == handle.chat_id {
            return Err(EngineError::Other(TOPIC_CLOSED.into()));
        }
        let payload = match &entry.payload {
            SessionCommandPayload::Run {
                request,
                message_id,
                agent_prompt,
            } => {
                let mut request = request.clone();
                request.resume = None;
                request.worktree = None;
                // The uploads were sealed in the closed topic: the seals
                // go with the Run, so nothing is asked for again.
                let target_handle = self.open(&target)?;
                for pending in &request.pending_attachments {
                    if let Some((path, file_name)) =
                        handle.doc.sealed_attachment(&pending.upload_id)?
                    {
                        target_handle
                            .doc
                            .seal_attachment(&pending.upload_id, &path, &file_name)?;
                    }
                }
                SessionCommandPayload::Run {
                    request,
                    message_id: message_id.clone(),
                    agent_prompt: agent_prompt.clone(),
                }
            }
            SessionCommandPayload::Steer {
                prompt,
                message_id,
                agent_prompt,
            } => {
                let request = self
                    .request_from_chat_row(&target, prompt)
                    .ok_or_else(|| EngineError::Other("the current topic has no row".into()))?;
                SessionCommandPayload::Run {
                    request: cypher_proto::RunRequest {
                        attachments: cypher_proto::attachment_refs::paths(prompt),
                        ..request
                    },
                    message_id: message_id.clone().unwrap_or_else(new_id),
                    agent_prompt: agent_prompt.clone(),
                }
            }
            _ => return Err(EngineError::Other("not a message".into())),
        };
        self.queue_forwarded(
            &target,
            payload,
            ForwardedFrom {
                chat_id: handle.chat_id.clone(),
                command_id: entry.id.clone(),
            },
            entry.sent_at.or(Some(entry.issued_at)),
        )?;
        Ok(target)
    }

    /// Queue a person's message in `chat_id` on their behalf, signed by this
    /// host: a send forwarded from a closed topic, or the first message of a
    /// topic `/topic` started (`from` names the command it came with). It
    /// has no author, so the permission check counts it as the owner's words.
    pub(crate) fn queue_forwarded(
        &self,
        chat_id: &str,
        payload: SessionCommandPayload,
        from: ForwardedFrom,
        sent_at: Option<i64>,
    ) -> Result<String, EngineError> {
        let handle = self.open(chat_id)?;
        // A resumed rollover may queue it twice: once is enough.
        if handle
            .doc
            .read_commands()?
            .iter()
            .any(|c| c.forwarded_from.as_ref() == Some(&from))
        {
            return Ok(String::new());
        }
        let id = new_id();
        let now = now_ms();
        let based_on = handle.doc.read_entries()?.last().map(|m| CommandBasedOn {
            turn_id: Some(m.id.clone()),
            frontier: None,
        });
        self.append_command(
            &handle,
            &SessionCommandEntry {
                id: id.clone(),
                payload,
                issued_by: self.inner.config.device_id.clone(),
                issued_at: now,
                based_on,
                expires_at: Some(now + COMMAND_DEFAULT_TTL_MS),
                status: SessionCommandStatus::Pending,
                resolution: None,
                sent_at: sent_at.or(Some(now)),
                dismissed: false,
                author: None,
                forwarded_from: Some(from),
            },
            true,
        )?;
        Ok(id)
    }
}

impl DocHost {
    /// Bring a new topic's doc to life (§3.4 step 5): promote the handle
    /// the rollover built, or, after a restart lost it, open the snapshot
    /// it persisted (which joins the room as any open does).
    pub(crate) fn promote_or_open(&self, chat_id: &str) -> Result<(), EngineError> {
        let ephemeral = lock(&self.inner.handles)
            .get(chat_id)
            .map(|handle| handle.is_ephemeral());
        match ephemeral {
            Some(true) => self.finish_promotion(chat_id),
            Some(false) => Ok(()),
            None => self.open(chat_id).map(drop),
        }
    }

    /// Drop a half-built topic doc no row names yet (a resumed rollover
    /// builds it again).
    pub(crate) fn drop_unpublished(&self, chat_id: &str) {
        let ephemeral = lock(&self.inner.handles)
            .get(chat_id)
            .is_some_and(|handle| handle.is_ephemeral());
        if ephemeral {
            self.purge_chat(chat_id);
        }
    }
}
