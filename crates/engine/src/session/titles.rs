//! Chat auto-titling — after the first user+assistant exchange completes on an
//! untitled chat, name it with the harness's cheapest model (ported from zeron).
//!
//! Flow (fire-and-forget from the run task; every failure is a silent skip with
//! tracing — a title must never fail or delay a run):
//! 1. skip when the chat already has a title (or has no workspace row);
//! 2. use this device's selected Pi title model; otherwise pick the run
//!    harness's cheapest model (small-tier name heuristic, else the last);
//! 3. ask the background model service for a title (one long-lived process
//!    for every helper completion, [`crate::session::helper_model`]) — or,
//!    for a model it does not serve, run a one-shot titling prompt through
//!    the [`Harness`] trait (read-only sandbox, minimal reasoning,
//!    auto-approve) — retrying on cypher's short backoff ladder; fall back to
//!    the prompt's first words when every attempt produces nothing;
//! 4. write the title only if the chat is still unnamed, check and write in
//!    one registry mutation (`rename_chat_if_untitled`): a user rename at any
//!    point before the write wins;
//! 5. when that write landed and the chat sits in a cypher worktree
//!    (`cypher/<name>` branch), rename the branch from the title and update
//!    the chat's branch row.
//!
//! One generation per chat at a time: the dispatch-time and Done-time
//! triggers both call [`TitleGenerator::maybe_generate`]; while one runs the
//! other is a no-op (the Done-time call only matters as the retry of a
//! generation that already failed).

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::StreamExt;

use cypher_harness::{CancellationToken, RunControls, SteerMessage};
use cypher_proto::{
    AgentEvent, DoneStatus, HarnessId, ReasoningLevel, RunRequest, UserInputAnswer,
    UserInputQuestion,
};

use crate::EngineError;
use crate::git::repos::Repos;
use crate::host::workspace_host::WorkspaceHost;
use crate::registry::HarnessRegistry;

/// Throwaway title runs are cheap but still cross a process boundary — retry a
/// couple of times with a short backoff before falling back (zeron's ladder).
const RETRY_DELAYS_MS: &[u64] = &[250, 1_000];
/// One attempt, a start of the model service or a one-shot run included.
const ATTEMPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

struct Inner {
    workspace: WorkspaceHost,
    registry: Arc<HarnessRegistry>,
    repos: Repos,
    settings: Option<crate::session::title_settings::TitleSettingsStore>,
    /// Chats a generation is running for. A chat is titled at send time and
    /// again when its first turn completes untitled; a turn that ends before
    /// the first title lands must not start a second helper run for it (on
    /// an Antigravity chat with no title model, a whole second agy session).
    in_flight: std::sync::Mutex<HashSet<String>>,
    /// `maybe_generate` calls that have finished (ran, or were skipped):
    /// the barrier tests wait on instead of sleeping.
    settled: AtomicU64,
    /// Test seam: awaited after the re-check, right before the title is
    /// written, so a test can land a user rename in that window.
    #[cfg(test)]
    before_title_write: std::sync::Mutex<Option<TitleWriteHook>>,
}

/// Holds a chat in [`Inner::in_flight`] until its generation ends (also when
/// the generation task panics).
struct InFlightTitle {
    inner: Arc<Inner>,
    chat_id: String,
}

impl Drop for InFlightTitle {
    fn drop(&mut self) {
        self.inner
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.chat_id);
    }
}

#[cfg(test)]
type TitleWriteHook = Arc<dyn Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

#[derive(Clone)]
pub struct TitleGenerator {
    inner: Arc<Inner>,
}

impl TitleGenerator {
    pub fn new(workspace: WorkspaceHost, registry: Arc<HarnessRegistry>, repos: Repos) -> Self {
        Self {
            inner: Arc::new(Inner {
                workspace,
                registry,
                repos,
                settings: None,
                in_flight: std::sync::Mutex::new(HashSet::new()),
                settled: AtomicU64::new(0),
                #[cfg(test)]
                before_title_write: std::sync::Mutex::new(None),
            }),
        }
    }

