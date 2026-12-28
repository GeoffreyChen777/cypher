//! State observation, sending, steering, interrupting and retrying.

use gpui::{AsyncApp, WeakEntity};

use super::*;

impl Composer {
    pub(super) fn on_state_changed(&mut self, cx: &mut Context<Self>) {
        let (key, pending) = {
            let s = self.state.read(cx);
            (
                s.selected_chat.clone().unwrap_or_default(),
                pending_input_request(&s.transcript),
            )
        };

        // Draft swap on chat navigation — the input entity itself survives.
        if key != self.current_key {
            let old_text = self.input.read(cx).text().to_string();
            if old_text.is_empty() {
                self.drafts.remove(&self.current_key);
            } else {
                self.drafts.insert(self.current_key.clone(), old_text);
            }
            let draft = self.drafts.get(&key).cloned().unwrap_or_default();
            self.current_key = key;
            self.failure = None;
            self.sent = None;
            self.wizard = None;
            // Comments are current-chat-only: switching chats discards them
            // (and the inspector/edit state with them).
            self.comments.clear();
            self.comment_edit = None;
            if self.comments_popup.begin_close() {
                crate::kit::popover::reap_popup(cx, |this: &mut Self| &mut this.comments_popup);
            }
            // Attachments stay stashed under their chat key (the map swap IS
            // the navigation); only the transient chrome resets.
            self.preview = None;
            self.reset_mention(None, cx);
            self.reset_issue(None, cx);
            // Route changes snap: a mode difference between the
            // old and new session's composer must not glide across
            // navigation. Killing the in-flight morph here isn't enough —
            // the nav-driven flip only commits AFTER the swapped draft has
            // been re-measured, one or two renders later, so the whole
            // window snaps (see ROUTE_SNAP_MS).
            self.flip_morph = None;
            self.last_rendered_height = 0.0;
            self.route_snap_until = Some(Instant::now() + Duration::from_millis(ROUTE_SNAP_MS));
            self.input.update(cx, |input, cx| input.set_text(draft, cx));
        }

        // Messages a refused run handed back go into their chat's draft.
        self.restore_returned_drafts(cx);

        // Question panel lifecycle (wizard state cached per request id).
        match pending {
            Some((request_id, questions)) if !self.answered_requests.contains(&request_id) => {
                let same = self
                    .wizard
                    .as_ref()
                    .is_some_and(|w| w.request_id == request_id);
                if !same {
                    self.reset_mention(None, cx);
                    self.reset_issue(None, cx);
                    let slash = {
                        let state = self.state.read(cx);
                        state
                            .pending_echoes()
                            .iter()
                            .rev()
                            .chain(state.transcript.iter().rev())
                            .find(|e| e.role == MessageRole::User)
                            .and_then(|e| {
                                let text: String = e
                                    .parts
                                    .iter()
                                    .filter_map(|p| match p {
                                        MessagePart::Text { text, .. } => Some(text.as_str()),
                                        _ => None,
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                let known = self.known_commands(cx);
                                question_slash_owner(&questions, &text, known.as_deref())
                                    .map(str::to_string)
                            })
                    };
                    let pick_only = questions.first().is_some_and(wizard_pick_only);
                    let input_header = questions.first().map(|q| q.header.clone());
                    let mut wizard = Wizard::new(request_id, questions);
                    if let Some(cmd) = slash {
                        wizard = wizard.for_slash(cmd);
                    }
                    // Straight behind an answer this is stage two of a
                    // two-stage question (pi-ask-user's optional comment):
                    // swap it in, don't fade it in over the composer that
                    // just came back.
                    if handoff_quiet(self.answered_at, Instant::now()) {
                        wizard = wizard.quietly();
                    }
                    self.wizard = Some(wizard);
                    self.wizard_opened_at = Some(Instant::now());
                    self.wizard_focus_pending = pick_only;
                    self.advance_task = None;
                    // The composer is unmounting now, so this is the safe
                    // moment to arm its next entrance: a card the user
                    // cancels or the turn supersedes brings it back with the
                    // ordinary fade; answering re-arms the instant swap.
                    self.input_swap_instant = false;
                    self.input.update(cx, |input, cx| {
                        let placeholder = if pick_only {
                            ""
                        } else if input_header.as_deref() == Some("Optional comment") {
                            "Optional comment (press Enter to skip)…"
                        } else if input_header.as_deref() == Some("Custom answer") {
                            "Type your answer…"
                        } else {
                            "Type your own answer, or pick an option above"
                        };
                        input.set_placeholder(placeholder, cx)
                    });
                }
            }
            _ => {
                if let Some(wizard) = self.wizard.as_ref() {
                    // LATCH (original composer.tsx `inputLatch`): a transient
                    // fold/sync blip — or a steer appended behind the
                    // streaming entry — must not unmount the panel and lose
                    // the user's picks. Release only on explicit resolution
                    // (here or on another device) or when a NON-EMPTY
                    // transcript shows the question superseded (a newer
                    // assistant entry took over). Never on run death: the
                    // question stays answerable until answered — the engine
                    // delivers a dead run's answer as a resumed turn.
                    //
                    // An ANSWERED card never reaches here — `wizard_finish`
                    // retires it on the click itself (user requirement: the
                    // panel must go the moment you answer, not one engine
                    // round trip later).
                    let transcript = self.state.read(cx).transcript.clone();
                    let released = input_request_resolved(&transcript, &wizard.request_id)
                        || (!transcript.is_empty()
                            && !self.answered_requests.contains(&wizard.request_id));
                    if released {
                        self.wizard = None;
                        self.advance_task = None;
                        let placeholder = self.idle_placeholder(cx);
                        self.input
                            .update(cx, |input, cx| input.set_placeholder(placeholder, cx));
                    }
                }
            }
        }
        // The resting prompt follows the chat ("Ask <bot>…"), which can name
        // a bot only once its row has arrived; a card's own prompt wins.
        if self.wizard.is_none() {
            let placeholder = self.idle_placeholder(cx);
            if placeholder != self.shown_placeholder {
                self.shown_placeholder = placeholder.clone();
                self.input
                    .update(cx, |input, cx| input.set_placeholder(placeholder, cx));
            }
        }
        if self.slash.token.is_some() {
            let (text, cursor) = {
                let input = self.input.read(cx);
                (input.text().to_string(), input.cursor_offset())
            };
            self.update_slash(&text, cursor, cx);
        }
        self.prefetch_slash_commands(cx);
        cx.notify();
    }

    /// Whether the selected chat has a live run (Stop, Steer): its run
    /// status, not its dot. A chat that only waits on the owner — a blocked
    /// goal after its run ended, a question its run died under — is idle
    /// here, so an answer typed into it goes out as an ordinary send
    /// (docs/design/commands.md §18.1).
    pub(super) fn run_live(&self, cx: &App) -> bool {
        let s = self.state.read(cx);
        s.selected_chat
            .as_deref()
            .is_some_and(|chat_id| s.run_live(chat_id, chrono::Utc::now()))
    }

    /// New-chat sends need a project: with none picked (empty device, or a
    /// selection healed away) the send button dims and submit is a no-op —
    /// project-less `~`-cwd sessions are no longer mintable from the canvas.
    /// A quick chat is the deliberate exception (its folder is minted on
    /// send). Existing chats carry their own project, so they always send.
    pub(super) fn send_blocked(&self, cx: &App) -> bool {
        if self.typed_memory(self.input.read(cx).text(), cx).is_some() {
            return false;
        }
        if matches!(self.transport, ComposerTransport::Main)
            && self
                .pickers
                .read(cx)
                .resolved(cx)
                .harness
                .unwrap_or(HarnessId::Pi)
                == HarnessId::Pi
            && crate::prefs::slash_commands::command_intent(self.input.read(cx).text()).is_some()
        {
            return false;
        }
        // An Antigravity chat (or a pick onto it) whose host refuses every
        // start while permission control is off: the composer's line says
        // so with "Open Permissions", and Send stays dim instead of failing
        // after the send (audit A5; the same blocker the line shows).
        if matches!(self.transport, ComposerTransport::Main)
            && self.pickers.read(cx).agy_send_blocker(cx).is_some()
        {
            return true;
        }
        let state = self.state.read(cx);
        state.selected_chat.is_none()
            && state.selected_space_row().is_none()
            && !state.scratch_pending
    }

    pub(super) fn button_mode(&self, cx: &App) -> SendButtonMode {
        // Attachments and transcript comments are independently sendable.
        // Comment-only live turns must show Steer rather than Stop.
        let has_content = has_send_content(
            !self.input.read(cx).text().trim().is_empty(),
            !self.staged().is_empty(),
            !self.comments.is_empty(),
        );
        send_button_mode(self.run_live(cx), has_content)
    }

    pub(super) fn on_submit(&mut self, cx: &mut Context<Self>) {
        if self.wizard.is_some() {
            // Enter inside the panel's free-text input submits the page — it
            // must never fall through and send a chat message under a panel
            // that is still on screen. `wizard_advance` folds the typed text
            // in on the way. Nothing to send yet: stay (an empty answer
            // would reach the agent as a dismissal).
            if self.wizard_ready(cx) {
                self.wizard_advance(cx);
            }
            return;
        }
        let text = self.input.read(cx).text().trim().to_string();
        if let Some(scope) = self.typed_memory(&text, cx) {
            self.input.update(cx, |input, cx| input.set_text("", cx));
            self.slash = SlashState::default();
            cx.emit(ComposerEvent::OpenMemory { scope });
            return;
        }
        if matches!(self.transport, ComposerTransport::Main)
            && self
                .pickers
                .read(cx)
                .resolved(cx)
                .harness
                .unwrap_or(HarnessId::Pi)
                == HarnessId::Pi
            && let Some(intent) = crate::prefs::slash_commands::command_intent(&text)
        {
            let state = self.state.read(cx);
            let target = state
                .selected_chat_row()
                .map(|c| c.device_id.clone())
                .or_else(|| state.selected_space_row().map(|s| s.device_id.clone()))
                .or_else(|| state.local_device_id.clone());
            self.input.update(cx, |input, cx| input.set_text("", cx));
            self.slash = SlashState::default();
            cx.emit(ComposerEvent::OpenProviders {
                intent,
                target_device: target,
            });
            return;
        }
        match self.button_mode(cx) {
            SendButtonMode::Stop => self.interrupt(cx),
            _ if !has_send_content(
                !text.is_empty(),
                !self.staged().is_empty(),
                !self.comments.is_empty(),
            ) => {}
            _ if self.send_blocked(cx) => {}
            SendButtonMode::Send => self.send(text, false, cx),
            SendButtonMode::Steer => self.send(text, true, cx),
        }
    }

    /// Queue a Run (or Steer) doc command with an optimistic echo. New chats
    /// thread the picked config in: worktree creation (when the isolated toggle
    /// is on), `Mutate createChat` with the `ChatConfig` + cwd, and the model /
    /// reasoning / options on the Run request itself.
    fn send(&mut self, text: String, steer: bool, cx: &mut Context<Self>) {
        // `/permissions <level>` is the composer's own: it sets the chat's
        // level and never reaches the agent.
        if let Some(level) = self.typed_permission(&text, cx) {
            match level {
                Some(level) => {
                    self.pickers
                        .update(cx, |pickers, cx| pickers.pick_permission(level, cx));
                    self.input.update(cx, |input, cx| input.set_text("", cx));
                    self.failure = None;
                }
                None => {
                    self.failure = Some("Pick a level: /permissions ask, project or full".into());
                }
            }
            cx.notify();
            return;
        }
        self.send_with(text, steer, SendDraft::Take, cx);
    }

    /// Compact the selected session (the context ring's click): `/compact`
    /// rides an ordinary Run — every harness that offers the ring
    /// understands it — but the user's draft, attachments and comments stay
    /// put. Never mid-run (a steered `/compact` would reach the model as
    /// text) and never over an in-flight send (replacing `send_task` would
    /// cancel it).
    pub(super) fn compact_context(&mut self, cx: &mut Context<Self>) {
        if self.sending
            || self.run_live(cx)
            || !matches!(self.transport, ComposerTransport::Main)
            || self.state.read(cx).selected_chat.is_none()
        {
            return;
        }
        self.send_with("/compact".into(), false, SendDraft::Keep, cx);
    }

    /// Send `text` beside the draft (a sidebar shortcut's request): the
    /// draft, its attachments and comments stay put, and a live run is
    /// steered as a typed send would be. `Err` says why it didn't go out;
    /// a failure once it has shows in the composer, as a typed send's does.
    pub fn send_aside(&mut self, text: &str, cx: &mut Context<Self>) -> Result<(), SharedString> {
        // A second send would cancel the one in flight.
        if self.sending {
            return Err("A message is still sending.".into());
        }
        let steer = self.run_live(cx);
        if self.send_with(text.to_string(), steer, SendDraft::Keep, cx) {
            Ok(())
        } else {
            Err(self
                .failure
                .clone()
                .unwrap_or_else(|| "It couldn't be sent.".into()))
        }
    }

    /// The checks that block a send before anything is staged or cleared:
    /// on `Err` the draft, comments and attachments all stay put.
    fn validate_send(&self, text: &str, take_draft: bool, cx: &App) -> Result<(), SharedString> {
        let known = self.known_commands(cx);
        let known = known.as_deref();
        if crate::slash_command::slash_command(text, known).is_none()
            && let Some(id) = self.pickers.read(cx).unavailable_pi_model(cx)
        {
            return Err(format!(
                "Model \"{id}\" is no longer available. Reconnect its provider in Settings → Providers, or choose another model."
            ).into());
        }
        // Annotated slash-command sends are blocked with an inline composer
        // error — comments and session references ride the NEXT NORMAL
        // Run/Steer only, and a slash command would be misrouted by the
        // harness's command interception. Everything (draft + comments) is
        // preserved. Comments never exist in a side chat (no annotation
        // surface) and session references are a main-surface feature, so the
        // block is main-only.
        if matches!(self.transport, ComposerTransport::Main) {
            if take_draft && block_slash_with_comments(!self.comments.is_empty(), text, known) {
                return Err(
                    "Comments can't be sent with a slash command — remove the /command or the comments first."
                        .into(),
                );
            }
            if block_slash_with_session_refs(text, known) {
                return Err(
                    "Session references can't be sent with a slash command — remove the /command or the references first."
                        .into(),
                );
            }
            // Send-time cap: pasted/private markup bypasses the picker's
            // insert-time guard, so a raw prompt with more than
            // MAX_SESSION_REFS DISTINCT refs is rejected before anything is
            // cleared (draft/comments/attachments all preserved).
            if session_send_cap_exceeded(text) {
                return Err("Up to 3 session references per message — remove one first.".into());
            }
            if block_slash_with_issue_refs(text, known) {
                return Err(
                    "Issue and pull request references can't be sent with a slash command — remove the /command or the references first."
                        .into(),
                );
            }
            if issue_refs(text).len() > MAX_ISSUE_REFS {
                return Err(
                    "Up to 3 issue or pull request references per message — remove one first."
                        .into(),
                );
            }
        }
        Ok(())
    }

    /// Whether the send went out: `false` when a check stopped it (the
    /// composer's failure line says why).
    fn send_with(
        &mut self,
        text: String,
        steer: bool,
        draft: SendDraft,
        cx: &mut Context<Self>,
    ) -> bool {
        let take_draft = matches!(draft, SendDraft::Take);
        if let Err(message) = self.validate_send(&text, take_draft, cx) {
            self.failure = Some(message);
            cx.notify();
            return false;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.failure = Some("Engine not connected".into());
            cx.notify();
            return false;
        };
        let target = match self.resolve_send_target(cx) {
            Ok(target) => target,
            Err(message) => {
                self.failure = Some(message);
                cx.notify();
                return false;
            }
        };
        // The canvas's switch was for this chat.
        if target.is_new {
            self.encrypt_choice = None;
        }
        let refs = match self.snapshot_send_refs(&text, &target, cx) {
            Ok(refs) => refs,
            Err(message) => {
                self.failure = Some(message);
                cx.notify();
                return false;
            }
        };
        let taken = self.begin_optimistic_send(&text, steer, take_draft, &target, cx);

        let steer_cmd = steer && !target.is_new;
        // Transport identity rides the async block (the side-chat branch
        // dispatches through `SEND_SIDE_CHAT`); the inherited sandbox comes
        // from the fork's synthetic row (the parent's config).
        let transport = self.transport.clone();
        let inherited_sandbox = self
            .state
            .read(cx)
            .selected_chat_row()
            .and_then(|c| c.config.as_ref())
            .map(|c| c.sandbox)
            .unwrap_or(SandboxLevel::WorkspaceWrite);
        let job = SendJob {
            engine,
            target,
            refs,
            text,
            steer_cmd,
            transport,
            inherited_sandbox,
            taken,
        };
        self.send_task = Some(cx.spawn(async move |this, cx| {
            let result = run_send(&job, &this, cx).await;
            this.update(cx, |composer, cx| {
                composer.sending = false;
                // The send has left the streaming stage on EVERY path (sealed,
                // failed mid-upload, or never uploaded at all) — retire the
                // "Uploading n%" trailer so the working spinner goes back to
                // narrating the run instead of a finished upload forever.
                composer.state.update(cx, |s, cx| {
                    s.end_upload_progress(&job.target.chat_id);
                    cx.notify();
                });
                if let Err(message) = result {
                    composer.on_send_failed(job, message, take_draft, cx);
                }
                cx.notify();
            })
            .ok();
        }));
        true
    }

    /// Resolve where a send goes — chat id, checkout plan, model config,
    /// devices and project — NOW, so the async block needs no picker or
    /// state access.
    fn resolve_send_target(&self, cx: &App) -> Result<SendTarget, SharedString> {
        // Chat id: existing selection, or client-minted for the new-chat canvas
        // (the chat then appears from the doc host once the doc materializes).
        let (chat_id, is_new) = match self.state.read(cx).selected_chat.clone() {
            Some(id) => (id, false),
            None => (uuid::Uuid::new_v4().to_string(), true),
        };
        // Where the new session runs (Current checkout / reuse an existing
        // worktree / fresh worktree off the picked base) — resolved NOW so
        // the async block needs no picker access.
        let plan = self.pickers.read(cx).checkout_plan(cx);
        // New-worktree sends need a base ref: with refs never loaded the old
        // path silently fell back to the repo folder. Block the send visibly
        // instead — a request for a new worktree must never silently run in
        // the base checkout.
        if is_new
            && matches!(
                &plan,
                crate::pickers::CheckoutPlan::NewWorktree { base: None }
            )
        {
            return Err("Choose a base ref first — New worktree can't start without one.".into());
        }
        // Fully-resolved model/reasoning/options — concrete values (chat config
        // or defaults), so the engine never has to guess a "default".
        let resolved = self.pickers.read(cx).resolved(cx);
        let existing_cwd = self
            .state
            .read(cx)
            .selected_chat_row()
            .and_then(|c| c.cwd.clone());
        // The PROJECT fixes the new chat's device + base folder — sessions are
        // minted onto the project's device, not necessarily this one. With no
        // project ("Don't work in a project") the composer's device pick is
        // the host and the session runs from `~` there.
        let space = self.state.read(cx).selected_space_row().cloned();
        // A quick chat: the host mints a scratch folder for this chat id
        // before the row is created, and the session runs there.
        let scratch = is_new && space.is_none() && self.state.read(cx).scratch_pending;
        let local_device_id = self.state.read(cx).local_device_id.clone();
        let target_device_id = self.state.read(cx).effective_device_id();
        let device_id = if is_new {
            target_device_id
                .clone()
                .unwrap_or_else(|| "local".to_string())
        } else {
            self.state
                .read(cx)
                .selected_chat_row()
                .map(|c| c.device_id.clone())
                .or_else(|| local_device_id.clone())
                .unwrap_or_else(|| "local".to_string())
        };
        // Uploads/read-backs target the chat's HOST device (forwardable RPCs);
        // for a new chat that's the target device (None when it's local).
        let host_device_id = if is_new {
            target_device_id
                .clone()
                .filter(|id| local_device_id.as_deref() != Some(id.as_str()))
        } else {
            self.state
                .read(cx)
                .selected_chat_row()
                .map(|c| c.device_id.clone())
        };
        let space_id = space.as_ref().map(|s| s.id.clone());
        let space_path = space.as_ref().map(|s| s.path.clone());
        // What the canvas showed: the chat is created as it said.
        let encrypted = if is_new {
            self.new_chat_encryption(cx).create_param()
        } else {
            None
        };
        Ok(SendTarget {
            encrypted,
            chat_id,
            is_new,
            plan,
            resolved,
            existing_cwd,
            scratch,
            local_device_id,
            device_id,
            host_device_id,
            space_id,
            space_path,
        })
    }

    /// Snapshot the issue and session references the prompt carries, and
    /// reject the ones that can never resolve before anything is staged.
    fn snapshot_send_refs(
        &self,
        text: &str,
        target: &SendTarget,
        cx: &App,
    ) -> Result<SendRefs, SharedString> {
        // Issue references (main transport only): each is snapshotted at send
        // time through the chat's host device's `gh`, before anything is
        // created or queued, so a failed lookup leaves nothing behind. A new
        // worktree for a session started from an issue is named after the
        // first one.
        let issues: Vec<IssueRef> = if matches!(self.transport, ComposerTransport::Main) {
            issue_refs(text)
        } else {
            Vec::new()
        };
        let worktree_hint = issues.first().map(issue_worktree_hint);
        // Session references (main transport only): the distinct chat ids the
        // prompt references, in mention order. The referenced rows are
        // resolved against the synced chats snapshot at send time inside the
        // async block; any missing/unreachable/malformed/timeout ref fails
        // the send visibly (the existing failure path restores everything).
        let session_ids: Vec<String> = if matches!(self.transport, ComposerTransport::Main) {
            session_ref_chat_ids(text)
        } else {
            Vec::new()
        };
        // Snapshot the chats rows now (the async block can't read state):
        // referenced ids are resolved against this snapshot at send time, and
        // an id with no row fails the send visibly.
        let session_chats: Vec<Chat> = if session_ids.is_empty() {
            Vec::new()
        } else {
            self.state.read(cx).chats.clone()
        };
        // Host presence for the referenced sessions, snapshotted with the
        // rows: an offline host is read from this device's synced replica
        // instead of waiting out a relay read that can't succeed.
        let offline_hosts: HashSet<String> = {
            let state = self.state.read(cx);
            let now = chrono::Utc::now();
            session_ids
                .iter()
                .filter_map(|id| session_chats.iter().find(|c| &c.id == id))
                .filter(|chat| !state.device_online(&chat.device_id, now))
                .map(|chat| chat.device_id.clone())
                .collect()
        };
        // Authoritative send validation against the snapshot: the current
        // chat and temporary child chats are rejected synchronously (before
        // anything is staged/cleared), with an actionable error and every
        // draft/comment/attachment preserved. Sessions from other projects
        // and other devices are legitimate references. Unknown ids still
        // fail later in async loading.
        if let Some(message) = session_refs_authoritative_error(
            &session_ids,
            (!target.is_new).then_some(target.chat_id.as_str()),
            &session_chats,
        ) {
            return Err(message.into());
        }
        Ok(SendRefs {
            issues,
            worktree_hint,
            session_ids,
            session_chats,
            offline_hosts,
        })
    }

    /// Take the draft and show the send at once: the attachment strip and
    /// input empty, the optimistic echo lands, comments clear, and `Sent` is
    /// emitted — all before the RPCs start.
    fn begin_optimistic_send(
        &mut self,
        text: &str,
        steer: bool,
        take_draft: bool,
        target: &SendTarget,
        cx: &mut Context<Self>,
    ) -> TakenDraft {
        let chat_id = &target.chat_id;
        let is_new = target.is_new;
        // Snapshot-and-clear NOW (use-attachments.ts takeAttachments): the
        // strip empties the instant you hit send; a failure hands the files
        // back into the chat's stash.
        let staged = if take_draft {
            self.preview = None;
            self.attachments
                .remove(&self.current_key)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let message_id = uuid::Uuid::new_v4().to_string();
        let created_at = chrono::Utc::now().timestamp_millis();

        // The echo carries synthetic attachment refs from the first frame, so
        // photos render while the send is still pending instead of waiting for
        // the upload to finish (real paths replace them in the post-upload
        // refresh). The refs resolve instantly: the staged bytes are seeded
        // into the transcript cache under every device key the transcript
        // consults, and the synthetic paths never persist — the queued command
        // and the doc entry are built from `with_attachments` on real paths.
        let echo_paths: Vec<String> = staged
            .iter()
            .map(|att| format!("pending/{}/{}", att.id, att.name))
            .collect();
        let echo_text = attachments::with_attachments(text, &echo_paths);
        seed_echo_images(
            &staged,
            &echo_paths,
            &target.device_id,
            target.local_device_id.as_deref(),
        );

        // Optimistic echo (client-minted id doubles as the persisted message id,
        // so the doc frame dedups it away). It shows the comments this send
        // takes, as the host's entry will.
        let echo_comments: Vec<cypher_doc::MessageComment> = if take_draft {
            self.comments
                .iter()
                .map(DraftComment::message_comment)
                .collect()
        } else {
            Vec::new()
        };
        let echo = echo_entry(&message_id, echo_text, created_at, echo_comments.clone());
        // Label the echo "Steer" now; the ledger's Steer command confirms it
        // once synced (Side Chat has no steer verb).
        let marks_steer = steer && !is_new && matches!(self.transport, ComposerTransport::Main);
        self.state.update(cx, |s, cx| {
            if is_new {
                s.select_chat(Some(chat_id.clone()), cx);
            }
            if marks_steer {
                s.mark_steer(&message_id);
            }
            s.push_echo(chat_id, echo);
            // Working overlay until the host executes the queued command —
            // without it a remote send flashed Completed (and could ring the
            // done-chime) in the queue→drain→sync gap.
            s.begin_pending_send(chat_id, &message_id, chrono::Utc::now());
            cx.notify();
        });

        if take_draft {
            self.input.update(cx, |input, cx| input.set_text("", cx));
            self.drafts.remove(&self.current_key);
        }
        self.failure = None;
        self.sent = None;
        self.sending = true;
        // Comments: snapshot for the command + failure restore, then clear
        // OPTIMISTICALLY (the indicator hides the instant you send). They
        // ride ONLY a normal Run/Steer — RespondInput/interrupt never carry
        // them. Acceptance clears permanently; a queue failure restores them.
        let sent_comments = if take_draft {
            let sent = std::mem::take(&mut self.comments);
            self.comment_edit = None;
            if self.comments_popup.begin_close() {
                crate::kit::popover::reap_popup(cx, |this: &mut Self| &mut this.comments_popup);
            }
            sent
        } else {
            Vec::new()
        };
        cx.emit(ComposerEvent::Sent {
            chat_id: chat_id.clone(),
            message_id: message_id.clone(),
        });
        cx.notify();
        TakenDraft {
            staged,
            message_id,
            created_at,
            echo_comments,
            sent_comments,
        }
    }

    /// The send failed: red banner, echo removed, prompt back in the draft,
    /// staged files back in the chat's stash, comments restored.
    fn on_send_failed(
        &mut self,
        job: SendJob,
        message: String,
        take_draft: bool,
        cx: &mut Context<Self>,
    ) {
        let SendJob {
            target,
            text: restore_text,
            taken,
            ..
        } = job;
        let (chat_id, message_id) = (target.chat_id.as_str(), taken.message_id.as_str());
        let (staged, sent_comments) = (&taken.staged[..], &taken.sent_comments[..]);
        self.failure = Some(message.into());
        self.state.update(cx, |s, cx| {
            s.remove_echo(chat_id, message_id);
            s.end_pending_send(chat_id, message_id);
            cx.notify();
        });
        // A kept draft never left the input — nothing to restore.
        if take_draft {
            self.input
                .update(cx, |input, cx| input.set_text(restore_text, cx));
        }
        if !staged.is_empty() {
            // Merge by id (stashAttachments): files the user staged
            // while the send was in flight survive the hand-back.
            let slot = self.attachments.entry(chat_id.to_string()).or_default();
            let mut merged = staged.to_vec();
            merged.extend(
                slot.drain(..)
                    .filter(|e| !staged.iter().any(|f| f.id == e.id)),
            );
            *slot = merged;
        }
        // Restore the comments taken at send: the snapshot first,
        // then any added DURING the in-flight send (deduped by id)
        // — order is preserved. Only if still in the same chat.
        // Side chats never hold comments (defensive guard).
        if matches!(self.transport, ComposerTransport::Main)
            && self.state.read(cx).selected_chat.as_deref() == Some(chat_id)
        {
            self.comments =
                merge_restored_comments(sent_comments.to_vec(), std::mem::take(&mut self.comments));
        }
    }

    pub(super) fn interrupt(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        match self.transport.clone() {
            ComposerTransport::Main => {
                let Some(chat_id) = self.state.read(cx).selected_chat.clone() else {
                    return;
                };
                let params = serde_json::json!({
                    "chatId": chat_id,
                    "command": { "kind": "interrupt" },
                });
                self.note_sent(Sent::Stop(None), cx);
                self.send_task = Some(cx.spawn(async move |this, cx| {
                    let result = engine.client().call(methods::QUEUE_COMMAND, params).await;
                    this.update(cx, |composer, cx| {
                        let ours =
                            composer.sent.as_ref().map(|(sent, _)| sent) == Some(&Sent::Stop(None));
                        match result {
                            // The notices follow this Stop's outcome.
                            Ok(reply) if ours => {
                                let id = reply["commandId"].as_str().map(str::to_string);
                                if let Some((sent, _)) = composer.sent.as_mut() {
                                    *sent = Sent::Stop(id);
                                }
                            }
                            Ok(_) => {}
                            Err(err) => {
                                if ours {
                                    composer.sent = None;
                                }
                                composer.failure = Some(format!("Stop failed: {err}").into());
                            }
                        }
                        cx.notify();
                    })
                    .ok();
                }));
            }
            ComposerTransport::SideChat(side) => {
                let mut params = serde_json::Map::new();
                params.insert(
                    "sideChatId".into(),
                    serde_json::Value::String(side.side_chat_id.clone()),
                );
                side.with_target(&mut params, self.state.read(cx).local_device_id.as_deref());
                self.send_task = Some(cx.spawn(async move |this, cx| {
                    let result = engine
                        .client()
                        .call(
                            methods::INTERRUPT_SIDE_CHAT,
                            serde_json::Value::Object(params),
                        )
                        .await;
                    if let Err(err) = result {
                        this.update(cx, |composer, cx| {
                            composer.failure = Some(format!("Stop failed: {err}").into());
                            cx.notify();
                        })
                        .ok();
                    }
                }));
            }
        }
    }

    /// Retry one failed durable Run/Steer attempt. The command watch will
    /// repaint the card as Retrying once the new pending attempt lands.
    pub(super) fn retry_failed_command(&mut self, command_id: String, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.failure = Some("Engine not connected".into());
            cx.notify();
            return;
        };
        let Some(chat_id) = self.state.read(cx).selected_chat.clone() else {
            return;
        };
        self.send_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::RETRY_COMMAND,
                    serde_json::json!({
                        "chatId": chat_id,
                        "commandId": command_id,
                    }),
                )
                .await;
            if let Err(err) = result {
                this.update(cx, |composer, cx| {
                    composer.failure = Some(format!("Retry failed: {err}").into());
                    cx.notify();
                })
                .ok();
            }
        }));
    }

    /// Dismiss one failed durable Run/Steer's row (×). Hidden at once from
    /// the local overlay; `DismissCommand` then records it in the chat doc so
    /// it stays dismissed on every device and across restarts. When that
    /// write fails (engine gone, receive-only device) the row stays hidden
    /// for this session and the failure notice says it wasn't saved.
    pub(super) fn dismiss_failed_command(&mut self, command_id: String, cx: &mut Context<Self>) {
        let Some(chat_id) = self.state.read(cx).selected_chat.clone() else {
            return;
        };
        self.state.update(cx, |state, cx| {
            state.dismiss_failed_command(&command_id);
            cx.notify();
        });
        cx.notify();
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.failure = Some("Dismissed on this device only: engine not connected".into());
            return;
        };
        // Detached, not `send_task`: a dismissal must not cancel (or be
        // cancelled by) a send in flight.
        cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::DISMISS_COMMAND,
                    serde_json::json!({
                        "chatId": chat_id,
                        "commandId": command_id,
                    }),
                )
                .await;
            if let Err(err) = result {
                tracing::warn!(%chat_id, command = %command_id, error = %err, "dismiss failed");
                this.update(cx, |composer, cx| {
                    composer.failure = Some(format!("Dismissed on this device only: {err}").into());
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }
}

/// Where a send goes, resolved before anything is staged.
struct SendTarget {
    chat_id: String,
    is_new: bool,
    plan: crate::pickers::CheckoutPlan,
    resolved: crate::pickers::ResolvedRunConfig,
    existing_cwd: Option<String>,
    scratch: bool,
    local_device_id: Option<String>,
    device_id: String,
    host_device_id: Option<String>,
    space_id: Option<String>,
    space_path: Option<String>,
    /// `createChat`'s `encrypted` for a new chat (the canvas's line).
    encrypted: Option<bool>,
}

/// The references a prompt carries, snapshotted at send time (the async
/// block can't read state).
struct SendRefs {
    issues: Vec<IssueRef>,
    worktree_hint: Option<String>,
    session_ids: Vec<String>,
    session_chats: Vec<Chat>,
    offline_hosts: HashSet<String>,
}

/// What the optimistic send took from the composer: the staged files and
/// comments to restore on failure, and the echo's identity.
struct TakenDraft {
    staged: Vec<StagedAttachment>,
    message_id: String,
    created_at: i64,
    echo_comments: Vec<cypher_doc::MessageComment>,
    sent_comments: Vec<DraftComment>,
}

/// Everything the async half of a send owns.
struct SendJob {
    engine: EngineHandle,
    target: SendTarget,
    refs: SendRefs,
    text: String,
    steer_cmd: bool,
    transport: ComposerTransport,
    inherited_sandbox: SandboxLevel,
    taken: TakenDraft,
}

/// A send's working directory: the run's cwd, the chat row's cwd, the
/// branch the footer names and the worktree the host should create.
struct SendCwd {
    cwd: String,
    worktree_cwd: Option<String>,
    chat_branch: Option<String>,
    run_worktree: Option<cypher_proto::WorktreeSpec>,
}

/// The async half of a send: snapshot references, resolve the working
/// directory, create the chat, upload (pre-queue paths), then queue or send.
async fn run_send(
    job: &SendJob,
    this: &WeakEntity<Composer>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let SendJob {
        engine,
        target,
        refs,
        text,
        steer_cmd,
        transport,
        ..
    } = job;
    let staged = &job.taken.staged;
    let is_new = target.is_new;
    let issue_snapshots = fetch_issue_snapshots(
        engine,
        cx.background_executor(),
        target.host_device_id.as_deref(),
        &refs.issues,
    )
    .await?;
    let SendCwd {
        cwd,
        worktree_cwd,
        chat_branch,
        run_worktree,
    } = resolve_send_cwd(job, cx.background_executor()).await?;

    // Best-effort Mutate createChat with the picked config: the
    // engine resolves device + cwd from the PROJECT row when one
    // is picked; project-less chats name the host device outright
    // (idempotent; the doc host would materialize the chat on
    // first command anyway, so failures are non-fatal).
    if is_new {
        let mutate = create_chat_mutation(
            &target.chat_id,
            target.space_id.as_deref(),
            &target.device_id,
            worktree_cwd.as_deref(),
            chat_branch.as_deref(),
            &target.resolved,
            target.encrypted,
        );
        if let Err(err) = engine.client().call(methods::MUTATE, mutate).await {
            tracing::warn!(error = %err, "CreateChat mutate unavailable; doc host will materialize the chat");
        }
    }

    // Queue-first sends (a Main-transport Run with staged
    // attachments) queue the durable command BEFORE any bytes
    // upload: a lost relay frame can't wedge the send and the
    // user's Run intent survives any upload hiccup. Those uploads
    // happen after the queue in the Main branch below. Steer
    // (refs ride the prompt text only — no separate attachments
    // field) and Side Chat (non-durable RPC) keep the pre-upload
    // path. Attachment-less sends have nothing to upload here.
    let queue_first_upload =
        matches!(transport, ComposerTransport::Main) && !steer_cmd && !staged.is_empty();
    let mut content = text.clone();
    let mut attachment_paths: Vec<String> = Vec::new();
    if !staged.is_empty() && !queue_first_upload {
        attachment_paths = pre_upload_attachments(job, cx).await?;
        content = attachments::with_attachments(text, &attachment_paths);
        // Refresh the echo in place with the attachment refs
        // (same id, same clock — the bubble grows its thumbnails
        // without flickering).
        refresh_echo(job, content.clone(), this, cx);
    }

    // Build the effective prompt only after attachment refs have
    // been added to the visible content. This is essential for an
    // annotated Steer (which has no separate attachments field)
    // and keeps Run's harness prompt identical to the visible
    // request transport apart from the annotations.
    //
    // Session references: each referenced transcript is loaded at
    // send time (WatchDocMessages reset, bounded) and composed as
    // UNTRUSTED REFERENCE CONTEXT — background only — ahead of
    // the comments block and the visible request. A missing/
    // unreachable/malformed/timed-out ref fails the send visibly
    // (never silently omitted) and the failure path restores the
    // draft, attachments, and comments.
    let session_contexts = load_session_contexts(
        engine,
        cx.background_executor(),
        target.local_device_id.as_deref(),
        &refs.session_ids,
        &refs.session_chats,
        &refs.offline_hosts,
    )
    .await?;
    let sent_comments = &job.taken.sent_comments;
    let agent_prompt =
        if sent_comments.is_empty() && session_contexts.is_empty() && issue_snapshots.is_empty() {
            None
        } else {
            Some(serialize_reference_prompt(
                &session_contexts,
                &issue_snapshots,
                sent_comments,
                &content,
            ))
        };

    let message_id = &job.taken.message_id;
    match transport {
        ComposerTransport::Main => {
            if *steer_cmd {
                // Steer: the pre-upload path already embedded the
                // attachment refs in `content` (Steer carries no
                // separate attachments field).
                let command = SessionCommandPayload::Steer {
                    prompt: content.clone(),
                    message_id: Some(message_id.clone()),
                    agent_prompt: agent_prompt.clone(),
                };
                queue_command(engine, &target.chat_id, &command).await?;
            } else if queue_first_upload {
                queue_first_run(job, content, cwd, run_worktree, agent_prompt, this, cx).await?;
            } else {
                // Plain Run (no staged attachments): prompt is the
                // bare text, no pending ids.
                let command = run_command(
                    job,
                    content.clone(),
                    cwd,
                    attachment_paths,
                    Vec::new(),
                    run_worktree,
                    agent_prompt.clone(),
                );
                queue_command(engine, &target.chat_id, &command).await?;
            }
        }
        ComposerTransport::SideChat(side) => {
            send_side_chat(job, side, content, cwd, attachment_paths).await?;
        }
    }
    Ok(())
}

/// Resolve the working directory: existing chats keep theirs; new chats run
/// per the checkout plan (t3code env-mode): the space's folder as-is, an
/// EXISTING worktree of the picked ref (a plain cwd override — multiple
/// sessions share one worktree), or a fresh isolated worktree the HOST
/// creates off the picked base ref at command-drain time (the durable
/// WorktreeSpec — never a pre-queue RPC).
async fn resolve_send_cwd(job: &SendJob, executor: &BackgroundExecutor) -> Result<SendCwd, String> {
    let target = &job.target;
    let is_new = target.is_new;
    let mut cwd = if is_new {
        // Project-less sessions run from the host's home dir —
        // "~" is expanded on the host when the run spawns.
        target.space_path.clone().or_else(|| Some("~".to_string()))
    } else {
        target.existing_cwd.clone()
    }
    .unwrap_or_else(|| ".".to_string());
    let mut worktree_cwd: Option<String> = None;
    if target.scratch {
        // The folder must exist on the HOST before the row names
        // it as cwd. Bounded: a lost relay frame fails the send
        // visibly instead of wedging it on "Sending…".
        let path = create_scratch_dir(
            &job.engine,
            executor,
            target.host_device_id.as_deref(),
            &target.chat_id,
        )
        .await?;
        cwd = path.clone();
        worktree_cwd = Some(path);
    }
    // Fresh-worktree plans ride the QUEUED Run command (a
    // WorktreeSpec the HOST materializes at drain time) instead of
    // a blocking CreateWorktree relay RPC here: the RPC had no
    // timeout, so a lost relay frame wedged the send on "Sending…"
    // forever while the session ran remotely anyway.
    // The picked ref rides createChat so the session footer names
    // it from the first frame (it read "Select ref" until the
    // host's diff reconciler got around to stamping the branch).
    let (chat_branch, run_worktree) = if is_new {
        plan_checkout(
            &target.plan,
            target.space_path.as_deref(),
            job.refs.worktree_hint.clone(),
            &mut cwd,
            &mut worktree_cwd,
        )
    } else {
        (None, None)
    };
    Ok(SendCwd {
        cwd,
        worktree_cwd,
        chat_branch,
        run_worktree,
    })
}

/// The legacy pre-upload path (Steer / Side Chat): upload every staged file
/// before the send and seed the transcript cache; returns the final paths.
async fn pre_upload_attachments(job: &SendJob, cx: &mut AsyncApp) -> Result<Vec<String>, String> {
    let target = &job.target;
    let staged = &job.taken.staged;
    let mut attachment_paths: Vec<String> = Vec::new();
    for att in staged {
        // Legacy pre-upload path (Steer / Side Chat): the
        // upload id is internal-only (no durable command
        // references it) and no chat seal is needed.
        let upload_id = uuid::Uuid::new_v4().to_string();
        match attachments::upload_attachment(
            &job.engine,
            cx.background_executor(),
            target.host_device_id.as_deref(),
            att,
            &upload_id,
            None,
            None,
        )
        .await
        {
            Ok(path) => attachment_paths.push(path),
            Err(err) => {
                tracing::warn!(name = %att.name, error = %err, "attachment upload failed");
                return Err(
                    "Couldn't upload the attachment — the device may be offline.".to_string(),
                );
            }
        }
    }
    // Seed the transcript cache from local bytes so the sent
    // bubble's thumbnails never round-trip (seedTranscript-
    // Attachment in the original send path).
    let seed_device = target
        .host_device_id
        .clone()
        .unwrap_or_else(|| target.device_id.clone());
    seed_echo_images(
        staged,
        &attachment_paths,
        &seed_device,
        Some(&target.device_id),
    );
    Ok(attachment_paths)
}

/// Replace the optimistic echo with one carrying `content` (same id, same
/// clock).
fn refresh_echo(job: &SendJob, content: String, this: &WeakEntity<Composer>, cx: &mut AsyncApp) {
    let refreshed = echo_entry(
        &job.taken.message_id,
        content,
        job.taken.created_at,
        job.taken.echo_comments.clone(),
    );
    let echo_chat_id = job.target.chat_id.clone();
    let message_id = &job.taken.message_id;
    this.update(cx, |composer, cx| {
        composer.state.update(cx, |s, cx| {
            s.remove_echo(&echo_chat_id, message_id);
            s.push_echo(&echo_chat_id, refreshed);
            cx.notify();
        });
    })
    .ok();
}

/// How a queue-first send's uploads ended.
enum UploadOutcome {
    /// Every upload sealed: their durable paths, in staged order.
    Sealed(Vec<String>),
    /// An upload failed. `released`: the host was told and the message's
    /// attempts dismissed, so the composer takes the draft back.
    Failed { released: bool },
}

/// A queued Run's uploads: its staged files under their pending ids, each
/// commit sealing against the chat.
struct QueuedUpload {
    engine: EngineHandle,
    host_device_id: Option<String>,
    staged: Vec<StagedAttachment>,
    pending: Vec<cypher_proto::PendingAttachment>,
    chat_id: String,
    message_id: String,
    progress: Arc<std::sync::atomic::AtomicU64>,
}

impl QueuedUpload {
    /// Run the uploads as a task of their own (detached) and report how they
    /// ended. Until they seal, the host holds the Run and every command
    /// queued behind it, so they must not die with the send task (its
    /// composer closed with the tile or the workspace switch, or replaced by
    /// the composer's next action): an upload cancelled halfway left the
    /// chat's queue stuck with nothing said. Drop the receiver and the
    /// uploads still finish; a failure is then left for the failed row.
    fn spawn(self, cx: &AsyncApp) -> futures::channel::oneshot::Receiver<UploadOutcome> {
        let (done_tx, done_rx) = futures::channel::oneshot::channel();
        cx.spawn(async move |cx| {
            let outcome = match self.upload(cx).await {
                Ok(paths) => UploadOutcome::Sealed(paths),
                Err(_) => {
                    // A composer still waiting takes the draft back, so the
                    // message's attempts are dismissed with the report.
                    let take_back = !done_tx.is_canceled();
                    let released = self.report_failure(take_back).await;
                    UploadOutcome::Failed {
                        released: released && take_back,
                    }
                }
            };
            let _ = done_tx.send(outcome);
        })
        .detach();
        done_rx
    }

    async fn upload(&self, cx: &mut AsyncApp) -> Result<Vec<String>, String> {
        let mut paths = Vec::with_capacity(self.staged.len());
        for (att, pending) in self.staged.iter().zip(&self.pending) {
            match attachments::upload_attachment(
                &self.engine,
                cx.background_executor(),
                self.host_device_id.as_deref(),
                att,
                &pending.upload_id,
                Some(&self.chat_id),
                Some(self.progress.clone()),
            )
            .await
            {
                Ok(path) => paths.push(path),
                Err(err) => {
                    tracing::warn!(
                        name = %att.name,
                        error = %err,
                        "post-queue attachment upload failed"
                    );
                    return Err(err);
                }
            }
        }
        Ok(paths)
    }

    /// Tell the host the bytes won't come (`FailUploads`), so it rejects the
    /// Run now instead of after the grace window; `dismiss` also dismisses
    /// the message's attempts. Whether the report went through.
    async fn report_failure(&self, dismiss: bool) -> bool {
        let upload_ids: Vec<&str> = self.pending.iter().map(|p| p.upload_id.as_str()).collect();
        let mut params = serde_json::json!({
            "chatId": self.chat_id,
            "uploadIds": upload_ids,
        });
        if dismiss {
            params["dismissMessageId"] = serde_json::Value::String(self.message_id.clone());
        }
        match self
            .engine
            .client()
            .call(methods::FAIL_UPLOADS, params)
            .await
        {
            Ok(_) => true,
            Err(err) => {
                tracing::warn!(
                    chat = %self.chat_id,
                    error = %err,
                    "couldn't report the failed upload; the host will expire the message"
                );
                false
            }
        }
    }
}

/// Queue-first Run: the durable command carries the Run intent + PENDING
/// attachment descriptors (never the bytes, never pending refs in the
/// transcript — the prompt is the bare text). The host holds the command at
/// WaitForAttachments until every upload is sealed, then resolves the ids to
/// final paths and appends the refs trailer.
async fn queue_first_run(
    job: &SendJob,
    content: String,
    cwd: String,
    run_worktree: Option<cypher_proto::WorktreeSpec>,
    agent_prompt: Option<String>,
    this: &WeakEntity<Composer>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let SendJob {
        engine,
        target,
        text,
        ..
    } = job;
    let staged = &job.taken.staged;
    let chat_id = &target.chat_id;
    let device_id = &target.device_id;
    let host_device_id = &target.host_device_id;
    let pending_attachments: Vec<cypher_proto::PendingAttachment> = staged
        .iter()
        .map(|att| cypher_proto::PendingAttachment {
            upload_id: uuid::Uuid::new_v4().to_string(),
            file_name: att.name.clone(),
        })
        .collect();
    let command = run_command(
        job,
        content.clone(),
        cwd,
        Vec::new(),
        pending_attachments.clone(),
        run_worktree,
        agent_prompt.clone(),
    );
    // Queue FIRST — durable by construction. A queue
    // failure returns Err and the outer failure path
    // restores the draft/stash/comments (nothing was
    // uploaded yet).
    queue_command(engine, chat_id, &command).await?;
    let progress = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let total_bytes = staged
        .iter()
        .map(|attachment| attachment.bytes().len() as u64)
        .sum();
    let progress_for_state = progress.clone();
    let progress_chat_id = chat_id.clone();
    this.update(cx, |composer, cx| {
        composer.state.update(cx, |state, cx| {
            state.begin_upload_progress(&progress_chat_id, total_bytes, progress_for_state);
            cx.notify();
        });
    })
    .ok();
    // The command is durable — now stream the bytes, in a task
    // that outlives this one (see `QueuedUpload::spawn`).
    let done_rx = QueuedUpload {
        engine: engine.clone(),
        host_device_id: host_device_id.clone(),
        staged: staged.clone(),
        pending: pending_attachments.clone(),
        chat_id: chat_id.clone(),
        message_id: job.taken.message_id.clone(),
        progress,
    }
    .spawn(cx);
    let attachment_paths = match done_rx.await {
        Ok(UploadOutcome::Sealed(paths)) => paths,
        // The host has dropped the message: the draft and its files go
        // back in the composer (the caller's failure path).
        Ok(UploadOutcome::Failed { released: true }) => {
            return Err(
                "The attachment didn't finish uploading, so the message wasn't sent. Send it again."
                    .into(),
            );
        }
        // The host couldn't be told: the message stays queued until its
        // grace window ends, then shows as failed.
        Ok(UploadOutcome::Failed { released: false }) => {
            this.update(cx, |composer, cx| {
                composer.sending = false;
                composer.failure = Some(
                    "Attachments couldn't finish uploading. The message stays queued for up to 10 minutes, then shows as failed; attach the files and send it again."
                        .into(),
                );
                cx.notify();
            })
            .ok();
            return Ok(());
        }
        // The upload task went without a word (the app is quitting).
        Err(_) => return Ok(()),
    };
    // Seed the transcript cache from local bytes and
    // refresh the echo with the REAL refs (the queued
    // command's bare prompt is replaced in the doc by
    // the host's entry carrying the trailer).
    let seed_device = host_device_id.clone().unwrap_or_else(|| device_id.clone());
    seed_echo_images(staged, &attachment_paths, &seed_device, Some(device_id));
    refresh_echo(
        job,
        attachments::with_attachments(text, &attachment_paths),
        this,
        cx,
    );
    Ok(())
}

/// Send AND live steer both ride `SendSideChat` with the RunRequest +
/// messageId (the engine resumes the same temporary chat; there is no
/// separate steer verb). The inherited sandbox (parent config) is threaded
/// through instead of the main surface's hardcoded default.
async fn send_side_chat(
    job: &SendJob,
    side: &ComposerSideChat,
    content: String,
    cwd: String,
    attachment_paths: Vec<String>,
) -> Result<(), String> {
    let resolved = &job.target.resolved;
    let request = ComposerSideChat::run_request(
        content.clone(),
        cwd,
        resolved.harness,
        resolved.model.clone(),
        resolved.reasoning,
        resolved.model_options.clone(),
        job.inherited_sandbox,
        attachment_paths,
    );
    let mut params = serde_json::Map::new();
    params.insert(
        "sideChatId".into(),
        serde_json::Value::String(side.side_chat_id.clone()),
    );
    params.insert(
        "request".into(),
        serde_json::to_value(&request).map_err(|e| format!("Send failed: {e}"))?,
    );
    params.insert(
        "messageId".into(),
        serde_json::Value::String(job.taken.message_id.clone()),
    );
    side.with_target(&mut params, job.target.local_device_id.as_deref());
    job.engine
        .client()
        .call(methods::SEND_SIDE_CHAT, serde_json::Value::Object(params))
        .await
        .map_err(|e| format!("Send failed: {e}"))?;
    Ok(())
}

/// The optimistic user entry for a send (the client-minted id doubles as the
/// persisted message id, so the doc frame dedups it away).
fn echo_entry(
    message_id: &str,
    text: String,
    created_at: i64,
    comments: Vec<cypher_doc::MessageComment>,
) -> SessionMessageEntry {
    SessionMessageEntry {
        id: message_id.to_string(),
        role: cypher_doc::MessageRole::User,
        parts: vec![MessagePart::Text {
            id: "t0".into(),
            text,
            agent_text: None,
        }],
        created_at,
        device_id: "local".into(),
        status: None,
        continuation_of: None,
        completed_at: None,
        comments,
        models: Vec::new(),
        turn_changes: None,
        recovery: None,
    }
}

/// Seed the transcript cache with the staged images under `primary`, and
/// under `secondary` too when it names another device, so the sent bubble's
/// thumbnails never round-trip. Plain files render as tiles from the path
/// alone — nothing to seed.
fn seed_echo_images(
    staged: &[StagedAttachment],
    paths: &[String],
    primary: &str,
    secondary: Option<&str>,
) {
    for (path, att) in paths.iter().zip(staged) {
        let Some(image) = att.image() else { continue };
        attachments::seed_attachment(primary, path, &att.name, image.clone());
        if let Some(secondary) = secondary
            && secondary != primary
        {
            attachments::seed_attachment(secondary, path, &att.name, image.clone());
        }
    }
}

/// Address a forwardable RPC at the chat's host device (`None` = local).
fn insert_target_device(params: &mut serde_json::Value, host: Option<&str>) {
    if let (Some(host), Some(object)) = (host, params.as_object_mut()) {
        object.insert(
            "targetDeviceId".into(),
            serde_json::Value::String(host.to_string()),
        );
    }
}

/// Snapshot each referenced issue through the host device's `gh`, bounded per
/// lookup; any failure fails the send before anything is created or queued.
async fn fetch_issue_snapshots(
    engine: &EngineHandle,
    executor: &BackgroundExecutor,
    host: Option<&str>,
    issues: &[IssueRef],
) -> Result<Vec<cypher_proto::GithubIssueSnapshot>, String> {
    let mut issue_snapshots: Vec<cypher_proto::GithubIssueSnapshot> =
        Vec::with_capacity(issues.len());
    for issue in issues {
        let reference = format!(
            "{} {}#{}",
            github_kind_noun(issue.pull),
            issue.repo,
            issue.number
        );
        let mut params = serde_json::json!({
            "repo": issue.repo,
            "number": issue.number,
        });
        insert_target_device(&mut params, host);
        let call = engine.client().call(methods::GET_GITHUB_ISSUE, params);
        let deadline = executor.timer(ISSUE_LOAD_TIMEOUT);
        futures::pin_mut!(call);
        futures::pin_mut!(deadline);
        let value = match futures::future::select(call, deadline).await {
            futures::future::Either::Left((Ok(value), _)) => value,
            futures::future::Either::Left((Err(err), _)) => {
                return Err(format!("Couldn't load GitHub {reference}: {err}"));
            }
            futures::future::Either::Right(_) => {
                return Err(format!("Loading GitHub {reference} timed out."));
            }
        };
        let mut snapshot: cypher_proto::GithubIssueSnapshot = serde_json::from_value(value)
            .map_err(|_| format!("The device returned an unreadable snapshot of {reference}."))?;
        // Older engines don't say which kind the number is.
        if issue.pull {
            snapshot.kind = cypher_proto::GithubIssueKind::PullRequest;
        }
        issue_snapshots.push(snapshot);
    }
    Ok(issue_snapshots)
}

/// Have the host mint this chat's scratch folder; returns its path.
async fn create_scratch_dir(
    engine: &EngineHandle,
    executor: &BackgroundExecutor,
    host: Option<&str>,
    chat_id: &str,
) -> Result<String, String> {
    let mut params = serde_json::json!({ "chatId": chat_id });
    insert_target_device(&mut params, host);
    let deadline = executor.timer(std::time::Duration::from_secs(20));
    let call = engine.client().call(methods::CREATE_SCRATCH_DIR, params);
    futures::pin_mut!(call);
    futures::pin_mut!(deadline);
    match futures::future::select(call, deadline).await {
        futures::future::Either::Left((Ok(value), _)) => value["path"]
            .as_str()
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .ok_or_else(|| "The device returned no scratch folder.".to_string()),
        futures::future::Either::Left((Err(err), _)) => {
            Err(format!("Could not create the scratch folder: {err}"))
        }
        futures::future::Either::Right(_) => Err("Creating the scratch folder timed out.".into()),
    }
}

/// Apply a new chat's checkout plan to its working directory; returns the
/// branch the footer names and the worktree the host should create.
fn plan_checkout(
    plan: &crate::pickers::CheckoutPlan,
    space_path: Option<&str>,
    worktree_hint: Option<String>,
    cwd: &mut String,
    worktree_cwd: &mut Option<String>,
) -> (Option<String>, Option<cypher_proto::WorktreeSpec>) {
    match plan {
        crate::pickers::CheckoutPlan::CurrentCheckout { branch } => (branch.clone(), None),
        crate::pickers::CheckoutPlan::ReuseWorktree { path, branch } => {
            *cwd = path.clone();
            *worktree_cwd = Some(path.clone());
            (branch.clone(), None)
        }
        crate::pickers::CheckoutPlan::NewWorktree { base } => {
            // Footer shows the base until the host stamps the actual
            // cypher/<name> branch post-creation. cwd stays the repo folder
            // — the compatible initial cwd for an old host that doesn't know
            // the spec (it degrades to the main checkout instead of failing
            // the run).
            let worktree = match (space_path, base) {
                (Some(repo_path), Some(base)) => Some(cypher_proto::WorktreeSpec {
                    repo_path: repo_path.to_string(),
                    base_ref: base.clone(),
                    name_hint: worktree_hint,
                }),
                _ => None,
            };
            (base.clone(), worktree)
        }
    }
}

/// The `createChat` mutation for a new chat: the engine resolves device + cwd
/// from the PROJECT row when one is picked; project-less chats name the host
/// device outright.
fn create_chat_mutation(
    chat_id: &str,
    space_id: Option<&str>,
    device_id: &str,
    worktree_cwd: Option<&str>,
    branch: Option<&str>,
    resolved: &crate::pickers::ResolvedRunConfig,
    encrypted: Option<bool>,
) -> serde_json::Value {
    let mut mutate = serde_json::json!({
        "op": "createChat",
        "chatId": chat_id,
    });
    if let Some(object) = mutate.as_object_mut() {
        if let Some(encrypted) = encrypted {
            object.insert("encrypted".into(), serde_json::Value::Bool(encrypted));
        }
        match space_id {
            Some(space_id) => {
                object.insert(
                    "spaceId".into(),
                    serde_json::Value::String(space_id.to_string()),
                );
            }
            None => {
                object.insert(
                    "deviceId".into(),
                    serde_json::Value::String(device_id.to_string()),
                );
            }
        }
        if let Some(worktree_cwd) = worktree_cwd {
            object.insert(
                "cwd".into(),
                serde_json::Value::String(worktree_cwd.to_string()),
            );
        }
        if let Some(branch) = branch {
            object.insert(
                "branch".into(),
                serde_json::Value::String(branch.to_string()),
            );
        }
        if let Some(config) = resolved.chat_config()
            && let Ok(config) = serde_json::to_value(&config)
        {
            object.insert("config".into(), config);
        }
    }
    mutate
}

/// Load each referenced session's transcript (bounded) as untrusted
/// reference context; a missing, unreachable, malformed or timed-out
/// reference fails the send rather than being silently omitted.
async fn load_session_contexts(
    engine: &EngineHandle,
    executor: &BackgroundExecutor,
    local_device_id: Option<&str>,
    chat_ids: &[String],
    chats: &[Chat],
    offline_hosts: &HashSet<String>,
) -> Result<Vec<SessionReference>, String> {
    let mut contexts = Vec::with_capacity(chat_ids.len());
    for chat_id in chat_ids {
        let Some(chat) = chats.iter().find(|c| &c.id == chat_id) else {
            return Err(
                "A referenced session no longer exists — remove the @session reference and try again."
                    .to_string(),
            );
        };
        let entries = read_session_reset(
            engine,
            executor,
            local_device_id,
            chat_id,
            &chat.device_id,
            !offline_hosts.contains(&chat.device_id),
        )
        .await?;
        // Strip attachment refs BEFORE the safe visible-content
        // policy so absolute attachment paths never leak.
        let stripped: Vec<SessionMessageEntry> =
            entries.iter().map(strip_attachment_trailer).collect();
        let context =
            cypher_engine::bounded_transcript_context(&stripped, None).unwrap_or_default();
        contexts.push(SessionReference {
            title: session_display_title(chat),
            context,
        });
    }
    Ok(contexts)
}

/// A main-surface Run of the send's message with its resolved model config.
fn run_command(
    job: &SendJob,
    prompt: String,
    cwd: String,
    attachments: Vec<String>,
    pending_attachments: Vec<cypher_proto::PendingAttachment>,
    worktree: Option<cypher_proto::WorktreeSpec>,
    agent_prompt: Option<String>,
) -> SessionCommandPayload {
    let resolved = &job.target.resolved;
    let message_id = &job.taken.message_id;
    SessionCommandPayload::Run {
        request: RunRequest {
            prompt,
            harness: resolved.harness,
            model: resolved.model.clone(),
            reasoning: resolved.reasoning,
            model_options: resolved.model_options.clone(),
            cwd,
            // The engine runs an existing chat with its row's level; this
            // carries a new chat's draft pick.
            sandbox: resolved.sandbox_level(),
            auto_approve: false,
            resume: None,
            attachments,
            pending_attachments,
            worktree,
        },
        message_id: message_id.to_string(),
        agent_prompt,
    }
}

/// Queue a durable command on `chat_id`.
async fn queue_command(
    engine: &EngineHandle,
    chat_id: &str,
    command: &SessionCommandPayload,
) -> Result<(), String> {
    let command = serde_json::to_value(command).map_err(|e| format!("Send failed: {e}"))?;
    let params = serde_json::json!({
        "chatId": chat_id,
        "command": command
    });
    engine
        .client()
        .call(methods::QUEUE_COMMAND, params)
        .await
        .map_err(|e| format!("Send failed: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn create_chat_says_encrypted_only_when_the_canvas_did() {
        let resolved = crate::pickers::ResolvedRunConfig {
            harness: None,
            model: None,
            reasoning: None,
            model_options: Default::default(),
            sandbox: None,
            computer_use: None,
        };
        let mutate = |encrypted| {
            create_chat_mutation("c1", Some("s1"), "mac", None, None, &resolved, encrypted)
        };
        assert_eq!(mutate(Some(true))["encrypted"], true);
        assert_eq!(mutate(Some(false))["encrypted"], false);
        // Nothing to say: the engine's own rule (inherited, or the default).
        assert!(mutate(None).get("encrypted").is_none());
        assert_eq!(mutate(None)["op"], "createChat");

        let with_cu = crate::pickers::ResolvedRunConfig {
            harness: Some(cypher_proto::HarnessId::Pi),
            model: Some("claude-bridge/claude-opus-5-5".into()),
            reasoning: Some(cypher_proto::ReasoningLevel::High),
            model_options: Default::default(),
            sandbox: None,
            computer_use: Some(cypher_proto::ChatComputerUseConfig::dedicated(
                Some(cypher_proto::HarnessId::Pi),
                "openai-codex/gpt-6.1-terra",
                Some(cypher_proto::ReasoningLevel::Low),
            )),
        };
        let cu_mutate = create_chat_mutation("c2", Some("s1"), "mac", None, None, &with_cu, None);
        assert_eq!(
            cu_mutate["config"]["computerUse"]["model"],
            "openai-codex/gpt-6.1-terra"
        );
        assert_eq!(cu_mutate["config"]["computerUse"]["reasoning"], "low");
    }
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use cypher_rpc::{RpcError, RpcReply, RpcService};

    /// A host that records every call; chunks wait until `open`, then fail
    /// when `fail` is set.
    #[derive(Default)]
    struct UploadHost {
        calls: Mutex<Vec<(String, serde_json::Value)>>,
        open: tokio::sync::Notify,
        opened: AtomicBool,
        fail: AtomicBool,
    }

    impl UploadHost {
        fn release(&self) {
            self.opened.store(true, Ordering::SeqCst);
            self.open.notify_waiters();
        }
        fn called(&self, method: &str) -> Vec<serde_json::Value> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(m, _)| m == method)
                .map(|(_, params)| params.clone())
                .collect()
        }
    }

    #[async_trait::async_trait]
    impl RpcService for UploadHost {
        async fn handle(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            self.calls
                .lock()
                .unwrap()
                .push((method.to_string(), params.clone()));
            match method {
                methods::UPLOAD_CHUNK => {
                    while !self.opened.load(Ordering::SeqCst) {
                        let opened = self.open.notified();
                        if self.opened.load(Ordering::SeqCst) {
                            break;
                        }
                        opened.await;
                    }
                    if self.fail.load(Ordering::SeqCst) {
                        return Err(RpcError::Failed("link dropped".into()));
                    }
                    RpcReply::ok()
                }
                methods::UPLOAD_COMMIT => {
                    RpcReply::value(&serde_json::json!({ "path": "/uploads/up-1-a.png" }))
                }
                methods::FAIL_UPLOADS => RpcReply::ok(),
                other => Err(RpcError::UnknownMethod(other.into())),
            }
        }
    }

    fn fixture(rt: &tokio::runtime::Runtime) -> (Arc<UploadHost>, QueuedUpload) {
        let host = Arc::new(UploadHost::default());
        let engine = {
            let _guard = rt.enter();
            EngineHandle::for_service(host.clone())
        };
        let upload = QueuedUpload {
            engine,
            host_device_id: None,
            staged: vec![StagedAttachment {
                id: "s1".into(),
                name: "a.png".into(),
                content: attachments::StagedContent::File(Arc::new(vec![1, 2, 3])),
            }],
            pending: vec![cypher_proto::PendingAttachment {
                upload_id: "up-1".into(),
                file_name: "a.png".into(),
            }],
            chat_id: "chat-1".into(),
            message_id: "msg-1".into(),
            progress: Arc::default(),
        };
        (host, upload)
    }

    fn pump_until(cx: &gpui::TestAppContext, what: &str, done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            cx.run_until_parked();
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The send task dies mid-upload (its composer went with a closed tile
    /// or a workspace switch): the upload still commits, so the host can
    /// release the queued Run. It used to be cancelled with nothing said,
    /// leaving the chat's queue stuck.
    #[gpui::test]
    fn the_upload_outlives_the_send_task(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (host, upload) = fixture(&rt);
        let async_cx = cx.to_async();
        let send_task = cx
            .foreground_executor()
            .spawn(async move { upload.spawn(&async_cx).await });
        pump_until(cx, "the first chunk is in flight", || {
            !host.called(methods::UPLOAD_CHUNK).is_empty()
        });
        drop(send_task);
        host.release();
        pump_until(cx, "the upload commits", || {
            !host.called(methods::UPLOAD_COMMIT).is_empty()
        });
        let commit = &host.called(methods::UPLOAD_COMMIT)[0];
        assert_eq!(commit["uploadId"], "up-1");
        assert_eq!(commit["chatId"], "chat-1");
        assert!(host.called(methods::FAIL_UPLOADS).is_empty());
    }

    /// A failed upload is reported, so the host rejects the Run at once;
    /// the composer still waiting takes the draft back, so the message's
    /// attempts are dismissed with it.
    #[gpui::test]
    fn a_failed_upload_is_reported_and_the_draft_comes_back(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (host, upload) = fixture(&rt);
        host.fail.store(true, Ordering::SeqCst);
        host.release();
        let outcome: Arc<Mutex<Option<UploadOutcome>>> = Arc::default();
        let async_cx = cx.to_async();
        let seen = outcome.clone();
        cx.foreground_executor()
            .spawn(async move {
                let result = upload.spawn(&async_cx).await.ok();
                *seen.lock().unwrap() = result;
            })
            .detach();
        pump_until(cx, "the outcome arrives", || {
            outcome.lock().unwrap().is_some()
        });
        assert!(matches!(
            outcome.lock().unwrap().take(),
            Some(UploadOutcome::Failed { released: true })
        ));
        assert!(host.called(methods::UPLOAD_COMMIT).is_empty());
        let report = &host.called(methods::FAIL_UPLOADS)[0];
        assert_eq!(report["chatId"], "chat-1");
        assert_eq!(report["uploadIds"], serde_json::json!(["up-1"]));
        assert_eq!(report["dismissMessageId"], "msg-1");
    }

    /// With no composer left to take the draft back, the failure is still
    /// reported, but the message is not dismissed: its failed row is what
    /// tells the user it wasn't sent.
    #[gpui::test]
    fn a_failure_after_the_composer_went_keeps_the_failed_row(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (host, upload) = fixture(&rt);
        host.fail.store(true, Ordering::SeqCst);
        drop(upload.spawn(&cx.to_async()));
        host.release();
        pump_until(cx, "the failure is reported", || {
            !host.called(methods::FAIL_UPLOADS).is_empty()
        });
        let report = &host.called(methods::FAIL_UPLOADS)[0];
        assert_eq!(report["uploadIds"], serde_json::json!(["up-1"]));
        assert!(report.get("dismissMessageId").is_none());
    }

    // ---- the button follows a live run (docs/design/commands.md §18.1) ----

    /// A host that takes every queued command and records it.
    #[derive(Default)]
    struct QueueHost {
        commands: Mutex<Vec<serde_json::Value>>,
    }

    #[async_trait::async_trait]
    impl RpcService for QueueHost {
        async fn handle(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            match method {
                methods::QUEUE_COMMAND => {
                    self.commands
                        .lock()
                        .unwrap()
                        .push(params["command"].clone());
                    RpcReply::value(&serde_json::json!({ "commandId": "cmd-1" }))
                }
                other => Err(RpcError::UnknownMethod(other.into())),
            }
        }
    }

    /// A chat's composer over `row` (the chat's session row), its engine
    /// answering from a [`QueueHost`].
    fn composer_over(
        row: cypher_proto::Session,
        rt: &tokio::runtime::Runtime,
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<Composer>, Arc<QueueHost>) {
        let host = Arc::new(QueueHost::default());
        let engine = {
            let _guard = rt.enter();
            EngineHandle::for_service(host.clone())
        };
        cx.update(|cx| {
            cx.set_global(crate::kit::theme::Theme::for_appearance(
                crate::kit::theme::Appearance::Dark,
            ))
        });
        let state = cx.new(|_| {
            let mut state = AppState::new();
            state.set_engine_for_test(engine);
            state.local_device_id = Some("dev".into());
            state.apply_chats(vec![cypher_proto::Chat {
                id: "c1".into(),
                cwd: Some("/work".into()),
                ..crate::test_fixtures::chat()
            }]);
            state.apply_sessions(vec![row]);
            state.selected_chat = Some("c1".into());
            state
        });
        let composer = cx.new(|cx| Composer::new(state, cx));
        (composer, host)
    }

    fn row(
        status: cypher_proto::SessionStatus,
        asking: Option<cypher_proto::SessionAsk>,
    ) -> cypher_proto::Session {
        cypher_proto::Session {
            chat_id: "c1".into(),
            status,
            updated_at: chrono::Utc::now(),
            asking,
            ..crate::test_fixtures::session()
        }
    }

    /// What a blocked goal puts on its row (`SessionAsk::for_goal`).
    fn goal_ask() -> cypher_proto::SessionAsk {
        cypher_proto::SessionAsk {
            request_id: format!("{}g1", cypher_proto::GOAL_ASK_PREFIX),
            asked_at: 1,
            permission: None,
            tone: None,
            asked_by: None,
            from_chat_id: None,
            goal: Some(cypher_proto::GoalAsk {
                goal_id: "g1".into(),
                objective: "Import the CSVs".into(),
                reason: Some("Needs an API key".into()),
            }),
        }
    }

    /// An `ask_user` question open mid-run.
    fn question_ask() -> cypher_proto::SessionAsk {
        cypher_proto::SessionAsk {
            request_id: "q1".into(),
            asked_at: 1,
            permission: None,
            tone: None,
            asked_by: None,
            from_chat_id: None,
            goal: None,
        }
    }

    fn type_text(composer: &Entity<Composer>, text: &str, cx: &mut gpui::TestAppContext) {
        composer.update(cx, |composer, cx| {
            composer
                .input
                .update(cx, |input, cx| input.set_text(text, cx))
        });
    }

    fn mode(composer: &Entity<Composer>, cx: &mut gpui::TestAppContext) -> SendButtonMode {
        composer.read_with(cx, |composer, cx| composer.button_mode(cx))
    }

    fn submit(
        composer: &Entity<Composer>,
        host: &QueueHost,
        cx: &mut gpui::TestAppContext,
    ) -> serde_json::Value {
        composer.update(cx, |composer, cx| composer.on_submit(cx));
        pump_until(cx, "the command is queued", || {
            !host.commands.lock().unwrap().is_empty()
        });
        host.commands.lock().unwrap()[0].clone()
    }

    /// A session whose goal is blocked after its run ended waits on the
    /// owner (its dot reads awaiting input) but runs nothing: the button is
    /// Send, not Stop; an empty submit does nothing (no interrupt); a typed
    /// answer goes out as an ordinary Run, as on any idle chat.
    #[gpui::test]
    fn an_idle_session_with_a_blocked_goal_sends_rather_than_stops(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (composer, host) = composer_over(
            row(cypher_proto::SessionStatus::Idle, Some(goal_ask())),
            &rt,
            cx,
        );
        composer.read_with(cx, |composer, cx| {
            assert_eq!(
                composer
                    .state
                    .read(cx)
                    .indicator_for("c1", chrono::Utc::now()),
                crate::state::Indicator::AwaitingInput,
                "the dot still says it waits on the owner"
            )
        });
        assert_eq!(mode(&composer, cx), SendButtonMode::Send);
        composer.update(cx, |composer, cx| composer.on_submit(cx));
        cx.run_until_parked();
        assert!(
            host.commands.lock().unwrap().is_empty(),
            "an empty submit neither stops nor sends"
        );

        type_text(&composer, "The key is in .env", cx);
        assert_eq!(mode(&composer, cx), SendButtonMode::Send);
        let command = submit(&composer, &host, cx);
        assert_eq!(command["kind"], "run", "{command}");
        assert_eq!(command["request"]["prompt"], "The key is in .env");
        composer.read_with(cx, |composer, cx| {
            assert!(composer.state.read(cx).steer_message_ids().is_empty());
        });
    }

    /// A working run shows Stop, and typed text steers it.
    #[gpui::test]
    fn a_live_run_still_shows_stop(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (composer, host) =
            composer_over(row(cypher_proto::SessionStatus::Working, None), &rt, cx);
        assert_eq!(mode(&composer, cx), SendButtonMode::Stop);
        type_text(&composer, "also the tests", cx);
        assert_eq!(mode(&composer, cx), SendButtonMode::Steer);
        let command = submit(&composer, &host, cx);
        assert_eq!(command["kind"], "steer", "{command}");
    }

    /// A live run waiting on its own question (a real `ask_user` mid-run)
    /// is still a live run: Stop, and Steer with text. So is a run whose
    /// goal is blocked while its turn is still winding down. Only once the
    /// row goes stale (the run died under the question) is there nothing
    /// to stop.
    #[gpui::test]
    fn a_live_run_waiting_on_a_question_still_shows_stop(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (composer, host) = composer_over(
            row(
                cypher_proto::SessionStatus::AwaitingInput,
                Some(question_ask()),
            ),
            &rt,
            cx,
        );
        assert_eq!(mode(&composer, cx), SendButtonMode::Stop);
        composer.update(cx, |composer, cx| composer.on_submit(cx));
        pump_until(cx, "the Stop is queued", || {
            !host.commands.lock().unwrap().is_empty()
        });
        assert_eq!(host.commands.lock().unwrap()[0]["kind"], "interrupt");

        let (composer, _) = composer_over(
            row(cypher_proto::SessionStatus::Working, Some(goal_ask())),
            &rt,
            cx,
        );
        assert_eq!(mode(&composer, cx), SendButtonMode::Stop);
        type_text(&composer, "go on", cx);
        assert_eq!(mode(&composer, cx), SendButtonMode::Steer);

        let mut stale = row(
            cypher_proto::SessionStatus::AwaitingInput,
            Some(question_ask()),
        );
        stale.updated_at = chrono::Utc::now() - chrono::TimeDelta::minutes(5);
        let (composer, _) = composer_over(stale, &rt, cx);
        assert_eq!(mode(&composer, cx), SendButtonMode::Send);
    }

    /// Round 5 item 3: the steers a run refused before its first turn handed
    /// back (its session notice's `draft`) go into the composer once: an
    /// empty composer takes them; another notice later is added after what
    /// the owner typed; the same notice seen again adds nothing.
    #[gpui::test]
    fn returned_steers_go_back_into_the_composer_once(cx: &mut gpui::TestAppContext) {
        cx.background_executor.allow_parking();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let returned = |at: chrono::DateTime<chrono::Utc>| {
            let mut errored = row(cypher_proto::SessionStatus::Errored, None);
            errored.notice = cypher_proto::returned_steers_notice(
                &["second".to_string(), "third".to_string()],
                at,
            );
            errored
        };
        let first = chrono::Utc::now();
        let (composer, _) = composer_over(returned(first), &rt, cx);
        let text = |composer: &Entity<Composer>, cx: &mut gpui::TestAppContext| {
            composer.read_with(cx, |composer, cx| {
                composer.input.read(cx).text().to_string()
            })
        };
        assert_eq!(text(&composer, cx), "second\n\nthird");
        // The same notice again (any row update): not added twice.
        composer.update(cx, |composer, cx| {
            composer
                .state
                .update(cx, |state, _| state.apply_sessions(vec![returned(first)]));
            composer.on_state_changed(cx);
        });
        assert_eq!(text(&composer, cx), "second\n\nthird");
        // The owner rewrites it; a later refusal returns its steers after the typing.
        type_text(&composer, "my new plan", cx);
        let later = first + chrono::TimeDelta::seconds(5);
        composer.update(cx, |composer, cx| {
            composer
                .state
                .update(cx, |state, _| state.apply_sessions(vec![returned(later)]));
            composer.on_state_changed(cx);
        });
        assert_eq!(text(&composer, cx), "my new plan\n\nsecond\n\nthird");
        // An expired notice (a row read long after) puts nothing back.
        let (stale, _) = composer_over(returned(first - chrono::TimeDelta::minutes(5)), &rt, cx);
        assert_eq!(text(&stale, cx), "");
    }
}
