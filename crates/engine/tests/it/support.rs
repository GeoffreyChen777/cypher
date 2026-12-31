//! Shared fixtures for the engine integration tests: a configurable
//! [`TestHarness`], engine assembly, event constructors, polling, and
//! transcript readers.

pub mod bot_edge;
pub mod e2e_edge;
pub mod edge;
pub mod relay;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use tokio::sync::mpsc;

use cypher_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandStatus, SessionMessageEntry,
};
use cypher_engine::{EngineCore, EngineError, EngineProfile, HarnessRegistry, default_registry};
use cypher_harness::{Harness, HarnessError, RunControls};
use cypher_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SessionStatus, SteeringMode,
};

pub type EventStream = BoxStream<'static, Result<AgentEvent, HarnessError>>;

// Test clients simulate the root harness (not the model). Capture only grants
// actually delivered through RunControls; each Tokio test has a separate runtime.
type MockGrants =
    std::collections::HashMap<(tokio::runtime::Id, String), cypher_harness::DesktopGrant>;
static DESKTOP_GRANTS: std::sync::LazyLock<Mutex<MockGrants>> =
    std::sync::LazyLock::new(Default::default);

pub fn capture_desktop_grant(host: &cypher_harness::RunHostContext) {
    if matches!(host.profile, cypher_harness::RunProfile::Root)
        && let (Some(chat), Some(grant)) = (&host.chat_id, &host.desktop_grant)
    {
        DESKTOP_GRANTS.lock().unwrap().insert(
            (tokio::runtime::Handle::current().id(), chat.clone()),
            grant.clone(),
        );
    }
}

pub fn desktop_grant(chat_id: &str) -> Option<String> {
    DESKTOP_GRANTS
        .lock()
        .unwrap()
        .get(&(tokio::runtime::Handle::current().id(), chat_id.into()))
        .map(|grant| grant.expose_to_driver().to_owned())
}
type RunFn = dyn Fn(RunRequest, RunControls) -> Result<EventStream, HarnessError> + Send + Sync;

/// A harness whose identity is configurable and whose `run` is a closure, so
/// each test only spells out the behaviour it exercises. Defaults: no
/// steering (turn boundary), `Medium` reasoning, no models.
pub struct TestHarness {
    id: HarnessId,
    name: &'static str,
    steering: bool,
    reasoning: &'static [ReasoningLevel],
    run: Box<RunFn>,
    live_levels: Option<LiveLevels>,
    fast_modes: Option<FastModes>,
    commands: Vec<cypher_proto::SlashCommand>,
    background_activity: Option<cypher_engine::BackgroundActivityHook>,
    own_interrupt_exit: bool,
}

/// The `/` menu Fast mode toggles a harness was given: (chat id, enabled).
pub type FastModes = Arc<Mutex<Vec<(String, bool)>>>;

/// The levels a harness was told to apply to live runs, in order:
/// (chat id, level).
pub type LiveLevels = Arc<Mutex<Vec<(String, SandboxLevel)>>>;

impl TestHarness {
    pub fn new(
        id: HarnessId,
        name: &'static str,
        run: impl Fn(RunRequest, RunControls) -> Result<EventStream, HarnessError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            id,
            name,
            steering: false,
            reasoning: &[ReasoningLevel::Medium],
            run: Box::new(run),
            live_levels: None,
            fast_modes: None,
            commands: Vec::new(),
            background_activity: None,
            own_interrupt_exit: false,
        }
    }

    /// Let the closure's stream observe `controls.interrupt` and close on its
    /// own schedule instead of wrapping it in [`until_interrupted`]. Needed by
    /// tests that gate stream teardown behind a barrier after cancellation.
    pub fn own_interrupt_exit(mut self) -> Self {
        self.own_interrupt_exit = true;
        self
    }

    /// Report harness-level background activity for a chat (e.g., detached
    /// shell pgroups or driver background outbox).
    pub fn background_activity(
        mut self,
        check: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.background_activity = Some(Arc::new(check));
        self
    }

    /// What the harness lists for `ListCommands` (a Pi's discovery).
    pub fn commands(mut self, commands: Vec<cypher_proto::SlashCommand>) -> Self {
        self.commands = commands;
        self
    }

    /// Apply levels to live runs (as Pi does), recording each into `log`.
    pub fn live_levels(mut self, log: LiveLevels) -> Self {
        self.live_levels = Some(log);
        self
    }

    /// Replays `events` on every run.
    pub fn scripted(id: HarnessId, name: &'static str, events: Vec<AgentEvent>) -> Self {
        Self::new(id, name, move |_, _| script(events.clone()))
    }

    /// Take `/` menu Fast mode toggles (as the Claude runtime), into `log`.
    pub fn fast_modes(mut self, log: FastModes) -> Self {
        self.fast_modes = Some(log);
        self
    }

    /// Accept steering at step boundaries.
    pub fn steering(mut self) -> Self {
        self.steering = true;
        self
    }

    pub fn reasoning(mut self, levels: &'static [ReasoningLevel]) -> Self {
        self.reasoning = levels;
        self
    }
}

