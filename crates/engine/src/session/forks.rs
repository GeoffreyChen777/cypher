//! Session Fork (v1) engine service.
//!
//! A Session Fork clones a settled transcript prefix into a NEW durable root
//! Chat (id = the client-minted `requestId`) backed by a fresh Pi session.
//! The source chat, its transcript, and its pi session file are never
//! mutated — the pi side is materialized by a SEPARATE `--no-extensions`
//! helper process (`PiHarness::fork_session`), never the source chat's live
//! client.
//!
//! Authoritative order (promotion discipline, reused from Side
//! Chats): the target doc is opened EPHEMERAL and populated, then
//! `prepare_promotion` persists the snapshot FIRST, the fork Chat row lands,
//! then `finish_promotion` flips the handle + joins chat2. Any failure
//! before the row is published purges the ephemeral target and best-effort
//! deletes ONLY the newly returned pi session file (guarded to the managed
//! session root — the source file is never touched). A fork BEFORE THE FIRST
//! USER is EMPTY-CONTEXT: real pi returns no persisted session file yet, so
//! the target row is born with `harness_session_id: None` and starts its own
//! fresh session on first send. Retries with the same `requestId` return the
//! existing target chat instead of minting a twin.
//!
//! Pi-only in v1. Child chats, temporary Side Chats, live (Working /
//! AwaitingInput) runs, non-Pi configs, missing hosts/sessions, and
//! unrepresentable boundaries answer a typed [`SessionForkUnavailable`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use cypher_doc::{MessagePart, MessageRole, MessageStatus, SessionMessageEntry};
use cypher_harness::{Harness, HarnessError};
use cypher_proto::{
    Chat, PiForkBoundary, PiSessionForkRequest, PiSessionForkResult, SessionForkCreated,
    SessionForkMode, SessionForkRequest, SessionForkResponse, SessionForkUnavailable,
    SessionForkUnavailableReason, SessionRewindRequest, SessionRewindResponse, SessionRewound,
    SessionStatus,
};
use tokio::sync::Mutex as AsyncMutex;

use crate::EngineError;
use crate::host::doc_host::DocHost;
use crate::host::workspace_host::WorkspaceHost;
use crate::registry::HarnessRegistry;
use crate::session::engine::SessionsEngine;

/// Title bound for `<source title> — Fork` (chars).
const MAX_FORK_TITLE_CHARS: usize = 120;
/// Request id (client-minted target chat id) length bound.
const MAX_REQUEST_ID_CHARS: usize = 256;

/// The pi fork backend seam: production uses the registry's Pi harness; tests
/// inject a fake that answers without spawning a helper process.
#[async_trait]
pub trait PiForkBackend: Send + Sync {
    async fn fork_session(
        &self,
        request: PiSessionForkRequest,
    ) -> Result<PiSessionForkResult, HarnessError>;
}

/// The production backend: the registry-resolved Pi harness (its native
/// fork controller). `None` when the Pi harness cannot be resolved on this
/// device — the backend then answers Unsupported honestly.
struct RegistryForkBackend {
    harness: Option<Arc<dyn Harness>>,
}

#[async_trait]
impl PiForkBackend for RegistryForkBackend {
    async fn fork_session(
        &self,
        request: PiSessionForkRequest,
    ) -> Result<PiSessionForkResult, HarnessError> {
        match &self.harness {
            Some(harness) => harness.fork_session(request).await,
            None => Err(HarnessError::Protocol(
                "pi harness unavailable on this device".into(),
            )),
        }
    }
}

struct Inner {
    sessions: SessionsEngine,
    doc_host: DocHost,
    workspace: WorkspaceHost,
    pi_sessions_root: PathBuf,
    backend: Arc<dyn PiForkBackend>,
    /// Serializes the target-doc creation + promotion mutation so concurrent
    /// forks (any source) can never race the read-then-create target check
    /// and mint twins or double-populate a target doc. The slow pi helper
    /// call runs OUTSIDE this lock; only the ephemeral-create → row-publish
    /// section holds it.
    mutation_lock: AsyncMutex<()>,
}

/// Session Fork v1 manager.
#[derive(Clone)]
pub struct SessionForks {
    inner: Arc<Inner>,
}

impl SessionForks {
    /// Assemble against the registry's Pi harness. `pi_sessions_root` is the
    /// cypher-owned pi session store (`<profile store>/agent-sessions`) —
    /// the guard for best-effort deletion of a freshly returned fork session
    /// file on a failed promotion (the SOURCE file is never deleted).
    pub fn new(
        sessions: SessionsEngine,
        doc_host: DocHost,
        workspace: WorkspaceHost,
        registry: Arc<HarnessRegistry>,
        pi_sessions_root: PathBuf,
    ) -> Self {
        let harness = registry.resolve(cypher_proto::HarnessId::Pi).ok();
        Self {
            inner: Arc::new(Inner {
                sessions,
                doc_host,
                workspace,
                pi_sessions_root,
                backend: Arc::new(RegistryForkBackend { harness }),
                mutation_lock: AsyncMutex::new(()),
            }),
        }
    }