    pub fn with_settings(
        mut self,
        settings: crate::session::title_settings::TitleSettingsStore,
    ) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("configure before sharing")
            .settings = Some(settings);
        self
    }

    /// This device's title settings store (Settings → Agents → Automatic
    /// titles), which progress readings share so a failed manual choice can
    /// switch back to Automatic from either path.
    pub(crate) fn settings_store(
        &self,
    ) -> Option<crate::session::title_settings::TitleSettingsStore> {
        self.inner.settings.clone()
    }

    /// Fire-and-forget: title `chat_id` if it's still untitled. Called by the run
    /// task after a completed exchange; runs detached so it never delays anything.
    /// A chat whose generation is still running is left to it (the later call is
    /// the retry for a generation that failed, not a second one); returns
    /// false then.
    pub fn maybe_generate(
        &self,
        chat_id: &str,
        harness: HarnessId,
        model: Option<&str>,
        prompt: &str,
        cwd: &str,
    ) -> bool {
        self.maybe_generate_for_message(chat_id, harness, model, prompt, cwd, None)
    }

    /// [`Self::maybe_generate`] carrying the triggering user message id so
    /// workspace topics skip synthetic notice/agent turns and only auto-title
    /// from the owner's own messages.
    pub fn maybe_generate_for_message(
        &self,
        chat_id: &str,
        harness: HarnessId,
        model: Option<&str>,
        prompt: &str,
        cwd: &str,
        message_id: Option<&str>,
    ) -> bool {
        let started = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(chat_id.to_owned());
        if !started {
            tracing::debug!(chat = %chat_id, "chat auto-titling already running");
            self.inner.settled.fetch_add(1, Ordering::SeqCst);
            return false;
        }
        let held = InFlightTitle {
            inner: self.inner.clone(),
            chat_id: chat_id.to_owned(),
        };
        let this = self.clone();
        let model = model.map(str::to_owned);
        let chat_id = chat_id.to_string();
        let prompt = prompt.to_string();
        let cwd = cwd.to_string();
        let message_id = message_id.map(str::to_owned);
        tokio::spawn(async move {
            let _held = held;
            if let Err(err) = this
                .generate(
                    &chat_id,
                    harness,
                    model.as_deref(),
                    &prompt,
                    &cwd,
                    message_id.as_deref(),
                )
                .await
            {
                tracing::debug!(chat = %chat_id, error = %err, "chat auto-titling skipped");
            }
            drop(_held);
            this.inner.settled.fetch_add(1, Ordering::SeqCst);
        });
        true
    }

    /// How many `maybe_generate` calls have finished, including the ones
    /// skipped because a generation was already running. Tests wait for this
    /// to pass a count instead of sleeping.
    pub fn settled_calls(&self) -> u64 {
        self.inner.settled.load(Ordering::SeqCst)
    }

    /// Whether a prompt + message id on a workspace topic is a real owner
    /// message (not a synthetic notice turn, peer answer, brief, or slash
    /// command).
    fn is_owner_topic_prompt(message_id: Option<&str>, prompt: &str) -> bool {
        if let Some(id) = message_id
            && (id.starts_with(cypher_proto::BOT_EVENT_PREFIX)
                || id.starts_with("bot-answer-")
                || id.starts_with("peer-")
                || id.ends_with("-brief"))
        {
            return false;
        }
        let trimmed = prompt.trim();
        !trimmed.is_empty() && !trimmed.starts_with('/')
    }

    fn topic_needs_title(&self, chat_id: &str) -> bool {
        self.inner
            .workspace
            .record::<cypher_proto::BotSegment>(cypher_proto::KIND_BOT_SEGMENTS, chat_id)
            .is_some_and(|seg| {
                !seg.is_range() && seg.title.as_deref().is_none_or(|t| t.trim().is_empty())
            })
    }

    async fn generate(
        &self,
        chat_id: &str,
        harness_id: HarnessId,
        chat_model: Option<&str>,
        prompt: &str,
        cwd: &str,
        message_id: Option<&str>,
    ) -> Result<(), EngineError> {
        let chat = self
            .inner
            .workspace
            .chat(chat_id)?
            .ok_or_else(|| EngineError::Other("chat has no workspace row".into()))?;
        let is_topic = chat.bot.as_ref().is_some_and(|m| m.is_owner_chat());
        let is_peer = chat
            .bot
            .as_ref()
            .is_some_and(|m| m.origin == cypher_proto::BotOrigin::Peer);
        if is_topic {
            if !Self::is_owner_topic_prompt(message_id, prompt) || !self.topic_needs_title(chat_id)
            {
                return Ok(());
            }
        } else if chat.title.as_deref().is_some_and(|t| !t.trim().is_empty()) {
            return Ok(()); // already named
        }

        let generated = self
            .run_title_model(harness_id, chat_model, prompt, cwd, !is_peer)
            .await;
        // Fallback so a chat is always named even if the model run produced nothing.
        let fallback: String = prompt
            .split_whitespace()
            .take(7)
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(48)
            .collect();
        let title = generated.unwrap_or(fallback);
        if title.is_empty() {
            return Ok(());
        }

        // Re-read after the model call: a user (or close pass) may have named
        // the chat/topic or checked out another branch while the throwaway
        // generation was live.
        let latest = self.inner.workspace.chat(chat_id)?.unwrap_or(chat);
        if is_topic {
            if !self.topic_needs_title(chat_id) {
                return Ok(());
            }
        } else if latest
            .title
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
        {
            return Ok(());
        }
        #[cfg(test)]
        {
            let hook = self.inner.before_title_write.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook().await;
            }
        }

        if is_topic {
            // Checked and written (`BotSegment.title` + `Chat.title`) under
            // one registry lock: a title that landed meanwhile wins.
            if !self
                .inner
                .workspace
                .rename_topic_if_untitled(chat_id, &title)?
            {
                return Ok(());
            }
            tracing::info!(chat = %chat_id, title = %title, "workspace topic auto-titled");
            return Ok(());
        }

        // The write itself re-checks under the registry lock: a name set
        // since the check above (the user's, another device's) is kept.
        if !self
            .inner
            .workspace
            .rename_chat_if_untitled(chat_id, &title)?
        {
            return Ok(());
        }
        tracing::info!(chat = %chat_id, title = %title, "chat auto-titled");

        // Rename the worktree branch when the chat still sits on its original
        // cypher/<name> branch (guards live inside rename_worktree_branch).
        // Only after this titler's name won, so the branch follows the title
        // the chat actually has.
        if let (Some(chat_cwd), Some(branch)) = (&latest.cwd, &latest.branch)
            && branch.starts_with("cypher/")
        {
            match self
                .inner
                .repos
                .rename_worktree_branch(
                    std::path::Path::new(&crate::git::repos::expand_home(chat_cwd)),
                    branch,
                    &title,
                )
                .await
            {
                Ok(renamed) if &renamed != branch => {
                    if let Err(err) = self.inner.workspace.set_chat_branch(chat_id, &renamed) {
                        tracing::warn!(chat = %chat_id, error = %err, "chat branch update failed");
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(chat = %chat_id, error = %err, "automatic worktree branch rename failed");
                }
            }
        }
        Ok(())
    }

    /// One-shot titling run: collect TextDeltas until Done; retries on failure.
    /// The model is the helper rule's ([`crate::session::helper_model::pick`]):
    /// the title model when set, else the chat's provider's small model, else
    /// the chat's own model. If an explicitly configured title model fails, the
    /// preference switches back to Automatic (`None`) and this call falls back
    /// to the Automatic pick immediately.
    async fn run_title_model(
        &self,
        harness_id: HarnessId,
        chat_model: Option<&str>,
        prompt: &str,
        cwd: &str,
        allow_antigravity: bool,
    ) -> Option<String> {
        let configured = match &self.inner.settings {
            Some(store) => match store.load() {
                Ok(settings) => settings.model.filter(|m| !m.trim().is_empty()),
                Err(error) => {
                    tracing::warn!(%error, "title preferences unavailable; using text fallback");
                    return None;
                }
            },
            None => None,
        }
        // Peer `ask_bot` runs must never spend the owner's Antigravity
        // entitlement (Antigravity Additional Terms cl. 6): ignore a
        // configured Antigravity title model for peer chats without altering
        // the owner's device setting.
        .filter(|m| allow_antigravity || !crate::session::helper_model::is_antigravity_model(m));
        let title_prompt = format!(
            "Reply with ONLY a concise 3-5 word title in Title Case (no quotes, no punctuation) \
             for a coding session that begins with this request:\n\n{prompt}"
        );
        let mut failed_configured: Option<(HarnessId, String)> = None;
        if let Some(configured_model) = configured {
            match crate::session::helper_model::try_configured(
                &self.inner.registry,
                &configured_model,
                &title_prompt,
                cwd,
                Some(ReasoningLevel::Minimal),
                ATTEMPT_TIMEOUT,
                |raw| {
                    let candidate = clean_title(raw);
                    (!candidate.is_empty()).then_some(candidate)
                },
            )
            .await
            {
                Ok(title) => return Some(title),
                Err(reason) => {
                    if let Some(store) = self.inner.settings.as_ref() {
                        store.fallback_to_auto(&configured_model, &reason);
                    }
                    failed_configured = Some(crate::session::helper_model::route_title_model(
                        &configured_model,
                    ));
                }
            }
        }

        let (auto_harness, picked) = crate::session::helper_model::pick_for(
            &self.inner.registry,
            harness_id,
            chat_model,
            None,
        )
        .await;
        // If Automatic resolves to the exact same (harness, model) that just
        // failed above, skip straight to the chat's own model (if different).
        let same_as_failed = failed_configured
            .as_ref()
            .is_some_and(|(h, m)| *h == auto_harness && picked.as_deref() == Some(m.as_str()));
        let start_attempt = if same_as_failed {
            if chat_model == picked.as_deref() {
                return None;
            }
            RETRY_DELAYS_MS.len()
        } else {
            0
        };
        for attempt in start_attempt..=RETRY_DELAYS_MS.len() {
            let model = title_model_for_attempt(picked.as_deref(), chat_model, attempt);
            let answer = crate::session::helper_model::complete(
                &self.inner.registry,
                auto_harness,
                model.as_deref(),
                title_prompt.clone(),
                cwd,
                Some(ReasoningLevel::Minimal),
                ATTEMPT_TIMEOUT,
            )
            .await;
            match answer {
                Ok(raw) => {
                    let candidate = clean_title(&raw);
                    if !candidate.is_empty() {
                        return Some(candidate);
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        attempt = attempt + 1,
                        model = model.as_deref().unwrap_or("default"),
                        error = %err,
                        "automatic chat title generation attempt failed"
                    );
                }
            }
            if let Some(delay) = RETRY_DELAYS_MS.get(attempt) {
                tokio::time::sleep(std::time::Duration::from_millis(*delay)).await;
            }
        }
        None
    }
}