#[async_trait]
impl Harness for TestHarness {
    fn id(&self) -> HarnessId {
        self.id
    }
    fn display_name(&self) -> &str {
        self.name
    }
    fn supports_steering(&self) -> bool {
        self.steering
    }
    fn steering_mode(&self) -> SteeringMode {
        if self.steering {
            SteeringMode::StepBoundary
        } else {
            SteeringMode::TurnBoundary
        }
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        self.reasoning
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(vec![])
    }
    async fn commands(&self) -> Result<Vec<cypher_proto::SlashCommand>, HarnessError> {
        Ok(self.commands.clone())
    }
    fn apply_level(&self, chat_id: &str, level: SandboxLevel) -> bool {
        let Some(log) = &self.live_levels else {
            return false;
        };
        log.lock().unwrap().push((chat_id.to_string(), level));
        true
    }
    fn set_fast_mode(&self, chat_id: &str, enabled: bool) -> bool {
        let Some(log) = &self.fast_modes else {
            return false;
        };
        log.lock().unwrap().push((chat_id.to_string(), enabled));
        true
    }
    /// The recording harness has no live driver: every toggle waits.
    fn pending_fast_mode(&self, chat_id: &str) -> Option<bool> {
        let log = self.fast_modes.as_ref()?;
        let log = log.lock().unwrap();
        log.iter()
            .rev()
            .find(|(chat, _)| chat == chat_id)
            .map(|(_, on)| *on)
    }
    fn has_background_activity(&self, chat_id: &str) -> bool {
        self.background_activity
            .as_ref()
            .is_some_and(|check| check(chat_id))
    }
    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<EventStream, HarnessError> {
        capture_desktop_grant(&controls.host);
        let interrupt = controls.interrupt.clone();
        let stream = (self.run)(request, controls)?;
        if self.own_interrupt_exit {
            Ok(stream)
        } else {
            Ok(until_interrupted(stream, interrupt))
        }
    }
}

/// `stream`, ended once its run is interrupted and it has nothing more ready.
/// A harness ends its stream when its run is interrupted, after what it had
/// already produced: a scripted stream that stayed open made the engine wait
/// out its three-second grace on every interrupt and shutdown, and one cut
/// off at once would drop events a test had already scripted.
fn until_interrupted(
    mut stream: EventStream,
    interrupt: tokio_util::sync::CancellationToken,
) -> EventStream {
    use std::future::Future;
    use std::task::Poll;
    let mut interrupted = Box::pin(interrupt.cancelled_owned());
    let mut ended = false;
    futures::stream::poll_fn(move |cx| {
        if ended {
            return Poll::Ready(None);
        }
        let next = match stream.poll_next_unpin(cx) {
            // Nothing ready: the interrupt, if it has come, ends the stream.
            Poll::Pending => match interrupted.as_mut().poll(cx) {
                Poll::Ready(()) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            },
            ready => ready,
        };
        ended = matches!(next, Poll::Ready(None));
        next
    })
    .boxed()
}

/// Feed-by-hand harness (id `Mock`, steerable): the test's own dispatch
/// (matched by `main_prompt`) streams whatever the test pushes through the
/// returned sender; any other run — the engine's auto-titler — completes
/// immediately with nothing. With `confirm_steers`, each accepted steer is
/// confirmed with a `Steered` boundary ahead of later feed events, like a
/// steerable harness does.
pub fn feed_harness(
    main_prompt: &str,
    confirm_steers: bool,
) -> (TestHarness, mpsc::UnboundedSender<AgentEvent>) {
    let (feed_tx, feed_rx) = mpsc::unbounded_channel();
    let feed = Mutex::new(Some(feed_rx));
    let main_prompt = main_prompt.to_string();
    let harness = TestHarness::new(HarnessId::Mock, "Feed", move |request, mut controls| {
        if request.prompt != main_prompt {
            return script(vec![done_with(DoneStatus::Completed, None)]);
        }
        let mut feed = feed
            .lock()
            .unwrap()
            .take()
            .expect("FeedHarness serves the main dispatch once per test");
        if !confirm_steers {
            return Ok(channel_stream(feed));
        }
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut steering_open = true;
            loop {
                tokio::select! {
                    // Steers first: a Steered boundary always precedes feed
                    // events the test sends after steering (determinism).
                    biased;
                    steer = controls.steering.recv(), if steering_open => match steer {
                        Some(_) => {
                            let boundary = AgentEvent::Steered {
                                assistant_message_id: None,
                                next_assistant_message_id: None,
                            };
                            if tx.send(boundary).is_err() {
                                return;
                            }
                        }
                        None => steering_open = false,
                    },
                    event = feed.recv() => match event {
                        Some(event) => {
                            if tx.send(event).is_err() {
                                return;
                            }
                        }
                        None => return,
                    },
                }
            }
        });
        Ok(channel_stream(rx))
    })
    .steering();
    (harness, feed_tx)
}