    /// Test seam: assemble against an injected fork backend.
    pub fn with_backend(
        sessions: SessionsEngine,
        doc_host: DocHost,
        workspace: WorkspaceHost,
        pi_sessions_root: PathBuf,
        backend: Arc<dyn PiForkBackend>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                sessions,
                doc_host,
                workspace,
                pi_sessions_root,
                backend,
                mutation_lock: AsyncMutex::new(()),
            }),
        }
    }

    /// `ForkSession` handler. Returns a typed [`SessionForkResponse`]; only
    /// genuinely unexpected failures surface as `EngineError`.
    pub async fn fork(
        &self,
        request: SessionForkRequest,
    ) -> Result<SessionForkResponse, EngineError> {
        if request.request_id.trim().is_empty()
            || request.request_id.chars().count() > MAX_REQUEST_ID_CHARS
        {
            return Ok(unavailable(
                SessionForkUnavailableReason::BoundaryUnavailable,
                "Invalid fork request id.",
            ));
        }
        // The client-minted request id must never collide with the source chat
        // itself (the target would shadow the source row).
        if request.request_id == request.source_chat_id {
            return Ok(unavailable(
                SessionForkUnavailableReason::BoundaryUnavailable,
                "The fork request id cannot equal the source chat id.",
            ));
        }
        let source = match self.validate_source(&request.source_chat_id, Operation::Fork, false)? {
            Ok(chat) => chat,
            Err(unavail) => return Ok(SessionForkResponse::Unavailable(unavail)),
        };

        // Read the authoritative joined source transcript + resolve the
        // boundary + build the visible user prompts (attachment trailers
        // stripped — the pi session stores the full prompt, so the harness
        // maps stripped-to-stripped). Computed BEFORE the live check so an
        // idempotent retry can rebuild the reply from the transcript alone.
        let source_handle = self
            .inner
            .doc_host
            .open(&source.id)
            .map_err(|_| EngineError::Other("source chat doc unavailable".into()))?;
        let raw = source_handle.doc().read_entries()?;
        let joined = cypher_doc::join_continuation_entries(raw.clone());
        let plan = match compute_boundary(&joined, &request.anchor_message_id) {
            Ok(plan) => plan,
            Err(reason) => return Ok(unavailable(reason, boundary_message(reason))),
        };
        let visible_prompts: Vec<String> = joined
            .iter()
            .filter(|e| e.role == MessageRole::User)
            .map(visible_text_of)
            .collect();

        // Idempotence FIRST: a target chat for this request id already exists
        // (a lost-reply retry). Return it WITHOUT quiescing the source or
        // re-running the pi helper — even when the source is now running. The
        // mutation-lock recheck below still guards the concurrent race.
        if let Some(existing) = self.inner.workspace.chat(&request.request_id)? {
            if let Err(unavail) = self.validate_existing_target(&existing, &source, &plan) {
                return Ok(unavail);
            }
            return Ok(existing_response(
                existing,
                plan.mode,
                plan.composer_text.clone(),
            ));
        }

        // Quiesce a parked (Idle) Pi run before the helper touches the source
        // session — clean path (never an aborted stamp), bounded wait. A
        // native Claude source is left parked: its fork never touches the
        // source's session (the fork point is read from the CC transcript and
        // the target's own first run resumes it with `forkSession`, which
        // writes a new session), and ending its driver would also end what
        // the driver owns — its `cmd &` jobs (D10) and its background
        // subagent watches (docs/design/runtimes.md §15.12).
        match self
            .inner
            .sessions
            .session_status(&source.id)
            .map(|s| s.status)
        {
            Some(SessionStatus::Working) | Some(SessionStatus::AwaitingInput) => {
                return Ok(unavailable(
                    SessionForkUnavailableReason::LiveSession,
                    "The source chat is still running. Fork it once the current \
                     turn settles.",
                ));
            }
            // An Antigravity source is left parked too: its fork is agy's
            // own `session/fork` (or a brief), never the source's session.
            Some(SessionStatus::Idle) if !source.is_claude_native() && !is_agy(&source) => {
                self.inner
                    .sessions
                    .quiesce_idle_for_fork(&source.id)
                    .await?;
            }
            _ => {}
        }

        // The pi-side fork: a separate helper process; the source session
        // file is never mutated. Runs OUTSIDE the mutation lock (this is the
        // slow step). Expected backend failures are classified into typed
        // Unavailable responses; only genuine I/O/infrastructure errors
        // surface as EngineError.
        let source_session = source
            .harness_session_id
            .as_deref()
            .unwrap_or_default()
            .to_string();
        // A native Claude chat: the fork point comes from its CC transcript;
        // the target is born without a session and its first run resumes the
        // source's as a fork (`forkSession`, `resumeSessionAt`).
        let native_point = if source.is_claude_native() {
            match self.native_fork_point(&source, &joined, plan.pi_boundary) {
                Ok(point) => Some(point),
                Err(unavail) => return Ok(SessionForkResponse::Unavailable(unavail)),
            }
        } else {
            None
        };
        let new_session_path = if native_point.is_some() || is_agy(&source) {
            None
        } else {
            let pi_result = match self
                .inner
                .backend
                .fork_session(PiSessionForkRequest {
                    source_session_path: source_session.clone(),
                    visible_user_prompts: visible_prompts,
                    boundary: plan.pi_boundary,
                })
                .await
            {
                Ok(result) => result,
                Err(err) => {
                    return classify_backend_error(&err, Operation::Fork)
                        .map(SessionForkResponse::Unavailable);
                }
            };
            // `None` for an EMPTY-CONTEXT fork before the first user: pi does
            // not persist that session file until the target's first send.
            pi_result.session_path
        };

        // Publish the target: ephemeral doc → snapshot → row → flip. The
        // mutation lock serializes this section; the row check inside makes
        // same-request retries idempotent even under a concurrent fork. When
        // ANOTHER concurrent request already published the target, THIS call's
        // freshly created pi session (when any) is an orphan: best-effort
        // delete it (managed-root guarded — never the source) before
        // returning the existing chat.
        let _mutation = self.inner.mutation_lock.lock().await;
        if let Some(existing) = self.inner.workspace.chat(&request.request_id)? {
            self.delete_managed_session(new_session_path.as_deref());
            if let Err(unavail) = self.validate_existing_target(&existing, &source, &plan) {
                return Ok(unavail);
            }
            return Ok(existing_response(
                existing,
                plan.mode,
                plan.composer_text.clone(),
            ));
        }
        // The helper ran outside the lock. Cypher writes every prompt into the
        // transcript BEFORE dispatching it to pi, so an unchanged transcript
        // proves no prompt raced into the source session meanwhile — the
        // helper no longer refuses pi user entries past the last Cypher
        // prompt, because extensions append those (`/goal` continuations).
        let raw_now = source_handle.doc().read_entries()?;
        if raw_now.len() != raw.len()
            || raw_now
                .iter()
                .zip(&raw)
                .any(|(now, before)| now.id != before.id)
        {
            self.delete_managed_session(new_session_path.as_deref());
            return Ok(unavailable(
                SessionForkUnavailableReason::BoundaryUnavailable,
                "The transcript changed while the fork was being prepared. Try again.",
            ));
        }
        let target_id = request.request_id.clone();
        let target_handle = self.inner.doc_host.open_ephemeral(&target_id)?;
        let to_copy = plan.to_copy(&joined, &raw);
        for entry in &to_copy {
            target_handle.doc().push_message(entry)?;
        }
        if let Err(err) = (|| -> Result<(), EngineError> {
            self.inner.doc_host.prepare_promotion(&target_id)?;
            let title = fork_title(&source);
            // Endpoint preview from the newest copied entry; the sidebar
            // TIMESTAMP is creation `now` (a fork is NEW activity, never
            // buried under the source's old timestamp — `create_fork_chat`
            // stamps `last_message_at`/`last_seen_at` at birth).
            let preview = last_entry_activity(&to_copy);
            // The fork's OWN harness session: a materialized pi file (any
            // boundary past the first user) stamps the row with the fresh
            // path + cwd; an EMPTY-CONTEXT first-user fork has no persisted
            // session yet, so the row keeps `harness_session_id: None` /
            // `harness_session_cwd: None` — its first send starts a FRESH
            // pi session from empty context (the source is Pi-configured, so
            // normal dispatch works).
            let session_id = new_session_path.as_deref();
            let session_cwd = session_id.map(|_| source.cwd.clone().unwrap_or_default());
            self.inner.workspace.create_fork_chat(
                &target_id,
                &source,
                &title,
                session_id,
                session_cwd.as_deref(),
                preview,
            )?;
            self.inner.doc_host.finish_promotion(&target_id)?;
            if let Some(point) = &native_point {
                self.inner
                    .workspace
                    .set_chat_runtime(&target_id, cypher_proto::CLAUDE_SDK_RUNTIME)?;
                self.record_native_fork(&target_id, &source_session, point);
            }
            if is_agy(&source) {
                self.inner
                    .workspace
                    .set_chat_runtime(&target_id, crate::session::native::RUNTIME_AGY)?;
                let kept_joined = &joined[..plan.prefix_end];
                let first_removed_ms = joined.get(plan.prefix_end).map(|e| e.created_at);
                if let Some(from) = self.inner.sessions.agy_sidecar_file(&source.id)
                    && from.is_file()
                    && let Some(to) = self.inner.sessions.agy_sidecar_file(&target_id)
                    && !to.exists()
                    && let Err(err) = write_sanitized_agy_sidecar(
                        &from,
                        &to,
                        true,
                        plan.pi_boundary,
                        kept_joined.is_empty(),
                        first_removed_ms,
                    )
                {
                    tracing::warn!(
                        source = %source.id,
                        target = %target_id,
                        error = %err,
                        "could not prepare Antigravity sidecar for fork"
                    );
                }
                self.record_agy_restart(
                    &source.id,
                    &target_id,
                    &source_session,
                    plan.pi_boundary,
                    kept_joined,
                );
            }
            Ok(())
        })() {
            // Before the row was published: purge the ephemeral target and
            // best-effort delete ONLY the newly returned pi session file
            // (guarded to the managed session root; never the source; a no-op
            // when the fork never materialized a file).
            self.inner.doc_host.purge_chat(&target_id);
            self.delete_managed_session(new_session_path.as_deref());
            return Err(err);
        }
        let chat =
            self.inner.workspace.chat(&target_id)?.ok_or_else(|| {
                EngineError::Other("forked chat row vanished after publish".into())
            })?;
        Ok(SessionForkResponse::Created(SessionForkCreated {
            chat,
            mode: plan.mode,
            composer_text: plan.composer_text.clone(),
        }))
    }

    /// `RewindSession` handler (Session Rewind v1): restart the conversation
    /// from a settled anchor WITHOUT leaving the chat.
    ///
    /// Same boundary vocabulary as a fork ([`compute_boundary`]) and the same
    /// pi helper, but the result lands IN PLACE:
    /// 1. the helper materializes a truncated pi session from the source's
    ///    file (which it never mutates);
    /// 2. the transcript entries past the boundary are deleted from the
    ///    chat's own doc in ONE commit (watchers see one truncation);
    /// 3. the SAME chat row is re-pointed at the truncated session — the
    ///    chat id, tab, sidebar row and doc lineage are untouched, so the
    ///    user stays exactly where they were;
    /// 4. the pre-rewind session file is deleted.
    ///
    /// A USER anchor removes that message too and hands its text back as
    /// `composer_text`; an ASSISTANT anchor keeps the reply and removes what
    /// follows. Rewinding the LATEST entry would remove nothing and is
    /// refused rather than silently re-cloning the session.
    ///
    /// Not idempotent by design and deliberately not retried under one id:
    /// after a successful rewind the anchor is either gone or terminal, so a
    /// duplicate call answers Unavailable instead of cutting deeper.
    pub async fn rewind(
        &self,
        request: SessionRewindRequest,
    ) -> Result<SessionRewindResponse, EngineError> {
        self.rewind_chat(request, false).await
    }

    /// [`Self::rewind`] for context recovery, which also restarts child
    /// chats: the parent waits on the child's result, and the retried turn
    /// answers it instead (see `ContextRecoveryService::hold_done`). A
    /// person's Restart from here still refuses them.
    pub async fn rewind_for_recovery(
        &self,
        request: SessionRewindRequest,
    ) -> Result<SessionRewindResponse, EngineError> {
        self.rewind_chat(request, true).await
    }

    async fn rewind_chat(
        &self,
        request: SessionRewindRequest,
        allow_child: bool,
    ) -> Result<SessionRewindResponse, EngineError> {
        let chat = match self.validate_source(&request.chat_id, Operation::Rewind, allow_child)? {
            Ok(chat) => chat,
            Err(unavail) => return Ok(SessionRewindResponse::Unavailable(unavail)),
        };

        let handle = self
            .inner
            .doc_host
            .open(&chat.id)
            .map_err(|_| EngineError::Other("chat doc unavailable".into()))?;
        let raw = handle.doc().read_entries()?;
        let joined = cypher_doc::join_continuation_entries(raw.clone());
        let plan = match compute_boundary(&joined, &request.anchor_message_id) {
            Ok(plan) => plan,
            Err(reason) => return Ok(rewind_unavailable(reason, rewind_boundary_message(reason))),
        };
        // `CloneLeaf` is exactly the "anchor is the newest entry" case: a
        // rewind there would delete nothing and still spend a pi session.
        if matches!(plan.pi_boundary, PiForkBoundary::CloneLeaf) {
            return Ok(rewind_unavailable(
                SessionForkUnavailableReason::BoundaryUnavailable,
                "This is already the last message — there is nothing after it \
                 to remove.",
            ));
        }
        let visible_prompts: Vec<String> = joined
            .iter()
            .filter(|e| e.role == MessageRole::User)
            .map(visible_text_of)
            .collect();

        // A live turn owns both the transcript tail and the pi session; only
        // a parked (Idle) run may be quiesced out of the way.
        match self
            .inner
            .sessions
            .session_status(&chat.id)
            .map(|s| s.status)
        {
            Some(SessionStatus::Working) | Some(SessionStatus::AwaitingInput) => {
                return Ok(rewind_unavailable(
                    SessionForkUnavailableReason::LiveSession,
                    "The chat is still running. Restart from a message once \
                     the current turn settles.",
                ));
            }
            Some(SessionStatus::Idle) => {
                self.inner.sessions.quiesce_idle_for_fork(&chat.id).await?;
            }
            _ => {}
        }

        // The pi side: a separate `--no-extensions` helper builds the
        // truncated session from a byte snapshot of the source file. Slow, so
        // it runs OUTSIDE the mutation lock; the source file stays intact
        // until the chat is re-pointed below, so every refusal on the way
        // leaves the chat exactly as it was.
        let source_session = chat
            .harness_session_id
            .as_deref()
            .unwrap_or_default()
            .to_string();
        // A native Claude chat restarts in place as a fork of its own CC
        // session, cut at the fork point (§9 "edit turn n").
        let native_point = if chat.is_claude_native() {
            match self.native_fork_point(&chat, &joined, plan.pi_boundary) {
                Ok(point) => Some(point),
                Err(unavail) => return Ok(SessionRewindResponse::Unavailable(unavail)),
            }
        } else {
            None
        };
        let new_session_path = if native_point.is_some() || is_agy(&chat) {
            None
        } else {
            let pi_result = match self
                .inner
                .backend
                .fork_session(PiSessionForkRequest {
                    source_session_path: source_session.clone(),
                    visible_user_prompts: visible_prompts,
                    boundary: plan.pi_boundary,
                })
                .await
            {
                Ok(result) => result,
                Err(err) => {
                    return classify_backend_error(&err, Operation::Rewind)
                        .map(SessionRewindResponse::Unavailable);
                }
            };
            // `None` for a rewind to before the FIRST user: that context is
            // empty and pi persists nothing until the next send.
            pi_result.session_path
        };

        // Publish in place. The mutation lock serializes this against forks
        // and other rewinds; the transcript recheck inside guards the window
        // the slow helper opened — if the doc moved (a queued command drained,
        // a remote device appended), the planned cut no longer describes this
        // transcript and deleting by it could cut the wrong entries.
        let _mutation = self.inner.mutation_lock.lock().await;
        let raw_now = handle.doc().read_entries()?;
        if raw_now.len() != raw.len()
            || raw_now
                .iter()
                .zip(&raw)
                .any(|(now, before)| now.id != before.id)
        {
            self.delete_managed_session(new_session_path.as_deref());
            return Ok(rewind_unavailable(
                SessionForkUnavailableReason::BoundaryUnavailable,
                "The transcript changed while the restart was being prepared. \
                 Try again.",
            ));
        }

        let kept = plan.to_copy(&joined, &raw);
        let keep_ids: HashSet<&str> = kept.iter().map(|e| e.id.as_str()).collect();
        let removed_message_ids: Vec<String> = raw
            .iter()
            .filter(|e| !keep_ids.contains(e.id.as_str()))
            .map(|e| e.id.clone())
            .collect();
        let removed_set: HashSet<String> = removed_message_ids.iter().cloned().collect();
        handle.doc().remove_messages(&removed_set)?;

        // Re-point the chat at the truncated session BEFORE anything can
        // dispatch: the live cache and the durable row are written together,
        // so the next send resumes the rewound context (or starts fresh when
        // the rewind emptied it).
        let session_cwd = chat
            .harness_session_cwd
            .clone()
            .or_else(|| chat.cwd.as_deref().map(crate::git::repos::expand_home))
            .unwrap_or_default();
        self.inner.sessions.rebind_harness_session(
            &chat.id,
            new_session_path.as_deref(),
            &session_cwd,
        );
        if let Some(point) = &native_point {
            // The next run forks the pre-rewind CC session at the cut; its
            // transcript stays (CC's store, and the fork reads it).
            self.record_native_fork(&chat.id, &source_session, point);
        }
        if is_agy(&chat) {
            let kept_joined = &joined[..plan.prefix_end];
            let first_removed_ms = joined.get(plan.prefix_end).map(|e| e.created_at);
            if let Some(sidecar) = self.inner.sessions.agy_sidecar_file(&chat.id)
                && sidecar.is_file()
                && let Err(err) = write_sanitized_agy_sidecar(
                    &sidecar,
                    &sidecar,
                    false,
                    plan.pi_boundary,
                    kept_joined.is_empty(),
                    first_removed_ms,
                )
            {
                tracing::warn!(
                    chat = %chat.id,
                    error = %err,
                    "could not sanitize Antigravity sidecar for rewind"
                );
            }
            self.record_agy_restart(
                &chat.id,
                &chat.id,
                &source_session,
                plan.pi_boundary,
                kept_joined,
            );
        }
        // Nothing resumes the pre-rewind session any more (its parked run was
        // quiesced above, and the new session is self-contained), so it
        // goes rather than piling up on every restart. (An agy session is
        // agy's, never a file of ours.)
        if native_point.is_none()
            && !is_agy(&chat)
            && !source_session.is_empty()
            && new_session_path.as_deref() != Some(&source_session)
        {
            self.delete_managed_session(Some(&source_session));
        }

        // The sidebar's endpoint preview now ends at the new last entry (empty
        // when the rewind emptied the chat).
        self.inner
            .workspace
            .note_message(&chat.id, &last_entry_activity(&kept).unwrap_or_default());

        let chat = self
            .inner
            .workspace
            .chat(&chat.id)?
            .ok_or_else(|| EngineError::Other("chat row vanished during rewind".into()))?;
        Ok(SessionRewindResponse::Rewound(SessionRewound {
            chat,
            mode: plan.mode,
            composer_text: plan.composer_text.clone(),
            removed_message_ids,
        }))
    }

    /// Where a fork of a native Claude chat resumes (§9), read from the
    /// source's CC transcript: before user message *m* = the last assistant
    /// entry before *m*'s uuid (our entry id is the transcript uuid); after
    /// the newest answer = the transcript's last assistant entry.
    fn native_fork_point(
        &self,
        source: &Chat,
        joined: &[SessionMessageEntry],
        boundary: PiForkBoundary,
    ) -> Result<cypher_harness::claude::transcript::ForkPoint, SessionForkUnavailable> {
        use cypher_harness::claude::transcript;
        let refuse = |why: &str| {
            unavail(
                SessionForkUnavailableReason::BoundaryUnavailable,
                &format!("Cannot fork this message: {why}."),
            )
        };
        let session = source.harness_session_id.as_deref().unwrap_or_default();
        let cwd = source
            .harness_session_cwd
            .clone()
            .filter(|c| !c.is_empty())
            .or_else(|| source.cwd.as_deref().map(crate::git::repos::expand_home))
            .unwrap_or_default();
        let root = self
            .inner
            .sessions
            .native_store()
            .and_then(|store| store.cc_root())
            .ok_or_else(|| refuse("the Claude transcript store is unknown on this device"))?;
        let path = transcript::transcript_file(&root, &cwd, session);
        let entries = transcript::entries(&path)
            .map_err(|_| refuse("the Claude session's transcript is not on this device"))?;
        match boundary {
            PiForkBoundary::CloneLeaf => Ok(transcript::fork_at_end(&entries)),
            PiForkBoundary::BeforeUser(index) => {
                let user = joined
                    .iter()
                    .filter(|e| e.role == MessageRole::User)
                    .nth(index)
                    .ok_or_else(|| refuse("the message is not in this chat"))?;
                transcript::fork_before_user(&entries, &user.id)
                    .ok_or_else(|| refuse("the message never reached the Claude session"))
            }
        }
    }

    /// The target's first run resumes `parent` as a fork at `point`; an
    /// empty point starts fresh, with nothing pending.
    fn record_native_fork(
        &self,
        chat_id: &str,
        parent: &str,
        point: &cypher_harness::claude::transcript::ForkPoint,
    ) {
        let Some(store) = self.inner.sessions.native_store() else {
            return;
        };
        let pending = match point {
            cypher_harness::claude::transcript::ForkPoint::At(at) if !parent.is_empty() => {
                Some(crate::session::native::PendingFork {
                    parent_session: parent.to_owned(),
                    resume_session_at: Some(at.clone()),
                })
            }
            _ => None,
        };
        store.update(chat_id, |state| state.pending_fork = pending);
    }

    /// Where an Antigravity chat's next run starts after a fork or a rewind
    /// (docs/design/antigravity.md §3, updated for agy 1.5.28+ per-turn fork):
    /// - After the newest answer (`CloneLeaf`): whole-session `session/fork`
    ///   (`PendingFork { parent_session, resume_session_at: None }`).
    /// - At any earlier anchor with kept history: if the last kept assistant
    ///   entry has a recorded agy ACP `messageId` (e.g. `"step-5"`) under
    ///   `parent`, write `PendingFork { parent_session, resume_session_at: Some(id) }`
    ///   so agy 1.5.28+ natively truncates via `_meta.jetbrains.air.fork.messageId`.
    ///   Older sessions (no `messageId` recorded) fall back immediately to a
    ///   `PendingHandoff` brief; runtime `-32602` / `< 1.5.28` rejections also
    ///   fall back smoothly in `run_task.rs`.
    /// - Before the first message (`kept.is_empty()`): starts completely fresh.
    fn record_agy_restart(
        &self,
        source_chat_id: &str,
        target_chat_id: &str,
        parent: &str,
        boundary: PiForkBoundary,
        kept: &[SessionMessageEntry],
    ) {
        use crate::session::native::{PendingFork, PendingHandoff, RUNTIME_AGY};
        let Some(store) = self.inner.sessions.native_store() else {
            return;
        };
        let whole = matches!(boundary, PiForkBoundary::CloneLeaf) && !parent.is_empty();
        let fork_at = if !whole && !parent.is_empty() && !kept.is_empty() {
            let source_state = store.load(source_chat_id);
            if source_state.agy_message_session.as_deref() == Some(parent) {
                kept.iter()
                    .rev()
                    .find(|entry| entry.role == MessageRole::Assistant)
                    .and_then(|entry| source_state.agy_message_ids.get(&entry.id))
                    .cloned()
            } else {
                None
            }
        } else {
            None
        };
        let use_native_fork = whole || fork_at.is_some();
        store.update(target_chat_id, |state| {
            if target_chat_id == source_chat_id {
                state.agy_message_session = None;
                state.agy_message_ids.clear();
            }
            state.pending_fork = use_native_fork.then(|| PendingFork {
                parent_session: parent.to_owned(),
                resume_session_at: fork_at,
            });
            state.pending_handoff =
                (!use_native_fork && !kept.is_empty()).then(|| PendingHandoff {
                    to: RUNTIME_AGY.to_owned(),
                    from: Some(RUNTIME_AGY.to_owned()),
                    since: 0,
                });
        });
    }

    /// Validate the source chat against every prerequisite shared by a fork
    /// and an in-place rewind (both drive the same pi helper against the same
    /// session store, so the gate is identical — only the wording differs).
    /// `allow_child` admits child chats (recovery rewinds only).
    /// Returns the source [`Chat`] or a typed refusal.
    fn validate_source(
        &self,
        source_chat_id: &str,
        op: Operation,
        allow_child: bool,
    ) -> Result<Result<Chat, SessionForkUnavailable>, EngineError> {
        let Some(chat) = self.inner.workspace.chat(source_chat_id)? else {
            return Ok(Err(unavail(
                SessionForkUnavailableReason::MissingHost,
                "Chat not found.",
            )));
        };
        if self.inner.sessions.is_ephemeral(source_chat_id) {
            return Ok(Err(unavail(
                SessionForkUnavailableReason::TemporarySideChat,
                &format!("Temporary Side Chats cannot be {}.", op.past()),
            )));
        }
        if chat.is_child() && !allow_child {
            return Ok(Err(unavail(
                SessionForkUnavailableReason::ChildChat,
                &format!("Child chats cannot be {}.", op.past()),
            )));
        }
        if chat.device_id != self.inner.doc_host.device_id() {
            return Ok(Err(unavail(
                SessionForkUnavailableReason::MissingHost,
                &format!(
                    "This chat is hosted on another device. It can only be {} \
                     on the device hosting its session.",
                    op.past()
                ),
            )));
        }
        let is_pi = chat
            .config
            .as_ref()
            .is_some_and(|c| c.harness == cypher_proto::HarnessId::Pi);
        // A native Claude chat forks through its CC session (§9); an
        // Antigravity chat through agy's `session/fork` or a brief.
        if !is_pi && !chat.is_claude_native() && !is_agy(&chat) {
            return Ok(Err(unavail(
                SessionForkUnavailableReason::NonPi,
                &format!("{} requires a Pi session (Pi only in v1).", op.noun()),
            )));
        }
        // A native chat's CC transcript is found under its session's own cwd
        // ([`Self::native_fork_point`]), so the row's cwd need not match.
        let session_ok = chat
            .harness_session_id
            .as_deref()
            .is_some_and(|s| !s.is_empty())
            && (chat.is_claude_native()
                || is_agy(&chat)
                || chat.harness_session_cwd.as_deref().is_none_or(|c| {
                    // The stored session cwd is the harness's REAL directory, so the
                    // row's `~` must be expanded before the two can compare equal.
                    c.is_empty()
                        || chat.cwd.as_deref().map(crate::git::repos::expand_home)
                            == Some(c.to_string())
                }));
        if !session_ok {
            return Ok(Err(unavail(
                SessionForkUnavailableReason::MissingSession,
                &format!("This chat has no stored Pi session to {}.", op.verb()),
            )));
        }
        Ok(Ok(chat))
    }

    /// A deleted chat's pi session file goes with it. Only the chat's host
    /// holds the file; the caller has already stopped any run on it (a live
    /// pi child would recreate the file on its next append). A file another
    /// row still names is kept.
    pub fn delete_chat_session(&self, chat: &Chat) {
        if chat.device_id != self.inner.workspace.device_id() {
            return;
        }
        let Some(path) = chat.harness_session_id.as_deref().filter(|p| !p.is_empty()) else {
            return;
        };
        match self.inner.workspace.read_chats() {
            Ok(rows)
                if !rows.iter().any(|row| {
                    row.id != chat.id && row.harness_session_id.as_deref() == Some(path)
                }) => {}
            Ok(_) => return,
            Err(err) => {
                tracing::warn!(chat = %chat.id, error = %err, "pi session delete skipped: chat rows unreadable");
                return;
            }
        }
        self.delete_managed_session(Some(path));
    }

    /// Best-effort delete of a pi session file, guarded to the MANAGED session
    /// root by CANONICAL containment (symlinks and `..` resolved — never
    /// anything outside cypher's own pi store). An already-deleted file is
    /// quiet; `None` (an empty-context first-user fork, which pi never
    /// persisted) is a no-op.
    fn delete_managed_session(&self, path: Option<&str>) {
        let Some(path) = path else { return };
        let Some(canonical) =
            canonicalize_under_root(&PathBuf::from(path), &self.inner.pi_sessions_root)
        else {
            tracing::warn!(
                session = %path,
                root = %self.inner.pi_sessions_root.display(),
                "pi session delete refused: session path outside managed root"
            );
            return;
        };
        match std::fs::remove_file(&canonical) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // Already gone — quiet.
            }
            Err(err) => {
                tracing::warn!(session = %canonical.display(), error = %err, "pi session delete failed");
            }
        }
    }

    /// Validate an already-existing target chat (a lost-reply retry or a
    /// concurrent same-request race). The target must be a ROOT chat matching
    /// the source's host/config/cwd with a DIFFERENT harness session path —
    /// anything else means the client-minted request id collides with an
    /// unrelated chat and must be refused rather than silently returned.
    ///
    /// The expected PLAN boundary gates the session-state half of the match:
    /// a fork past the FIRST USER (or a leaf clone) ALWAYS materializes a
    /// persisted session, so its target must carry one — an existing target
    /// with no session could only be an unrelated chat (a real fork of that
    /// boundary would have stamped one). An EMPTY-CONTEXT first-user fork
    /// (`BeforeUser(0)`) legitimately leaves `harness_session_id: None`
    /// (real pi persists that file only on the target's first send), so a
    /// session-less target is valid there — and an unexpectedly materialized
    /// first-user path is still required to differ from the source.
    fn validate_existing_target(
        &self,
        existing: &Chat,
        source: &Chat,
        plan: &BoundaryPlan,
    ) -> Result<(), SessionForkResponse> {
        if existing.is_child()
            || existing.device_id != source.device_id
            || existing.cwd != source.cwd
            || existing.config != source.config
            || existing.harness_session_id == source.harness_session_id
        {
            return Err(unavailable(
                SessionForkUnavailableReason::BoundaryUnavailable,
                "The fork request id collides with an existing unrelated chat.",
            ));
        }
        if !matches!(plan.pi_boundary, PiForkBoundary::BeforeUser(0))
            && !source.is_claude_native()
            && !is_agy(source)
            && existing
                .harness_session_id
                .as_deref()
                .is_none_or(|s| s.is_empty())
        {
            return Err(unavailable(
                SessionForkUnavailableReason::BoundaryUnavailable,
                "The fork request id collides with an existing unrelated chat.",
            ));
        }
        Ok(())
    }
}

