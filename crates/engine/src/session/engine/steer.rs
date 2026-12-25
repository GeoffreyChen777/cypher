//! Steering: pushing a prompt into a live run, and the routed-steer ledger
//! that keeps an accepted steer from being lost if the run ends first.

use super::*;

/// Outcome of a steer attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteerOutcome {
    /// Delivered into the live run's steering mailbox.
    Accepted,
    /// No live steerable run — the caller should dispatch the prompt as a new turn.
    NotSteerable,
}

/// One accepted-but-unconfirmed steer: enough to re-dispatch it verbatim.
/// `prompt` is the VISIBLE prompt (the doc user entry); `agent_prompt` the
/// optional EFFECTIVE override the harness should receive; `attachments` the
/// message's own staged paths.
#[derive(Debug, Clone)]
pub(super) struct RoutedSteer {
    pub(super) prompt: String,
    pub(super) agent_prompt: Option<String>,
    pub(super) attachments: Vec<String>,
    pub(super) message_id: String,
}

impl SessionsEngine {
    /// Push a steer prompt into the live run's mailbox, with the attachments
    /// its refs trailer lists. `NotSteerable` when no live steerable run
    /// exists — the caller (command executor) dispatches a new turn.
    pub async fn steer(
        &self,
        chat_id: &str,
        prompt: &str,
        message_id: Option<String>,
    ) -> Result<SteerOutcome, EngineError> {
        let attachments = cypher_proto::attachment_refs::paths(prompt);
        self.steer_augmented(chat_id, prompt, None, attachments, message_id)
            .await
    }
}

impl SessionsEngine {
    /// [`Self::steer`] with an EFFECTIVE harness prompt override (the Comment
    /// feature): the doc entry keeps `prompt` while the harness mailbox
    /// receives `agent_prompt` when present — alignment stripped for any
    /// running harness but Pi ([`agent_prompt_for`]). `attachments` are the
    /// message's own staged paths, inlined by the harness.
    pub async fn steer_augmented(
        &self,
        chat_id: &str,
        prompt: &str,
        agent_prompt: Option<String>,
        attachments: Vec<String>,
        message_id: Option<String>,
    ) -> Result<SteerOutcome, EngineError> {
        let target = lock(&self.inner.runs)
            .get(chat_id)
            .filter(|h| h.steerable && !h.evicting)
            .map(|h| (h.run_id.clone(), h.launch.harness));
        let Some((run_id, harness)) = target else {
            return Ok(SteerOutcome::NotSteerable);
        };
        // A table command the engine answers itself is answered here too,
        // as a notice beside the running turn (docs/design/commands.md §2.6).
        let custom = self.custom_expansion(chat_id, prompt);
        if custom.is_none()
            && let Some(route) = self.engine_route(harness, prompt)
        {
            self.answer_command(chat_id, prompt, agent_prompt.as_deref(), message_id, route)?;
            return Ok(SteerOutcome::Accepted);
        }
        let comments = MessageComment::from_agent_prompt(agent_prompt.as_deref().unwrap_or(""));
        // A custom command steers in with its expansion (docs/design/commands.md §5.2).
        let agent_prompt = match custom {
            Some(expanded) => Some(crate::commands::custom::with_expansion(
                agent_prompt,
                prompt,
                expanded,
            )),
            None => agent_prompt,
        };
        let user_id = message_id.clone().unwrap_or_else(new_id);
        // Accepted: the ledger entry and the mailbox send are atomic under
        // the ledger lock — the entry goes in BEFORE try_send, so the run
        // task can never observe an accepted mailbox message without its
        // ledger entry (the parked-pi path emits Steered immediately on
        // mailbox receive, and the exit drain must always find what it
        // owns). A failed send rolls the exact entry back while still
        // holding the lock. After that, the user entry (client-minted id),
        // then Working BEFORE the lastMessageAt bump — same causal-order
        // invariant as the dispatch route (an observer must never hold [new
        // message, settled status]: the phantom "completed" flash).
        let effective =
            agent_prompt_for(harness, agent_prompt.clone()).unwrap_or_else(|| prompt.to_string());
        let ledger = {
            let mut runs = lock(&self.inner.runs);
            let Some(h) = runs
                .get_mut(chat_id)
                .filter(|h| h.run_id == run_id && h.steerable && !h.evicting)
            else {
                return Ok(SteerOutcome::NotSteerable);
            };
            let ledger = h.routed_steers.clone();
            let mut l = lock(&ledger);
            // Unstripped: an orphan re-dispatch strips for its own harness.
            l.push_back(RoutedSteer {
                prompt: prompt.to_string(),
                agent_prompt: agent_prompt.clone(),
                attachments: attachments.clone(),
                message_id: user_id.clone(),
            });
            let message = SteerMessage {
                prompt: effective,
                message_id: message_id.clone(),
                attachments,
            };
            let ok = h.steer_tx.try_send(message).is_ok();
            if ok {
                h.parked_since = None;
                h.provisional = false;
            } else {
                // Mailbox closed (runtime mid-teardown / non-steering
                // harness): drop the exact entry we just added.
                l.retain(|s| s.message_id != user_id);
            }
            drop(l);
            ok.then_some(ledger)
        };
        let Some(ledger) = ledger else {
            return Ok(SteerOutcome::NotSteerable);
        };
        let handle = self.doc_handle(chat_id)?;
        handle.write_user_prompt(&user_id, prompt, &comments, now_ms())?;
        // A routed steer is a turn too. Fired here (not only on the confirmed
        // path) — a reclaim falls back to dispatch, which just re-snapshots.
        if let Some(request) = self.last_request(chat_id) {
            self.note_turn_start(chat_id, &request.cwd);
        }
        if self.is_live(chat_id, &run_id) {
            self.set_status(chat_id, SessionStatus::Working, false);
            self.inner.note_message(chat_id, prompt);
            if !self.inner.is_ephemeral(chat_id)
                && let Some(titles) = self.inner.titles.get()
                && let Some(last) = self.last_request(chat_id)
            {
                titles.maybe_generate_for_message(
                    chat_id,
                    harness,
                    last.model.as_deref(),
                    prompt,
                    &last.cwd,
                    Some(&user_id),
                );
            }
            return Ok(SteerOutcome::Accepted);
        }
        // The run died around the send. Exit drain claimed the entry → its
        // re-dispatch owns the message; still ours → reclaim and report
        // NotSteerable so the executor falls back to a fresh dispatch
        // (same message id — the doc entry dedupes).
        let reclaimed = {
            let mut ledger = lock(&ledger);
            let before = ledger.len();
            ledger.retain(|s| s.message_id != user_id);
            ledger.len() != before
        };
        if reclaimed {
            return Ok(SteerOutcome::NotSteerable);
        }
        self.inner.note_message(chat_id, prompt);
        Ok(SteerOutcome::Accepted)
    }
}