/// A finished stream of `events`.
pub fn script(events: Vec<AgentEvent>) -> Result<EventStream, HarnessError> {
    Ok(futures::stream::iter(events.into_iter().map(Ok)).boxed())
}

/// A completed one-line turn in the request's cwd (`mock-1`, assistant `a-1`).
pub fn reply(
    harness: HarnessId,
    request: &RunRequest,
    session_id: &str,
    text: &str,
) -> Result<EventStream, HarnessError> {
    script(vec![
        session_started(harness, "mock-1", &request.cwd, session_id, "a-1"),
        self::text(text),
        done(session_id),
    ])
}

/// A stream that yields whatever the test pushes into `rx`, ending when the
/// sender drops.
pub fn channel_stream(rx: mpsc::UnboundedReceiver<AgentEvent>) -> EventStream {
    futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|event| (Ok(event), rx))
    })
    .boxed()
}

pub fn session_started(
    harness: HarnessId,
    model: &str,
    cwd: &str,
    session_id: &str,
    assistant_message_id: &str,
) -> AgentEvent {
    AgentEvent::SessionStarted {
        harness,
        model: model.into(),
        tools: vec![],
        cwd: cwd.into(),
        session_id: session_id.into(),
        assistant_message_id: assistant_message_id.into(),
    }
}

pub fn text(s: &str) -> AgentEvent {
    AgentEvent::TextDelta { text: s.into() }
}

/// A completed `Done` carrying `session_id`.
pub fn done(session_id: &str) -> AgentEvent {
    done_with(DoneStatus::Completed, Some(session_id))
}

pub fn done_with(status: DoneStatus, session_id: Option<&str>) -> AgentEvent {
    AgentEvent::Done {
        status,
        result: None,
        error: None,
        session_id: session_id.map(Into::into),
    }
}

/// A plain run request in `/tmp` with no harness/model override.
pub fn run_request(prompt: &str) -> RunRequest {
    RunRequest {
        prompt: prompt.into(),
        harness: None,
        model: None,
        reasoning: None,
        model_options: Default::default(),
        cwd: "/tmp".into(),
        sandbox: SandboxLevel::WorkspaceWrite,
        auto_approve: true,
        attachments: Vec::new(),
        pending_attachments: Vec::new(),
        resume: None,
        worktree: None,
    }
}

/// Send the engine's log to the test's captured output, so a failing test
/// prints what the engine warned about on the way. Warnings and errors by
/// default; `CYPHER_TEST_LOG=debug` (any `tracing` filter) shows more.
fn log_to_test_output() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let filter = std::env::var("CYPHER_TEST_LOG").unwrap_or_else(|_| "warn".into());
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_test_writer()
            .try_init();
    });
}

/// What every test engine gets on top of a production assembly:
///
/// - its log in the test's output;
/// - worktrees beside its own data, where a production engine makes them in
///   `~/.cypher/worktrees`, the user's real ones;
/// - no memory pass started by the clock. A test that ran during a store's
///   consolidation hour otherwise got passes over the chats it had just
///   made, through its own harness. A pass a test requests still runs.
pub fn test_engine(assemble: impl FnOnce() -> Result<EngineCore, EngineError>) -> EngineCore {
    log_to_test_output();
    let core = assemble().expect("engine core assembles");
    core.repos
        .set_worktrees_root(core.repos.data_dir().join("worktrees"));
    core.memory.hold_nightly_passes(true);
    core
}

/// Assemble an engine at `dir` with `harnesses` registered.
pub fn assemble_with(
    dir: &Path,
    default: HarnessId,
    harnesses: Vec<Arc<dyn Harness>>,
) -> EngineCore {
    let registry = HarnessRegistry::new();
    for harness in harnesses {
        registry.register(harness);
    }
    test_engine(|| EngineCore::assemble(dir, Arc::new(registry), default, None))
}