/// Classify an expected backend [`HarnessError`] into a typed refusal, or
/// `Err(EngineError)` for genuine unexpected I/O/infrastructure failures
/// (which surface as an RPC `Failed`, not a typed Unavailable). Shared by the
/// fork and the in-place rewind — they drive the SAME pi helper, so they fail
/// the same ways.
fn classify_backend_error(
    err: &HarnessError,
    op: Operation,
) -> Result<SessionForkUnavailable, EngineError> {
    match err {
        // The hosting device lacks/needs a newer Pi CLI — actionable update/
        // install guidance, not a boundary problem.
        HarnessError::NotInstalled(_) => Ok(unavail(
            SessionForkUnavailableReason::Unsupported,
            &format!(
                "{} requires the Pi CLI on the device hosting the session. \
                 Install or update it on that device, then retry.",
                op.noun()
            ),
        )),
        HarnessError::Protocol(msg)
            if msg.contains("unsupported for this harness")
                || msg.contains("pi harness unavailable") =>
        {
            Ok(unavail(
                SessionForkUnavailableReason::Unsupported,
                &format!(
                    "The device hosting this session runs an engine or harness \
                     that does not support this ({} is Pi-only in v1). Update \
                     that device and retry.",
                    op.noun().to_lowercase()
                ),
            ))
        }
        // Prompt mapping / boundary / source-safety protocol refusals: the
        // transcript boundary could not be represented on the hosting device.
        // The helper's own reason rides along — without it every one of these
        // refusals reads the same and none can be diagnosed.
        HarnessError::Protocol(msg) if !msg.contains("timed out") => {
            tracing::warn!(operation = op.noun(), reason = %msg, "session fork refused by the pi helper");
            let detail = msg
                .strip_prefix("session fork mapping: ")
                .or_else(|| msg.strip_prefix("session fork: "))
                .unwrap_or(msg);
            Ok(unavail(
                SessionForkUnavailableReason::BoundaryUnavailable,
                &format!(
                    "Cannot {} this message: the session on the hosting device \
                     could not be mapped to the transcript boundary. Reason: {detail}.",
                    op.verb().split(' ').next().unwrap_or("fork")
                ),
            ))
        }
        // A slow/hung helper is an infrastructure problem: surface as a real
        // error (the UI retry keeps the same request id, so a late-created
        // fork is still recovered idempotently).
        HarnessError::Protocol(_) | HarnessError::Io(_) | HarnessError::Unsupported(_) => {
            Err(EngineError::Other(format!("pi session fork failed: {err}")))
        }
    }
}