/// The model of one automatic title attempt: the provider's small model until
/// the last retry, which takes the chat's own model.
fn title_model_for_attempt(
    picked: Option<&str>,
    chat_model: Option<&str>,
    attempt: usize,
) -> Option<String> {
    if attempt < RETRY_DELAYS_MS.len() {
        picked.map(str::to_owned)
    } else {
        chat_model.map(str::to_owned)
    }
}

/// First line, stripped of quote/heading dressing, capped at 60 chars.
fn clean_title(raw: &str) -> String {
    let first = raw.trim().lines().next().unwrap_or("");
    first
        .trim_start_matches(['"', '\'', '#', ' ', '\t'])
        .trim_end_matches(['"', '\'', ' ', '\t'])
        .chars()
        .take(60)
        .collect()
}

/// Drive one titling run through the harness: no steering, questions resolved
/// empty immediately (a titling prompt must never block on input). Context
/// recovery writes its supplementary context through the same one-shot run.
pub(crate) async fn collect_text(
    harness: &dyn cypher_harness::Harness,
    request: RunRequest,
) -> Result<String, EngineError> {
    let (steer_tx, steer_rx) = tokio::sync::mpsc::channel::<SteerMessage>(1);
    let controls = RunControls {
        request_input: Box::new(|_questions: Vec<UserInputQuestion>| {
            let (tx, rx) = tokio::sync::oneshot::channel::<Vec<UserInputAnswer>>();
            let _ = tx.send(Vec::new());
            rx
        }),
        steering: steer_rx,
        interrupt: CancellationToken::new(),
        // Nothing of a one-shot run is kept (the Claude runtime would
        // otherwise save each one as a CC transcript in ~/.claude/projects).
        host: cypher_harness::RunHostContext {
            one_shot: true,
            ..Default::default()
        },
        background_activity: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let mut stream = harness.run(request, controls).await?;
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        match event? {
            AgentEvent::TextDelta { text: delta } => text.push_str(&delta),
            AgentEvent::Error { message } => {
                return Err(EngineError::Other(format!("titling run error: {message}")));
            }
            AgentEvent::Done { status, error, .. } => {
                if status == DoneStatus::Completed {
                    break;
                }
                return Err(EngineError::Other(format!(
                    "titling run ended {status:?}: {}",
                    error.unwrap_or_default()
                )));
            }
            _ => {}
        }
    }
    drop(steer_tx); // keep the mailbox open for the run's whole lifetime
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cypher_proto::{Model, SandboxLevel};

    #[test]
    fn automatic_title_model_falls_back_to_chat_model_on_last_retry() {
        assert_eq!(
            title_model_for_attempt(Some("cheap"), Some("own"), 0).as_deref(),
            Some("cheap")
        );
        // The automatic pick's last retry is the chat's own model.
        assert_eq!(
            title_model_for_attempt(Some("cheap"), Some("own"), RETRY_DELAYS_MS.len()).as_deref(),
            Some("own")
        );
    }

    struct RecordingTitleHarness {
        requests: Arc<std::sync::Mutex<Vec<RunRequest>>>,
    }

    #[async_trait::async_trait]
    impl cypher_harness::Harness for RecordingTitleHarness {
        fn id(&self) -> HarnessId {
            HarnessId::Pi
        }
        fn display_name(&self) -> &str {
            "Title fixture"
        }
        fn supports_steering(&self) -> bool {
            false
        }
        fn steering_mode(&self) -> cypher_proto::SteeringMode {
            cypher_proto::SteeringMode::TurnBoundary
        }
        fn reasoning_levels(&self) -> &[ReasoningLevel] {
            &[]
        }
        async fn models(&self) -> Result<Vec<Model>, cypher_harness::HarnessError> {
            // A pinned model must work without discovery and must not fall back
            // to another catalog model when the chosen model fails.
            Err(cypher_harness::HarnessError::Protocol(
                "catalog offline".into(),
            ))
        }
        async fn run(
            &self,
            request: RunRequest,
            _: RunControls,
        ) -> Result<
            futures::stream::BoxStream<'static, Result<AgentEvent, cypher_harness::HarnessError>>,
            cypher_harness::HarnessError,
        > {
            let fail = request.model.as_deref() == Some("provider/failing");
            self.requests.lock().unwrap().push(request);
            if fail {
                return Err(cypher_harness::HarnessError::Protocol(
                    "fixture failure".into(),
                ));
            }
            Ok(futures::stream::iter(vec![
                Ok(AgentEvent::TextDelta {
                    text: "Chosen Model Title".into(),
                }),
                Ok(AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                }),
            ])
            .boxed())
        }
    }

    #[tokio::test]
    async fn device_choice_updates_live_and_failure_switches_to_auto() {
        let dir = tempfile::tempdir().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let registry = Arc::new(HarnessRegistry::new());
        registry.register(Arc::new(RecordingTitleHarness {
            requests: requests.clone(),
        }));
        let core =
            crate::EngineCore::assemble(dir.path(), registry.clone(), HarnessId::Pi, None).unwrap();
        // This fixture records title runs only. At the nightly consolidation
        // hour, newly created chats can also trigger a background memory run
        // through the same harness and contaminate the model assertions.
        core.memory.shutdown().await;
        let generator = TitleGenerator::new(core.workspace.clone(), registry, core.repos.clone())
            .with_settings(core.title_settings.clone());
        for (id, model) in [
            ("one", "provider/first"),
            ("two", "provider/second"),
            ("failure", "provider/failing"),
        ] {
            core.workspace
                .create_chat(
                    id,
                    None,
                    Some(&core.device_id),
                    None,
                    Some(dir.path().to_string_lossy().into()),
                )
                .unwrap();
            core.title_settings
                .save(&cypher_proto::TitleModelSettings {
                    model: Some(model.into()),
                    ..Default::default()
                })
                .unwrap();
            // A Pi chat with a working own model uses the configured model while
            // healthy; when the configured model fails, settings switch back to
            // Automatic and this chat falls back to its own model.
            generator
                .generate(
                    id,
                    HarnessId::Pi,
                    Some("provider/own"),
                    "Fix the title picker",
                    dir.path().to_str().unwrap(),
                    None,
                )
                .await
                .unwrap();
            assert_eq!(
                core.workspace.chat(id).unwrap().unwrap().title.as_deref(),
                Some("Chosen Model Title")
            );
        }
        // The failing manual choice was switched back to Automatic (`None`).
        assert_eq!(core.title_settings.load().unwrap().model, None);
        let models: Vec<_> = requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| {
                assert_eq!(r.harness, Some(HarnessId::Pi));
                r.model.clone()
            })
            .collect();
        assert_eq!(
            models,
            vec![
                Some("provider/first".into()),
                Some("provider/second".into()),
                Some("provider/failing".into()),
                Some("provider/failing".into()),
                Some("provider/own".into()),
            ]
        );
        // Previously named chats must not be renamed by a changed preference.
        generator
            .generate(
                "one",
                HarnessId::Pi,
                Some("provider/own"),
                "different prompt",
                "",
                None,
            )
            .await
            .unwrap();
        assert_eq!(requests.lock().unwrap().len(), 5);
        core.shutdown().await;
    }

    /// When the explicitly configured title model is missing (`unknown model`)
    /// or broken, Automatic titles resets to `Automatic` (`None`) and falls
    /// back immediately to the chat's own provider small model (here Hydrogen
    /// on Antigravity), so subsequent chats skip the dead model completely.
    #[tokio::test]
    async fn missing_configured_title_model_switches_to_auto_and_titles_on_agy() {
        let dir = tempfile::tempdir().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let registry = Arc::new(HarnessRegistry::new());
        registry.register(Arc::new(CatalogueHarness {
            id: HarnessId::Antigravity,
            models: vec![
                model("gemini-4-neon", "Gemini 4 Neon"),
                model("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
            ],
            requests: requests.clone(),
        }));
        let fake =
            crate::session::model_service::fake::service(crate::session::model_service::IDLE_AFTER);
        registry.set_model_service(fake.service.clone());
        let core =
            crate::EngineCore::assemble(dir.path(), registry.clone(), HarnessId::Pi, None).unwrap();
        core.memory.shutdown().await;
        core.title_settings
            .save(&cypher_proto::TitleModelSettings {
                model: Some("provider/missing".into()),
                ..Default::default()
            })
            .unwrap();
        let generator = TitleGenerator::new(core.workspace.clone(), registry, core.repos.clone())
            .with_settings(core.title_settings.clone());

        for id in ["agy-1", "agy-2"] {
            core.workspace
                .create_chat(
                    id,
                    None,
                    Some(&core.device_id),
                    None,
                    Some(dir.path().to_string_lossy().into()),
                )
                .unwrap();
            generator
                .generate(
                    id,
                    HarnessId::Antigravity,
                    Some("gemini-4-neon"),
                    "Investigate panel stutter",
                    "",
                    None,
                )
                .await
                .unwrap();
            assert_eq!(
                core.workspace.chat(id).unwrap().unwrap().title.as_deref(),
                Some("gemini-4-hydrogen Title")
            );
        }
        assert_eq!(
            core.title_settings.load().unwrap().model,
            None,
            "missing configured model must switch settings back to Automatic"
        );
        {
            let agy_reqs = requests.lock().unwrap();
            assert_eq!(agy_reqs.len(), 2);
            assert!(
                agy_reqs
                    .iter()
                    .all(|r| r.model.as_deref() == Some("gemini-4-hydrogen"))
            );
        }
        core.shutdown().await;
    }

    /// A single transient failure on a configured title model retries once and
    /// preserves the user's chosen setting when the retry succeeds.
    #[tokio::test]
    async fn transient_configured_title_model_recovers_without_resetting_setting() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(HarnessRegistry::new());
        let fake =
            crate::session::model_service::fake::service(crate::session::model_service::IDLE_AFTER);
        registry.set_model_service(fake.service.clone());
        let core =
            crate::EngineCore::assemble(dir.path(), registry.clone(), HarnessId::Pi, None).unwrap();
        core.memory.shutdown().await;
        core.title_settings
            .save(&cypher_proto::TitleModelSettings {
                model: Some("provider/flaky".into()),
                ..Default::default()
            })
            .unwrap();
        let generator = TitleGenerator::new(core.workspace.clone(), registry, core.repos.clone())
            .with_settings(core.title_settings.clone());
        core.workspace
            .create_chat(
                "flaky-chat",
                None,
                Some(&core.device_id),
                None,
                Some(dir.path().to_string_lossy().into()),
            )
            .unwrap();
        generator
            .generate(
                "flaky-chat",
                HarnessId::Pi,
                Some("openai/gpt-6"),
                "Fix the title picker",
                "",
                None,
            )
            .await
            .unwrap();
        let title = core
            .workspace
            .chat("flaky-chat")
            .unwrap()
            .unwrap()
            .title
            .unwrap();
        assert!(title.starts_with("provider/flaky|minimal|Reply"), "{title}");
        assert_eq!(
            core.title_settings.load().unwrap().model.as_deref(),
            Some("provider/flaky")
        );
        core.shutdown().await;
    }

    /// F2-1 (docs/development/flaky-tests.md): a user who names the chat
    /// while the titler is between its "still untitled?" check and its write
    /// keeps that name. The pause is injected; without a conditional write
    /// the generated title overwrites the rename every time.
    #[tokio::test]
    async fn a_rename_between_the_check_and_the_write_wins() {
        let dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(HarnessRegistry::new());
        registry.register(Arc::new(RecordingTitleHarness {
            requests: Arc::default(),
        }));
        let core =
            crate::EngineCore::assemble(dir.path(), registry.clone(), HarnessId::Pi, None).unwrap();
        core.memory.shutdown().await;
        core.title_settings
            .save(&cypher_proto::TitleModelSettings {
                model: Some("provider/first".into()),
                ..Default::default()
            })
            .unwrap();
        let generator = TitleGenerator::new(core.workspace.clone(), registry, core.repos.clone())
            .with_settings(core.title_settings.clone());
        core.workspace
            .create_chat(
                "racy",
                None,
                Some(&core.device_id),
                None,
                Some(dir.path().to_string_lossy().into()),
            )
            .unwrap();

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let gate = Arc::new(std::sync::Mutex::new(Some((entered_tx, release_rx))));
        *generator.inner.before_title_write.lock().unwrap() = Some(Arc::new(move || {
            let gate = gate.lock().unwrap().take();
            Box::pin(async move {
                if let Some((entered, release)) = gate {
                    let _ = entered.send(());
                    let _ = release.await;
                }
            })
        }));

        let titler = generator.clone();
        let cwd = dir.path().to_string_lossy().to_string();
        let run = tokio::spawn(async move {
            titler
                .generate(
                    "racy",
                    HarnessId::Mock,
                    None,
                    "Fix the title picker",
                    &cwd,
                    None,
                )
                .await
        });
        entered_rx.await.expect("the titler reached its write");
        // The user names the chat inside the window.
        assert!(
            core.workspace
                .rename_chat("racy", "My Custom Name")
                .unwrap()
        );
        release_tx.send(()).unwrap();
        run.await.unwrap().unwrap();

        assert_eq!(
            core.workspace
                .chat("racy")
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some("My Custom Name")
        );
        core.shutdown().await;
    }

    /// A title model the background service serves goes there, never to a
    /// one-shot run: one service process names every chat.
    #[tokio::test]
    async fn a_served_title_model_answers_from_the_model_service() {
        let dir = tempfile::tempdir().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let registry = Arc::new(HarnessRegistry::new());
        registry.register(Arc::new(RecordingTitleHarness {
            requests: requests.clone(),
        }));
        let fake =
            crate::session::model_service::fake::service(crate::session::model_service::IDLE_AFTER);
        registry.set_model_service(fake.service.clone());
        let core =
            crate::EngineCore::assemble(dir.path(), registry.clone(), HarnessId::Pi, None).unwrap();
        core.memory.shutdown().await;
        let generator = TitleGenerator::new(core.workspace.clone(), registry, core.repos.clone())
            .with_settings(core.title_settings.clone());
        core.title_settings
            .save(&cypher_proto::TitleModelSettings {
                model: Some("provider/first".into()),
                ..Default::default()
            })
            .unwrap();
        for id in ["one", "two", "three"] {
            core.workspace
                .create_chat(
                    id,
                    None,
                    Some(&core.device_id),
                    None,
                    Some(dir.path().to_string_lossy().into()),
                )
                .unwrap();
            generator
                .generate(id, HarnessId::Mock, None, "Fix the title picker", "", None)
                .await
                .unwrap();
            let title = core.workspace.chat(id).unwrap().unwrap().title.unwrap();
            // The fake answers `<model>|<reasoning>|<prompt>`.
            assert!(title.starts_with("provider/first|minimal|Reply"), "{title}");
        }
        assert!(requests.lock().unwrap().is_empty());
        assert_eq!(fake.starts(), 1);
        core.shutdown().await;
    }

    /// A title run that waits at a gate the test opens: counts the runs that
    /// reached it.
    struct GatedTitleHarness {
        runs: Arc<std::sync::atomic::AtomicUsize>,
        gate: Arc<tokio::sync::Semaphore>,
    }

    #[async_trait::async_trait]
    impl cypher_harness::Harness for GatedTitleHarness {
        fn id(&self) -> HarnessId {
            HarnessId::Pi
        }
        fn display_name(&self) -> &str {
            "Gated title fixture"
        }
        fn supports_steering(&self) -> bool {
            false
        }
        fn steering_mode(&self) -> cypher_proto::SteeringMode {
            cypher_proto::SteeringMode::TurnBoundary
        }
        fn reasoning_levels(&self) -> &[ReasoningLevel] {
            &[]
        }
        async fn models(&self) -> Result<Vec<Model>, cypher_harness::HarnessError> {
            Ok(Vec::new())
        }
        async fn run(
            &self,
            _: RunRequest,
            _: RunControls,
        ) -> Result<
            futures::stream::BoxStream<'static, Result<AgentEvent, cypher_harness::HarnessError>>,
            cypher_harness::HarnessError,
        > {
            self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.gate.acquire().await.unwrap().forget();
            Ok(futures::stream::iter(vec![
                Ok(AgentEvent::TextDelta {
                    text: "Gated Title".into(),
                }),
                Ok(AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                }),
            ])
            .boxed())
        }
    }

    /// Agy round 8 step 2 (seen live): a chat is titled at send time and
    /// again when its first turn completes untitled. A turn that ends before
    /// the first title lands must not start a second helper run for the same
    /// chat (on agy with no title model, a second whole agy session). Time is
    /// paused, so "the second never ran" is the runtime going idle, not a
    /// wall-clock wait.
    #[tokio::test(start_paused = true)]
    async fn a_chat_being_titled_is_not_titled_twice_at_once() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let registry = Arc::new(HarnessRegistry::new());
        registry.register(Arc::new(GatedTitleHarness {
            runs: runs.clone(),
            gate: gate.clone(),
        }));
        let core =
            crate::EngineCore::assemble(dir.path(), registry.clone(), HarnessId::Pi, None).unwrap();
        core.memory.shutdown().await;
        let generator = TitleGenerator::new(core.workspace.clone(), registry, core.repos.clone())
            .with_settings(core.title_settings.clone());
        core.title_settings
            .save(&cypher_proto::TitleModelSettings {
                model: Some("provider/slow".into()),
                ..Default::default()
            })
            .unwrap();
        core.workspace
            .create_chat(
                "one",
                None,
                Some(&core.device_id),
                None,
                Some(dir.path().to_string_lossy().into()),
            )
            .unwrap();
        let cwd = dir.path().to_str().unwrap();
        let reached = |n: usize| {
            let runs = runs.clone();
            async move {
                while runs.load(Ordering::SeqCst) < n {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            }
        };
        // Send time: the first generation reaches its run and waits there.
        generator.maybe_generate("one", HarnessId::Mock, None, "Fix the picker", cwd);
        tokio::time::timeout(std::time::Duration::from_secs(5), reached(1))
            .await
            .expect("the first title run starts");
        // The turn completes while the chat is still untitled.
        generator.maybe_generate("one", HarnessId::Mock, None, "Fix the picker", cwd);
        let second = tokio::time::timeout(std::time::Duration::from_secs(5), reached(2)).await;
        assert!(
            second.is_err(),
            "a second title run started for a chat already being titled"
        );
        gate.add_permits(8);
        let titled = async {
            while core.workspace.chat("one").unwrap().unwrap().title.is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), titled)
            .await
            .expect("the first run names the chat");
        assert_eq!(
            core.workspace
                .chat("one")
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some("Gated Title")
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        core.shutdown().await;
    }

    /// A runtime with its own catalogue that records what it is asked to run
    /// and answers `<model> Title`.
    struct CatalogueHarness {
        id: HarnessId,
        models: Vec<Model>,
        requests: Arc<std::sync::Mutex<Vec<RunRequest>>>,
    }

    #[async_trait::async_trait]
    impl cypher_harness::Harness for CatalogueHarness {
        fn id(&self) -> HarnessId {
            self.id
        }
        fn display_name(&self) -> &str {
            "Catalogue fixture"
        }
        fn supports_steering(&self) -> bool {
            false
        }
        fn steering_mode(&self) -> cypher_proto::SteeringMode {
            cypher_proto::SteeringMode::TurnBoundary
        }
        fn reasoning_levels(&self) -> &[ReasoningLevel] {
            &[]
        }
        async fn models(&self) -> Result<Vec<Model>, cypher_harness::HarnessError> {
            Ok(self.models.clone())
        }
        async fn run(
            &self,
            request: RunRequest,
            controls: RunControls,
        ) -> Result<
            futures::stream::BoxStream<'static, Result<AgentEvent, cypher_harness::HarnessError>>,
            cypher_harness::HarnessError,
        > {
            assert!(controls.host.one_shot, "a helper run is one-shot");
            let text = format!("{} Title", request.model.clone().unwrap_or_default());
            self.requests.lock().unwrap().push(request);
            Ok(futures::stream::iter(vec![
                Ok(AgentEvent::TextDelta { text }),
                Ok(AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                }),
            ])
            .boxed())
        }
    }

    /// Agy round 8 (owner decision 2026-12-13): with no title model, each
    /// chat is titled by its own provider's smallest model, else its own
    /// model; a set title model wins. Claude and Pi picks go to the
    /// background service; an Antigravity chat's runs on agy itself, a
    /// one-shot run, never through the service (Antigravity terms cl. 6).
    #[tokio::test]
    async fn titles_use_the_chats_provider_small_model_else_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let registry = Arc::new(HarnessRegistry::new());
        let catalogue = |id: HarnessId, models: &[(&str, &str)]| {
            Arc::new(CatalogueHarness {
                id,
                models: models.iter().map(|(id, label)| model(id, label)).collect(),
                requests: requests.clone(),
            })
        };
        registry.register(catalogue(
            HarnessId::Pi,
            &[
                ("openai/gpt-6", "GPT-6"),
                ("openai/gpt-6-mini", "GPT-6 mini"),
                ("anthropic/claude-sonnet-5-5", "Sonnet"),
                ("anthropic/claude-haiku-5-5", "Haiku"),
                ("devin/devin-2", "Devin 2"),
            ],
        ));
        registry.register(catalogue(
            HarnessId::ClaudeCode,
            &[
                ("claude-opus-5-5", "Opus 5.5"),
                ("claude-haiku-5-5", "Haiku 5.5"),
            ],
        ));
        registry.register(catalogue(
            HarnessId::Antigravity,
            &[
                ("gemini-4-neon", "Gemini 4 Neon"),
                ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
            ],
        ));
        let fake =
            crate::session::model_service::fake::service(crate::session::model_service::IDLE_AFTER);
        registry.set_model_service(fake.service.clone());
        let core =
            crate::EngineCore::assemble(dir.path(), registry.clone(), HarnessId::Pi, None).unwrap();
        core.memory.shutdown().await;
        let generator = TitleGenerator::new(core.workspace.clone(), registry, core.repos.clone())
            .with_settings(core.title_settings.clone());
        let title = |id: &'static str, harness: HarnessId, chat_model: &'static str| {
            let generator = generator.clone();
            let core = &core;
            let dir = dir.path().to_string_lossy().to_string();
            async move {
                core.workspace
                    .create_chat(id, None, Some(&core.device_id), None, Some(dir))
                    .unwrap();
                generator
                    .generate(
                        id,
                        harness,
                        Some(chat_model),
                        "Fix the title picker",
                        "",
                        None,
                    )
                    .await
                    .unwrap();
                core.workspace.chat(id).unwrap().unwrap().title.unwrap()
            }
        };
        // The fake service answers `<model>|<reasoning>|<prompt>`.
        let served = |title: String| title.split('|').next().unwrap().to_owned();
        assert_eq!(
            served(title("pi-openai", HarnessId::Pi, "openai/gpt-6").await),
            "openai/gpt-6-mini"
        );
        assert_eq!(
            served(title("pi-anthropic", HarnessId::Pi, "anthropic/claude-sonnet-5-5").await),
            "anthropic/claude-haiku-5-5"
        );
        // No small model on the chat's provider: its own model.
        assert_eq!(
            served(title("pi-devin", HarnessId::Pi, "devin/devin-2").await),
            "devin/devin-2"
        );
        assert_eq!(
            served(title("claude", HarnessId::ClaudeCode, "claude-opus-5-5").await),
            "claude-bridge/claude-haiku-5-5"
        );
        assert!(requests.lock().unwrap().is_empty(), "all from the service");
        // agy: Hydrogen, on agy itself, one-shot.
        assert_eq!(
            title("agy", HarnessId::Antigravity, "gemini-4-neon").await,
            "gemini-4-hydrogen Title"
        );
        {
            let requests = requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].harness, Some(HarnessId::Antigravity));
            assert_eq!(requests[0].model.as_deref(), Some("gemini-4-hydrogen"));
            assert_eq!(requests[0].sandbox, SandboxLevel::ReadOnly);
        }
        // A title model set wins, on every runtime.
        core.title_settings
            .save(&cypher_proto::TitleModelSettings {
                model: Some("anthropic/claude-sonnet-5-5".into()),
                ..Default::default()
            })
            .unwrap();
        for (id, harness, chat_model) in [
            ("set-agy", HarnessId::Antigravity, "gemini-4-neon"),
            ("set-claude", HarnessId::ClaudeCode, "claude-opus-5-5"),
            ("set-pi", HarnessId::Pi, "openai/gpt-6"),
        ] {
            assert_eq!(
                served(title(id, harness, chat_model).await),
                "anthropic/claude-sonnet-5-5",
                "{id}"
            );
        }
        assert_eq!(requests.lock().unwrap().len(), 1, "no agy run once set");
        assert!(!core.title_settings.load_for_page().unwrap().agy_unserved);
        core.shutdown().await;
    }

    /// Setting Automatic titles to `antigravity/<id>` titles Pi chats via
    /// one-shot `agy` (never via `model_service`), skips Antigravity on peer
    /// `ask_bot` chats without altering the owner's setting, and switches back
    /// to Automatic if Antigravity is unavailable.
    #[tokio::test]
    async fn antigravity_title_model_titles_pi_chats_skips_peer_chats_and_falls_back_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let registry = Arc::new(HarnessRegistry::new());
        registry.register(Arc::new(CatalogueHarness {
            id: HarnessId::Pi,
            models: vec![
                model("openai/gpt-6", "GPT-6"),
                model("openai/gpt-6-mini", "GPT-6 mini"),
            ],
            requests: requests.clone(),
        }));
        registry.register(Arc::new(CatalogueHarness {
            id: HarnessId::Antigravity,
            models: vec![
                model("gemini-4-neon", "Gemini 4 Neon"),
                model("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
            ],
            requests: requests.clone(),
        }));
        let fake =
            crate::session::model_service::fake::service(crate::session::model_service::IDLE_AFTER);
        registry.set_model_service(fake.service.clone());
        let core =
            crate::EngineCore::assemble(dir.path(), registry.clone(), HarnessId::Pi, None).unwrap();
        core.memory.shutdown().await;
        core.title_settings
            .save(&cypher_proto::TitleModelSettings {
                model: Some("antigravity/gemini-4-hydrogen".into()),
                ..Default::default()
            })
            .unwrap();
        let generator = TitleGenerator::new(core.workspace.clone(), registry, core.repos.clone())
            .with_settings(core.title_settings.clone());

        // 1. Owner's Pi chat uses the configured Antigravity model (one-shot, never service).
        core.workspace
            .create_chat(
                "pi-owner",
                None,
                Some(&core.device_id),
                None,
                Some(dir.path().to_string_lossy().into()),
            )
            .unwrap();
        generator
            .generate(
                "pi-owner",
                HarnessId::Pi,
                Some("openai/gpt-6"),
                "Refactor title picker",
                "",
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            core.workspace
                .chat("pi-owner")
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some("gemini-4-hydrogen Title")
        );
        assert_eq!(
            fake.starts(),
            0,
            "antigravity title model must not use model_service"
        );
        {
            let reqs = requests.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            assert_eq!(reqs[0].harness, Some(HarnessId::Antigravity));
            assert_eq!(reqs[0].model.as_deref(), Some("gemini-4-hydrogen"));
        }

        // 2. Peer `ask_bot` chat never runs Antigravity and preserves the owner's setting.
        let peer_chat = cypher_proto::Chat {
            id: "peer-chat".into(),
            device_id: core.device_id.clone(),
            title: None,
            archived: false,
            pinned: false,
            cwd: Some(dir.path().to_string_lossy().into()),
            branch: None,
            checkout_id: None,
            config: None,
            last_message_preview: None,
            last_message_at: None,
            created_at: chrono::Utc::now(),
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            last_seen_at: None,
            room_gen: Some(2),
            child: None,
            bot: Some(cypher_proto::BotChat::thread(
                "bot-1",
                cypher_proto::BotOrigin::Peer,
                cypher_proto::BotThread::Peer {
                    connection_id: "conn-1".into(),
                },
            )),
            memory: None,
            started_by: None,
            runtime: None,
            encryption: None,
        };
        core.workspace.import_chat_row(&peer_chat).unwrap();
        generator
            .generate(
                "peer-chat",
                HarnessId::Pi,
                Some("openai/gpt-6"),
                "Peer status question",
                "",
                None,
            )
            .await
            .unwrap();
        let peer_title = core
            .workspace
            .chat("peer-chat")
            .unwrap()
            .unwrap()
            .title
            .unwrap();
        assert!(
            peer_title.starts_with("openai/gpt-6-mini|minimal|Reply"),
            "{peer_title}"
        );
        assert_eq!(
            core.title_settings.load().unwrap().model.as_deref(),
            Some("antigravity/gemini-4-hydrogen"),
            "peer chat skipping agy must not clear the owner's setting"
        );
        assert_eq!(
            requests.lock().unwrap().len(),
            1,
            "peer chat must never spawn agy"
        );
        core.shutdown().await;

        // 3. When Antigravity is unavailable on this host, switches back to Automatic
        //    and falls back to Pi's small model.
        let dir2 = tempfile::tempdir().unwrap();
        let registry2 = Arc::new(HarnessRegistry::new());
        registry2.register(Arc::new(CatalogueHarness {
            id: HarnessId::Pi,
            models: vec![
                model("openai/gpt-6", "GPT-6"),
                model("openai/gpt-6-mini", "GPT-6 mini"),
            ],
            requests: Arc::default(),
        }));
        let fake2 =
            crate::session::model_service::fake::service(crate::session::model_service::IDLE_AFTER);
        registry2.set_model_service(fake2.service.clone());
        let core2 =
            crate::EngineCore::assemble(dir2.path(), registry2.clone(), HarnessId::Pi, None)
                .unwrap();
        core2.memory.shutdown().await;
        core2
            .title_settings
            .save(&cypher_proto::TitleModelSettings {
                model: Some("antigravity/gemini-4-hydrogen".into()),
                ..Default::default()
            })
            .unwrap();
        let generator2 =
            TitleGenerator::new(core2.workspace.clone(), registry2, core2.repos.clone())
                .with_settings(core2.title_settings.clone());
        core2
            .workspace
            .create_chat(
                "pi-fallback",
                None,
                Some(&core2.device_id),
                None,
                Some(dir2.path().to_string_lossy().into()),
            )
            .unwrap();
        generator2
            .generate(
                "pi-fallback",
                HarnessId::Pi,
                Some("openai/gpt-6"),
                "Fallback title test",
                "",
                None,
            )
            .await
            .unwrap();
        let fallback_title = core2
            .workspace
            .chat("pi-fallback")
            .unwrap()
            .unwrap()
            .title
            .unwrap();
        assert!(
            fallback_title.starts_with("openai/gpt-6-mini|minimal|Reply"),
            "{fallback_title}"
        );
        assert_eq!(core2.title_settings.load().unwrap().model, None);
        core2.shutdown().await;
    }

    fn model(id: &str, label: &str) -> Model {
        Model {
            group_detail: None,
            id: id.into(),
            label: label.into(),
            description: None,
            reasoning_levels: vec![],
            options: vec![],
        }
    }

    #[test]
    fn titles_are_cleaned() {
        assert_eq!(clean_title("\"Fix Login Flow\"\nextra"), "Fix Login Flow");
        assert_eq!(clean_title("# Add Dark Mode  "), "Add Dark Mode");
        assert_eq!(clean_title("   "), "");
    }

    #[tokio::test]
    async fn workspace_topic_auto_titles_with_configured_model_and_skips_notices() {
        let dir = tempfile::tempdir().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let registry = Arc::new(HarnessRegistry::new());
        registry.register(Arc::new(RecordingTitleHarness {
            requests: requests.clone(),
        }));
        let core =
            crate::EngineCore::assemble(dir.path(), registry.clone(), HarnessId::Pi, None).unwrap();
        core.memory.shutdown().await;
        core.title_settings
            .save(&cypher_proto::TitleModelSettings {
                model: Some("provider/small-title".into()),
                ..Default::default()
            })
            .unwrap();

        let bot = core
            .bots
            .create(crate::bots::CreateBot {
                name: "Cypher".into(),
                icon: None,
                color: None,
                instructions: None,
                scope: Default::default(),
                capabilities: None,
                plans: Default::default(),
                session_choice: Default::default(),
                model: Some("openai/gpt-5".into()),
                reasoning: None,
            })
            .unwrap();
        let topic_id = bot.chat_id.clone();
        // New workspace topics start with BotSegment.title == None and Chat.title == bot.name.
        assert_eq!(
            core.workspace
                .chat(&topic_id)
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some("Cypher")
        );
        assert_eq!(
            core.workspace
                .record::<cypher_proto::BotSegment>(cypher_proto::KIND_BOT_SEGMENTS, &topic_id)
                .unwrap()
                .title,
            None
        );

        let generator = TitleGenerator::new(core.workspace.clone(), registry, core.repos.clone())
            .with_settings(core.title_settings.clone());
        let cwd = dir.path().to_str().unwrap();

        // Synthetic notice/agent turns and slash commands must never name the topic.
        for (msg_id, prompt) in [
            (Some("bot-event-r1"), "[Routine \"Morning brief\" finished]"),
            (Some("bot-answer-1"), "[Peer answer]"),
            (Some("peer-1"), "peer question"),
            (Some("plan-brief"), "brief"),
            (Some("m-slash"), "/topic"),
            (Some("m-blank"), "   "),
        ] {
            generator
                .generate(
                    &topic_id,
                    HarnessId::Pi,
                    Some("openai/gpt-5"),
                    prompt,
                    cwd,
                    msg_id,
                )
                .await
                .unwrap();
        }
        assert!(
            requests.lock().unwrap().is_empty(),
            "non-owner or slash turns must not call the title model"
        );
        assert_eq!(
            core.workspace
                .record::<cypher_proto::BotSegment>(cypher_proto::KIND_BOT_SEGMENTS, &topic_id)
                .unwrap()
                .title,
            None
        );

        // Renaming the workspace while its topic is still untitled updates Chat.title.
        assert!(
            core.workspace
                .update_bot(
                    &bot.id,
                    &cypher_doc::BotUpdate {
                        name: Some("Cypher Renamed".into()),
                        ..Default::default()
                    },
                )
                .unwrap()
        );
        assert_eq!(
            core.workspace
                .chat(&topic_id)
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some("Cypher Renamed")
        );

        // First real owner prompt auto-titles the topic with the configured small model,
        // updating BOTH BotSegment.title and Chat.title.
        generator
            .generate(
                &topic_id,
                HarnessId::Pi,
                Some("openai/gpt-5"),
                "Fix the iOS panel animation stutter",
                cwd,
                Some("m-owner-1"),
            )
            .await
            .unwrap();
        assert_eq!(requests.lock().unwrap().len(), 1);
        assert_eq!(
            requests.lock().unwrap()[0].model.as_deref(),
            Some("provider/small-title")
        );
        assert_eq!(
            core.workspace
                .record::<cypher_proto::BotSegment>(cypher_proto::KIND_BOT_SEGMENTS, &topic_id)
                .unwrap()
                .title
                .as_deref(),
            Some("Chosen Model Title")
        );
        assert_eq!(
            core.workspace
                .chat(&topic_id)
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some("Chosen Model Title")
        );

        // Subsequent prompts on the already-titled topic never re-run the title model.
        generator
            .generate(
                &topic_id,
                HarnessId::Pi,
                Some("openai/gpt-5"),
                "Another follow-up prompt",
                cwd,
                Some("m-owner-2"),
            )
            .await
            .unwrap();
        assert_eq!(requests.lock().unwrap().len(), 1);

        // Renaming the workspace after the topic has a title keeps the topic's Chat.title.
        assert!(
            core.workspace
                .update_bot(
                    &bot.id,
                    &cypher_doc::BotUpdate {
                        name: Some("Cypher Again".into()),
                        ..Default::default()
                    },
                )
                .unwrap()
        );
        assert_eq!(
            core.workspace
                .chat(&topic_id)
                .unwrap()
                .unwrap()
                .title
                .as_deref(),
            Some("Chosen Model Title")
        );

        // Race safety: a title written to BotSegment between the check and write wins.
        let reply = core
            .bots
            .open_workspace_topic(cypher_proto::OpenWorkspaceTopicRequest {
                bot_id: bot.id.clone(),
                title: None,
                prompt: None,
                from_routine_id: None,
                model: None,
                thinking: None,
                fast: None,
            })
            .await
            .unwrap();
        let racy_id = reply.chat_id;
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let gate = Arc::new(std::sync::Mutex::new(Some((entered_tx, release_rx))));
        *generator.inner.before_title_write.lock().unwrap() = Some(Arc::new(move || {
            let gate = gate.lock().unwrap().take();
            Box::pin(async move {
                if let Some((entered, release)) = gate {
                    let _ = entered.send(());
                    let _ = release.await;
                }
            })
        }));
        let titler = generator.clone();
        let racy_id_task = racy_id.clone();
        let cwd_owned = cwd.to_string();
        let run = tokio::spawn(async move {
            titler
                .generate(
                    &racy_id_task,
                    HarnessId::Pi,
                    Some("openai/gpt-5"),
                    "Race condition test",
                    &cwd_owned,
                    Some("m-race"),
                )
                .await
        });
        entered_rx.await.expect("titler reached write seam");
        let mut fields = serde_json::Map::new();
        fields.insert("title".into(), serde_json::json!("Explicit Winner"));
        core.workspace
            .update_record(cypher_proto::KIND_BOT_SEGMENTS, &racy_id, fields)
            .unwrap();
        release_tx.send(()).unwrap();
        run.await.unwrap().unwrap();
        assert_eq!(
            core.workspace
                .record::<cypher_proto::BotSegment>(cypher_proto::KIND_BOT_SEGMENTS, &racy_id)
                .unwrap()
                .title
                .as_deref(),
            Some("Explicit Winner")
        );

        core.shutdown().await;
    }
}