/// An engine at `dir` with no harnesses registered (default `Mock`), for
/// tests that exercise repos, diffs, terminals or sync rather than runs.
pub fn assemble_mock(dir: &Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    test_engine(|| {
        EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
    })
}

/// An engine at `dir` whose device id is pinned to `device_id` — the
/// two-engine tests tell their devices apart by it.
pub fn assemble_device(dir: &Path, device_id: &str, registry: Arc<HarnessRegistry>) -> EngineCore {
    std::fs::create_dir_all(dir).expect("create data dir");
    std::fs::write(dir.join("device-id"), device_id).expect("write device id");
    test_engine(|| EngineCore::assemble(dir, registry, HarnessId::Mock, None))
}

/// Assemble one resolved profile with the production harness registry (Pi
/// sessions under the profile's store).
pub fn assemble_profile(profile: EngineProfile) -> EngineCore {
    let pi_sessions = profile.store_root().join("agent-sessions");
    test_engine(|| {
        EngineCore::assemble_with_profile(
            profile,
            Arc::new(default_registry(pi_sessions)),
            HarnessId::Mock,
            None,
        )
    })
}

/// An engine at `dir` whose only (and default) harness is `harness`.
pub fn engine_at(dir: &Path, harness: impl Harness + 'static) -> EngineCore {
    let id = harness.id();
    assemble_with(dir, id, vec![Arc::new(harness)])
}

/// An engine in its own temp dir (kept alive by the rig).
pub struct Rig {
    pub core: EngineCore,
    pub dir: tempfile::TempDir,
}

/// A rig around [`feed_harness`], with the feed's sender.
pub struct FeedRig {
    pub core: EngineCore,
    pub feed: mpsc::UnboundedSender<AgentEvent>,
    pub dir: tempfile::TempDir,
}

pub fn feed_rig(main_prompt: &str, confirm_steers: bool) -> FeedRig {
    let (harness, feed) = feed_harness(main_prompt, confirm_steers);
    let Rig { core, dir } = rig(harness);
    FeedRig { core, feed, dir }
}

/// One-harness rig whose default harness is that harness.
pub fn rig(harness: impl Harness + 'static) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let core = engine_at(dir.path(), harness);
    Rig { core, dir }
}

/// How long a wait may take before it fails. A wait returns the moment its
/// condition holds, so the budget only bounds a failure: it is sized for a
/// loaded CI runner, not for how long the step takes.
pub const WAIT_BUDGET: Duration = Duration::from_secs(30);

/// Poll `predicate` until it holds, for [`WAIT_BUDGET`] at most. When the
/// condition is about a value, prefer [`wait_until`]/[`wait_eq`]: a failure
/// then shows the value it last saw.
pub async fn wait_for(predicate: impl FnMut() -> bool, what: &str) {
    wait_for_within(predicate, what, WAIT_BUDGET).await;
}