/// Canonicalize a path for a managed-root deletion WITHOUT requiring the file
/// to exist: the deepest EXISTING ancestor is canonicalized (resolving `..`
/// and symlinks), then the remaining components are appended lexically.
/// `None` when the result would escape `root` (a symlinked ancestor, `..`
/// traversal, or an unresolvable prefix) — the deletion is then refused.
pub(crate) fn canonicalize_under_root(path: &Path, root: &Path) -> Option<PathBuf> {
    let root = std::fs::canonicalize(root).ok()?;
    let mut existing = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let name = existing.file_name()?.to_os_string();
        tail.push(name);
        if !existing.pop() {
            return None;
        }
    }
    let mut base = existing.canonicalize().ok()?;
    for component in tail.iter().rev() {
        if component == ".." {
            return None;
        }
        base.push(component);
    }
    if !base.starts_with(&root) {
        return None;
    }
    Some(base)
}

/// Which operation a shared refusal is worded for. Fork and rewind run the
/// same prerequisites through [`SessionForks::validate_source`]; only the
/// user-facing verb changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Fork,
    Rewind,
}

impl Operation {
    /// Sentence subject: "Session Fork requires a Pi session."
    fn noun(self) -> &'static str {
        match self {
            Self::Fork => "Session Fork",
            Self::Rewind => "Restarting a conversation",
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Self::Fork => "fork from",
            Self::Rewind => "restart from",
        }
    }

    fn past(self) -> &'static str {
        match self {
            Self::Fork => "forked",
            Self::Rewind => "restarted",
        }
    }
}