pub async fn wait_for_within(mut predicate: impl FnMut() -> bool, what: &str, budget: Duration) {
    let started = tokio::time::Instant::now();
    while !predicate() {
        assert!(
            started.elapsed() < budget,
            "timed out after {:?} waiting for {what}",
            started.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Poll `probe` until it yields a value, for [`WAIT_BUDGET`] at most.
pub async fn wait_for_some<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let started = tokio::time::Instant::now();
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(
            started.elapsed() < WAIT_BUDGET,
            "timed out after {:?} waiting for {what} (the probe never yielded a value)",
            started.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Poll async `probe` until its value satisfies `done`, for [`WAIT_BUDGET`] at
/// most, and return that value. A timeout reports the last value seen, so a
/// CI failure says what state the system was in.
pub async fn wait_until_async<T, Fut>(
    what: &str,
    mut probe: impl FnMut() -> Fut,
    mut done: impl FnMut(&T) -> bool,
) -> T
where
    T: std::fmt::Debug,
    Fut: std::future::Future<Output = T>,
{
    let started = tokio::time::Instant::now();
    loop {
        let value = probe().await;
        if done(&value) {
            return value;
        }
        assert!(
            started.elapsed() < WAIT_BUDGET,
            "timed out after {:?} waiting for {what}; last value: {value:#?}",
            started.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Poll `probe` until its value satisfies `done`, for [`WAIT_BUDGET`] at
/// most, and return that value. A timeout reports the last value seen, so a
/// CI failure says what state the system was in.
pub async fn wait_until<T: std::fmt::Debug>(
    what: &str,
    mut probe: impl FnMut() -> T,
    done: impl FnMut(&T) -> bool,
) -> T {
    wait_until_async(what, || std::future::ready(probe()), done).await
}

/// `future`, failing after [`WAIT_BUDGET`] with `what`: for a wait that is
/// an event (a stream's item, a task's end, a watch's change) rather than a
/// state to poll. Tests used to carry their own 5 s `timeout`s here, which a
/// loaded machine crossed (a headless engine took 4.1 s to listen).
pub async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    match tokio::time::timeout(WAIT_BUDGET, future).await {
        Ok(value) => value,
        Err(_) => panic!("timed out after {WAIT_BUDGET:?} waiting for {what}"),
    }
}

/// An IPC client of the engine listening on `socket`, once it accepts one.
pub async fn connect_ipc(socket: &std::path::Path) -> cypher_rpc::RpcClient {
    within("the engine's IPC to accept a client", async {
        loop {
            if let Ok(client) = cypher_rpc::connect_local(socket).await {
                return client;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
}

/// Wait until `probe()` equals `expected` (see [`wait_until`]): the
/// assertion itself is the condition, never a proxy written earlier.
pub async fn wait_eq<T: std::fmt::Debug + PartialEq>(
    what: &str,
    probe: impl FnMut() -> T,
    expected: T,
) {
    wait_until(what, probe, |value| *value == expected).await;
}

/// One bot tool call from `chat_id`, as the bot tools extension makes it;
/// the text the tool answers with.
pub async fn bot_tool(
    core: &EngineCore,
    chat_id: &str,
    name: &str,
    args: serde_json::Value,
) -> String {
    let reply = cypher_rpc::memory_client(core.rpc_service())
        .call(
            cypher_rpc::methods::BOT_TOOL,
            serde_json::json!({ "chatId": chat_id, "tool": name, "args": args }),
        )
        .await
        .expect("BotTool answers");
    reply["text"].as_str().expect("text").to_string()
}

/// One `Mutate` op, as an owner's device sends it.
pub async fn mutate(core: &EngineCore, op: serde_json::Value) {
    cypher_rpc::memory_client(core.rpc_service())
        .call(cypher_rpc::methods::MUTATE, op)
        .await
        .expect("Mutate");
}

/// Tolerant transcript read: a snapshot mid-segment-write deserializes with
/// fields missing — treat that instant as "not yet" (empty).
pub fn entries(core: &EngineCore, chat: &str) -> Vec<SessionMessageEntry> {
    core.doc_host
        .open(chat)
        .ok()
        .and_then(|h| h.doc().read_entries().ok())
        .unwrap_or_default()
}

pub fn complete_assistant_count(core: &EngineCore, chat: &str) -> usize {
    entries(core, chat)
        .iter()
        .filter(|e| e.role == MessageRole::Assistant && e.status == Some(MessageStatus::Complete))
        .count()
}

/// Every command in the chat's ledger as `(id, status, resolution)`.
pub fn command_statuses(
    core: &EngineCore,
    chat: &str,
) -> Vec<(String, SessionCommandStatus, Option<String>)> {
    core.doc_host
        .open(chat)
        .ok()
        .and_then(|h| h.doc().read_commands().ok())
        .unwrap_or_default()
        .into_iter()
        .map(|c| (c.id, c.status, c.resolution))
        .collect()
}

pub fn status(core: &EngineCore, chat: &str) -> Option<SessionStatus> {
    core.sessions.session_status(chat).map(|s| s.status)
}

/// A one-text-part transcript entry (no comments, not a continuation).
pub fn message_entry(
    id: &str,
    role: MessageRole,
    text: &str,
    device_id: &str,
    status: Option<MessageStatus>,
) -> SessionMessageEntry {
    SessionMessageEntry {
        id: id.into(),
        role,
        parts: vec![MessagePart::Text {
            id: "t0".into(),
            text: text.into(),
            agent_text: None,
        }],
        created_at: 1,
        device_id: device_id.into(),
        status,
        continuation_of: None,
        completed_at: None,
        comments: Vec::new(),
        models: Vec::new(),
        turn_changes: None,
        recovery: None,
    }
}

/// Run git in `cwd` under a fixed test identity, panicking with its stderr
/// on failure; returns trimmed stdout.
pub async fn git(cwd: &Path, args: &[&str]) -> String {
    let output = tokio::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .output()
        .await
        .expect("git spawns");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Init a repo at `dir` on `main` with one committed file `a.txt`.
pub async fn init_repo(dir: &Path, a_txt: &str) {
    std::fs::create_dir_all(dir).expect("repo dir");
    git(dir, &["init", "-b", "main"]).await;
    std::fs::write(dir.join("a.txt"), a_txt).expect("write a.txt");
    git(dir, &["add", "."]).await;
    git(dir, &["commit", "-m", "initial"]).await;
}