fn unavail(reason: SessionForkUnavailableReason, message: &str) -> SessionForkUnavailable {
    SessionForkUnavailable {
        reason,
        message: message.to_string(),
    }
}

fn unavailable(reason: SessionForkUnavailableReason, message: &str) -> SessionForkResponse {
    SessionForkResponse::Unavailable(unavail(reason, message))
}

fn rewind_unavailable(
    reason: SessionForkUnavailableReason,
    message: &str,
) -> SessionRewindResponse {
    SessionRewindResponse::Unavailable(unavail(reason, message))
}

fn boundary_message(reason: SessionForkUnavailableReason) -> &'static str {
    match reason {
        SessionForkUnavailableReason::BoundaryUnavailable => {
            "This message cannot be forked: no representable session boundary \
             (not a settled user message, not a latest settled assistant \
             response, or the anchor was not found)."
        }
        _ => "This message cannot be forked.",
    }
}

fn rewind_boundary_message(reason: SessionForkUnavailableReason) -> &'static str {
    match reason {
        SessionForkUnavailableReason::BoundaryUnavailable => {
            "The conversation cannot restart here: no representable session \
             boundary (the message is still streaming, another reply sits \
             between it and the next prompt, or the anchor was not found)."
        }
        _ => "The conversation cannot restart from this message.",
    }
}

/// Reconstruct the Created response for an already-existing target chat (an
/// idempotent retry): re-derive mode/composer from the CURRENT source
/// transcript so the reply stays accurate.
fn existing_response(
    chat: Chat,
    mode: SessionForkMode,
    composer_text: Option<String>,
) -> SessionForkResponse {
    SessionForkResponse::Created(SessionForkCreated {
        chat,
        mode,
        composer_text,
    })
}

/// The visible text of one entry: joined text parts, attachment trailer
/// stripped (absolute image paths never leave the doc).
fn visible_text_of(entry: &SessionMessageEntry) -> String {
    let raw: String = entry
        .parts
        .iter()
        .filter_map(|p| match p {
            MessagePart::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    cypher_harness::pi::fork::strip_attachment_trailer(&raw).to_string()
}

/// The resolved fork boundary for one anchor on the joined transcript.
#[derive(Debug)]
pub(crate) struct BoundaryPlan {
    pub mode: SessionForkMode,
    /// Number of JOINED prefix entries the target copies (exclusive end).
    pub prefix_end: usize,
    pub pi_boundary: PiForkBoundary,
    pub composer_text: Option<String>,
}

impl BoundaryPlan {
    /// The raw entries to copy into the target: the joined prefix's root
    /// entries plus their continuation entries, in raw append order.
    pub(crate) fn to_copy<'a>(
        &self,
        joined: &[SessionMessageEntry],
        raw: &'a [SessionMessageEntry],
    ) -> Vec<&'a SessionMessageEntry> {
        let prefix_ids: HashSet<&str> = joined[..self.prefix_end]
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        raw.iter()
            .filter(|e| {
                prefix_ids.contains(e.id.as_str())
                    || e.continuation_of
                        .as_deref()
                        .is_some_and(|c| prefix_ids.contains(c))
            })
            .collect()
    }
}

/// Compute the fork boundary from the joined transcript.
///
/// - clicked USER: prefix BEFORE the anchor, pi `BeforeUser(anchor ordinal)`,
///   composer prefilled with the anchor's visible text;
/// - clicked ASSISTANT with a LATER user: prefix THROUGH the anchor, pi
///   `BeforeUser(next user ordinal)`;
/// - clicked ASSISTANT with NO later user AND it is the LATEST settled entry:
///   prefix THROUGH the anchor, pi `CloneLeaf`;
/// - anything else: unavailable.
pub(crate) fn compute_boundary(
    joined: &[SessionMessageEntry],
    anchor_id: &str,
) -> Result<BoundaryPlan, SessionForkUnavailableReason> {
    let anchor_ix = joined
        .iter()
        .position(|e| e.id == anchor_id)
        .ok_or(SessionForkUnavailableReason::BoundaryUnavailable)?;
    let anchor = &joined[anchor_ix];
    if anchor.status == Some(MessageStatus::Streaming) {
        return Err(SessionForkUnavailableReason::BoundaryUnavailable);
    }
    let user_ordinal = |up_to: usize| {
        joined[..=up_to]
            .iter()
            .filter(|e| e.role == MessageRole::User)
            .count()
            .saturating_sub(1)
    };
    match anchor.role {
        MessageRole::User => Ok(BoundaryPlan {
            mode: SessionForkMode::EditUser,
            prefix_end: anchor_ix,
            pi_boundary: PiForkBoundary::BeforeUser(user_ordinal(anchor_ix)),
            composer_text: Some(visible_text_of(anchor)),
        }),
        MessageRole::Assistant => {
            let next_user = joined[anchor_ix + 1..]
                .iter()
                .position(|e| e.role == MessageRole::User)
                .map(|rel| anchor_ix + 1 + rel);
            match next_user {
                // The later user must be the IMMEDIATELY NEXT joined entry:
                // `fork before that user` copies the pi session through the
                // anchor, and any intervening assistant/system entry would be
                // included in the Pi context but omitted from the copied
                // Cypher prefix — refuse instead of drifting.
                Some(nu) if nu == anchor_ix + 1 => Ok(BoundaryPlan {
                    mode: SessionForkMode::ContinueAfterAssistant,
                    prefix_end: anchor_ix + 1,
                    pi_boundary: PiForkBoundary::BeforeUser(user_ordinal(nu)),
                    composer_text: None,
                }),
                Some(_) => Err(SessionForkUnavailableReason::BoundaryUnavailable),
                // No later user: clone at the leaf ONLY when the anchor IS the
                // latest settled entry — otherwise clone would pull in later
                // assistant-only entries past the clicked boundary.
                None if anchor_ix == joined.len() - 1 => Ok(BoundaryPlan {
                    mode: SessionForkMode::ContinueAfterAssistant,
                    prefix_end: anchor_ix + 1,
                    pi_boundary: PiForkBoundary::CloneLeaf,
                    composer_text: None,
                }),
                None => Err(SessionForkUnavailableReason::BoundaryUnavailable),
            }
        }
        MessageRole::System => Err(SessionForkUnavailableReason::BoundaryUnavailable),
    }
}

/// Copy or rewrite an Antigravity sidecar JSONL (`agy-runtime/<chat>/sidecar.jsonl`)
/// consistently on fork or rewind:
/// - On a fork (`is_fork`), always strip background subagent task outbox entries
///   (`agent-squad-task-state`) so the forked chat never replays the parent's tasks.
/// - On a truncated fork or rewind (`!CloneLeaf`), drop sidecar entries stamped at
///   or after `first_removed_ms` (post-cut `codemode-store`, grants, mode flips,
///   subagent outbox). When the cut removes all turns (`kept_empty`), also drop
///   turn-produced entries (`agent-squad-task-state`, `codemode-store`,
///   `cypher-translation-input`, `*-given`) even if they lack a timestamp.
pub(crate) fn write_sanitized_agy_sidecar(
    from: &Path,
    to: &Path,
    is_fork: bool,
    boundary: PiForkBoundary,
    kept_empty: bool,
    first_removed_ms: Option<i64>,
) -> std::io::Result<()> {
    let raw = std::fs::read_to_string(from)?;
    let truncated = !matches!(boundary, PiForkBoundary::CloneLeaf);
    let mut kept_lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let entry_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if is_fork && entry_type == "agent-squad-task-state" {
            continue;
        }
        if truncated {
            if kept_empty
                && matches!(
                    entry_type,
                    "agent-squad-task-state"
                        | "codemode-store"
                        | "cypher-translation-input"
                        | "cypher-delegation.given"
                        | "cypher-explain.given"
                        | "cypher-codemode.given"
                )
            {
                continue;
            }
            if let Some(cutoff) = first_removed_ms
                && let Some(time_str) = value.get("time").and_then(|v| v.as_str())
                && let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(time_str)
                && parsed.timestamp_millis() >= cutoff
            {
                continue;
            }
        }
        kept_lines.push(trimmed);
    }
    if kept_lines.is_empty() {
        if !is_fork {
            match std::fs::remove_file(to) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
                _ => {}
            }
        }
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = kept_lines.join("\n");
    out.push('\n');
    let partial = to.with_extension("jsonl.partial");
    std::fs::write(&partial, out)?;
    std::fs::rename(&partial, to)?;
    Ok(())
}

/// An Antigravity chat (docs/design/antigravity.md).
fn is_agy(chat: &Chat) -> bool {
    chat.config
        .as_ref()
        .is_some_and(|config| config.harness == cypher_proto::HarnessId::Antigravity)
}

pub(crate) fn fork_title(source: &Chat) -> String {
    let base = source
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("New session");
    let mut title = format!("{base} — Fork");
    if title.chars().count() > MAX_FORK_TITLE_CHARS {
        title = title.chars().take(MAX_FORK_TITLE_CHARS).collect();
    }
    title
}

/// The fork row's sidebar ENDPOINT PREVIEW from the NEWEST copied entry: its
/// visible text (first 120 chars). `None` for an empty prefix (a fork before
/// the very first user message). The row's TIMESTAMP is the creation time
/// (see `create_fork_chat`), so the preview and the recency sort are
/// independent.
fn last_entry_activity(entries: &[&SessionMessageEntry]) -> Option<String> {
    let last = entries.last()?;
    let text: String = last
        .parts
        .iter()
        .filter_map(|p| match p {
            MessagePart::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    (!text.trim().is_empty()).then(|| text.chars().take(120).collect())
}

#[cfg(test)]
mod tests;
