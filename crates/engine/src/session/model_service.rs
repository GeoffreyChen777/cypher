//! The background model service: one long-lived Node process of the Runtime
//! (`pi-runtime/model-service.mjs`) that answers the engine's helper
//! completions — progress readings, automatic titles, Context recovery's
//! summaries, the handoff summary — as plain text, instead of a whole agent
//! process per request.
//!
//! Lifecycle (docs/design/runtimes.md §15.18):
//! - spawned lazily by the first request, in a process group of its own,
//!   `kill_on_drop`; its stdin is the request channel, so the process also
//!   ends by itself when the engine goes (stdin closes), crash included;
//! - many requests in flight at once, each with an id; answers come back in
//!   the order they finish;
//! - a process that exits (a crash, a broken pipe) fails the requests it held
//!   and is started again by the next request;
//! - after [`IDLE_AFTER`] with nothing in flight it is stopped, and started
//!   again by the next request;
//! - dropping the service (the engine's registry) kills the group.
//!
//! Nothing secret crosses this channel: requests carry a model id and text,
//! the service reads credentials from the agent dir itself, and its answers'
//! errors are generic. Every failure is the caller's silent skip.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::util::lock;

/// How long the process stays up with nothing to do.
pub const IDLE_AFTER: Duration = Duration::from_secs(10 * 60);

/// The service's file in a Runtime (absent before Runtime 1.5.2.8).
pub const ENTRY: &str = "model-service.mjs";

/// Why a completion did not come back. The caller skips (or, when the
/// service is not there at all, runs the request the old way).
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    /// No Runtime, or one without the service.
    #[error("the model service is not in this Runtime")]
    Unavailable,
    #[error("the model service could not start: {0}")]
    Spawn(std::io::Error),
    #[error("the model service ended before answering")]
    Ended,
    #[error("the model service did not answer within {0:?}")]
    TimedOut(Duration),
    #[error("the model service answered: {0}")]
    Failed(String),
}

/// One completion.
#[derive(Debug, Clone)]
pub struct Completion {
    /// `provider/model`; `claude-bridge/<id>` for the Claude subscription.
    pub model: String,
    pub system: String,
    pub prompt: String,
    /// `Some("minimal")` asks for the least thinking the model has; `None`
    /// keeps the model's default.
    pub reasoning: Option<&'static str>,
    pub timeout: Duration,
}

/// Builds the service's command, or `None` when it is not available now
/// (checked at every start, so a Runtime installed later is picked up).
pub type Launcher = Arc<dyn Fn() -> Option<Command> + Send + Sync>;

type Answer = Result<String, String>;
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Answer>>>>;

struct Process {
    generation: u64,
    child: Child,
    stdin: ChildStdin,
    pending: Pending,
    /// Set by the reader when stdout ends.
    ended: Arc<AtomicBool>,
    last_used: Arc<Mutex<Instant>>,
}

impl Process {
    fn alive(&mut self) -> bool {
        !self.ended.load(Ordering::SeqCst) && matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // The group, so nothing the service started (an Agent SDK query's
        // Claude Code process) outlives it; `kill_on_drop` covers the leader.
        #[cfg(unix)]
        if let Some(pid) = self.child.id().and_then(|pid| i32::try_from(pid).ok()) {
            // SAFETY: killpg only sends a signal to the group the child leads.
            unsafe {
                libc::killpg(pid, libc::SIGKILL);
            }
        }
        let _ = self.child.start_kill();
    }
}

struct Inner {
    launcher: Launcher,
    idle_after: Duration,
    state: tokio::sync::Mutex<Option<Process>>,
    next_id: AtomicU64,
    generations: AtomicU64,
}

/// The engine's handle on the service (cheap to clone).
#[derive(Clone)]
pub struct ModelService {
    inner: Arc<Inner>,
}

impl ModelService {
    pub fn new(launcher: Launcher) -> Self {
        Self::with_idle(launcher, IDLE_AFTER)
    }

    /// Test seam: a shorter idle shutdown.
    pub fn with_idle(launcher: Launcher, idle_after: Duration) -> Self {
        Self {
            inner: Arc::new(Inner {
                launcher,
                idle_after,
                state: tokio::sync::Mutex::new(None),
                next_id: AtomicU64::new(1),
                generations: AtomicU64::new(0),
            }),
        }
    }

    /// The service of a Runtime: `<current>/bin/node <current>/model-service.mjs`
    /// over the Runtime's agent dir. Unavailable until a Runtime that ships
    /// [`ENTRY`] is installed.
    pub fn for_runtime(paths: &crate::pi::runtime::PiRuntimePaths) -> Self {
        let paths = paths.clone();
        Self::new(Arc::new(move || {
            let entry = paths.current.join(ENTRY);
            let node = paths.current.join("bin").join("node");
            if !entry.is_file() || !node.is_file() {
                return None;
            }
            let mut cmd = Command::new(node);
            cmd.arg(entry)
                .env("PI_CODING_AGENT_DIR", &paths.agent_dir)
                .env("PI_PACKAGE_DIR", &paths.package_dir)
                .current_dir(&paths.root);
            // Nothing of the engine's own agent context leaks in.
            for key in [
                "CYPHER_CHAT_ID",
                "CYPHER_TASK_ID",
                "CYPHER_ENGINE_SOCKET",
                "CYPHER_SUBAGENT_BRIDGE",
                "CYPHER_ENGINE_WS_URL",
                "CYPHER_PI_RUNTIME_STAGE",
            ] {
                cmd.env_remove(key);
            }
            Some(cmd)
        }))
    }

    /// How many processes this service has started (tests, measurements).
    pub fn starts(&self) -> u64 {
        self.inner.generations.load(Ordering::SeqCst)
    }

    /// The running process's pid, if one is up (tests, measurements).
    pub async fn pid(&self) -> Option<u32> {
        let mut state = self.inner.state.lock().await;
        let process = state.as_mut()?;
        if process.alive() {
            process.child.id()
        } else {
            None
        }
    }

    /// Ask for one completion.
    pub async fn complete(&self, completion: Completion) -> Result<String, ServiceError> {
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let line = serde_json::json!({
            "id": id.to_string(),
            "model": completion.model,
            "system": completion.system,
            "prompt": completion.prompt,
            "reasoning": completion.reasoning,
            "timeoutMs": u64::try_from(completion.timeout.as_millis()).unwrap_or(u64::MAX),
        })
        .to_string()
            + "\n";
        let (rx, pending, last_used) = {
            let mut state = self.inner.state.lock().await;
            if state.as_mut().is_some_and(|p| !p.alive()) {
                tracing::debug!("model service ended; starting it again");
                *state = None;
            }
            if state.is_none() {
                *state = Some(self.start()?);
            }
            let process = state.as_mut().expect("started above");
            let (tx, rx) = oneshot::channel();
            lock(&process.pending).insert(id, tx);
            *lock(&process.last_used) = Instant::now();
            if let Err(err) = process.stdin.write_all(line.as_bytes()).await {
                tracing::debug!(error = %err, "model service request not delivered");
                lock(&process.pending).remove(&id);
                *state = None; // a broken pipe: the next request starts it again
                return Err(ServiceError::Ended);
            }
            (rx, process.pending.clone(), process.last_used.clone())
        };
        let outcome = tokio::time::timeout(completion.timeout, rx).await;
        *lock(&last_used) = Instant::now();
        match outcome {
            Ok(Ok(Ok(text))) => Ok(text),
            Ok(Ok(Err(error))) => Err(ServiceError::Failed(error)),
            Ok(Err(_)) => Err(ServiceError::Ended),
            Err(_) => {
                lock(&pending).remove(&id);
                Err(ServiceError::TimedOut(completion.timeout))
            }
        }
    }

    fn start(&self) -> Result<Process, ServiceError> {
        let mut cmd = (self.inner.launcher)().ok_or(ServiceError::Unavailable)?;
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = cmd.spawn().map_err(ServiceError::Spawn)?;
        let generation = self.inner.generations.fetch_add(1, Ordering::SeqCst) + 1;
        tracing::info!(pid = ?child.id(), generation, "model service started");
        let stdin = child.stdin.take().ok_or(ServiceError::Ended)?;
        let stdout = child.stdout.take().ok_or(ServiceError::Ended)?;
        let pending: Pending = Arc::default();
        let ended = Arc::new(AtomicBool::new(false));
        let last_used = Arc::new(Mutex::new(Instant::now()));
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let line: String = line.chars().take(300).collect();
                    tracing::debug!(%line, "model service stderr");
                }
            });
        }
        {
            let pending = pending.clone();
            let ended = ended.clone();
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Some((id, answer)) = parse_answer(&line) else {
                        tracing::debug!("model service wrote an unreadable line");
                        continue;
                    };
                    if let Some(tx) = lock(&pending).remove(&id) {
                        let _ = tx.send(answer);
                    }
                }
                ended.store(true, Ordering::SeqCst);
                // Dropping the senders fails every request still waiting.
                lock(&pending).clear();
                tracing::debug!(generation, "model service output ended");
            });
        }
        self.watch_idle(generation, pending.clone(), last_used.clone());
        Ok(Process {
            generation,
            child,
            stdin,
            pending,
            ended,
            last_used,
        })
    }

    /// Stop process `generation` once it has been idle for `idle_after`.
    fn watch_idle(&self, generation: u64, pending: Pending, last_used: Arc<Mutex<Instant>>) {
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let idle_after = self.inner.idle_after;
        tokio::spawn(async move {
            let mut due = *lock(&last_used) + idle_after;
            loop {
                tokio::time::sleep_until(due).await;
                let Some(inner) = weak.upgrade() else { return };
                let mut state = inner.state.lock().await;
                let Some(process) = state.as_mut().filter(|p| p.generation == generation) else {
                    return; // replaced or already stopped
                };
                let used = *lock(&last_used);
                if lock(&pending).is_empty() && used.elapsed() >= idle_after {
                    tracing::info!(pid = ?process.child.id(), generation, "model service idle; stopping it");
                    *state = None;
                    return;
                }
                // Busy, or used since: look again when it could next be idle,
                // and no sooner than a slice of the idle time from now.
                due = (used + idle_after).max(Instant::now() + idle_after / 4);
            }
        });
    }
}

fn parse_answer(line: &str) -> Option<(u64, Answer)> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let id = match value.get("id")? {
        serde_json::Value::String(s) => s.parse().ok()?,
        serde_json::Value::Number(n) => n.as_u64()?,
        _ => return None,
    };
    let answer = if value.get("ok").and_then(|ok| ok.as_bool()) == Some(true) {
        Ok(value
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
            .to_owned())
    } else {
        Err(value
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("the request failed")
            .chars()
            .take(200)
            .collect())
    };
    Some((id, answer))
}

/// A launcher for a fixed program (tests and measurements).
pub fn launcher(program: PathBuf, args: Vec<String>) -> Launcher {
    Arc::new(move || {
        let mut cmd = Command::new(&program);
        cmd.args(&args);
        Some(cmd)
    })
}

/// A service over the Runtime's real `model-service.mjs` protocol code with a
/// fake model runtime (tests): it answers `<provider>/<model>|<reasoning>|<prompt>`,
/// or for a progress prompt (`<agent_activity>`) a reading whose `current`
/// is the model; a prompt `crash` exits the process, `sleep <ms> …` waits
/// first. Each start appends `start <pid>` to `log`.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;

    const ENTRY: &str = r#"
import { appendFileSync } from "node:fs";
const { createService, serve } = await import(process.env.FAKE_SERVICE_MODULE);
appendFileSync(process.env.FAKE_SERVICE_LOG, `start ${process.pid}\n`);
const seen = new Map();
const answer = async (model, reasoning, prompt) => {
  if (prompt.startsWith("crash")) process.exit(3);
  const wait = /^sleep (\d+)/.exec(prompt);
  if (wait) await new Promise((resolve) => setTimeout(resolve, Number(wait[1])));
  const count = (seen.get(model) ?? 0) + 1;
  seen.set(model, count);
  if (model.endsWith("/broken")) {
    return { stopReason: "error", content: [] };
  }
  if (model.endsWith("/flaky") && count === 1) {
    return { stopReason: "error", content: [] };
  }
  if (model.endsWith("/unreadable")) {
    return { stopReason: "stop", content: [{ type: "text", text: "not json at all" }] };
  }
  const text = prompt.includes("<agent_activity>")
    ? JSON.stringify({ percent: 40, current: model, next: [] })
    : `${model}|${reasoning ?? "-"}|${prompt}`;
  return { stopReason: "stop", content: [{ type: "text", text }] };
};
const service = createService({
  registry: async () => ({
    find: (provider, id) => (id === "missing" ? null : { provider, id, reasoning: true }),
    streamSimple: (model, context, options) => ({
      result: () => answer(`${model.provider}/${model.id}`, options.reasoning, context.messages[0].content),
    }),
  }),
  sdkStream: (model, context) => ({
    result: () => answer(`claude-bridge/${model}`, "sdk", context.messages[0].content),
  }),
  write: (message) => process.stdout.write(JSON.stringify(message) + "\n"),
});
serve(service, process.stdin, () => process.exit(0));
"#;

    pub(crate) struct Fake {
        pub service: ModelService,
        pub log: PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Fake {
        /// Process starts so far, from the fake's own log.
        pub fn starts(&self) -> usize {
            std::fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .filter(|line| line.starts_with("start "))
                .count()
        }

        /// The pid of each process started so far, oldest first.
        pub fn pids(&self) -> Vec<u32> {
            std::fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| line.strip_prefix("start ")?.trim().parse().ok())
                .collect()
        }
    }

    pub(crate) fn service(idle_after: Duration) -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("fake-model-service.mjs");
        std::fs::write(&entry, ENTRY).unwrap();
        let log = dir.path().join("starts.log");
        let module = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../pi-runtime/model-service.mjs")
            .canonicalize()
            .unwrap();
        let module = format!("file://{}", module.display());
        let launch_log = log.clone();
        let service = ModelService::with_idle(
            Arc::new(move || {
                let mut cmd = Command::new("node");
                cmd.arg(&entry)
                    .env("FAKE_SERVICE_MODULE", &module)
                    .env("FAKE_SERVICE_LOG", &launch_log);
                Some(cmd)
            }),
            idle_after,
        );
        Fake {
            service,
            log,
            _dir: dir,
        }
    }

    pub(crate) fn completion(model: &str, prompt: &str) -> Completion {
        Completion {
            model: model.into(),
            system: String::new(),
            prompt: prompt.into(),
            reasoning: Some("minimal"),
            timeout: Duration::from_secs(30),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{completion, service};
    use super::*;

    /// Whether `pid` is gone (or only a zombie waiting to be reaped).
    fn gone(pid: u32) -> bool {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&out.stdout);
        stat.trim().is_empty() || stat.trim_start().starts_with('Z')
    }

    async fn until(what: &str, mut check: impl AsyncFnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !check().await {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn one_process_answers_many_requests_in_flight_at_once() {
        let fake = service(IDLE_AFTER);
        // Slower requests first, so the answers come back out of order.
        let asks = (0..12).map(|i| {
            let service = fake.service.clone();
            async move {
                let prompt = format!("sleep {} #{i}", 300 - i * 20);
                let text = service
                    .complete(completion("fake/mini", &prompt))
                    .await
                    .unwrap();
                assert_eq!(text, format!("fake/mini|minimal|{prompt}"));
            }
        });
        futures::future::join_all(asks).await;
        for i in 0..5 {
            let prompt = format!("reading {i}");
            assert_eq!(
                fake.service
                    .complete(completion("claude-bridge/claude-haiku-4-5", &prompt))
                    .await
                    .unwrap(),
                format!("claude-bridge/claude-haiku-4-5|sdk|{prompt}")
            );
        }
        assert_eq!(fake.service.starts(), 1);
        assert_eq!(fake.starts(), 1);
    }

    #[tokio::test]
    async fn a_crashed_process_fails_its_requests_and_the_next_one_starts_it_again() {
        let fake = service(IDLE_AFTER);
        assert!(
            fake.service
                .complete(completion("fake/m", "first"))
                .await
                .is_ok()
        );
        let first = fake.service.pid().await.unwrap();
        // One in flight when it dies: both fail, neither hangs.
        let slow = fake
            .service
            .complete(completion("fake/m", "sleep 5000 slow"));
        let crash = fake.service.complete(completion("fake/m", "crash"));
        let (slow, crash) = tokio::join!(slow, crash);
        assert!(matches!(slow, Err(ServiceError::Ended)), "{slow:?}");
        assert!(matches!(crash, Err(ServiceError::Ended)), "{crash:?}");
        assert_eq!(
            fake.service
                .complete(completion("fake/m", "again"))
                .await
                .unwrap(),
            "fake/m|minimal|again"
        );
        assert_eq!(fake.service.starts(), 2);
        assert_ne!(fake.service.pid().await, Some(first));
    }

    #[tokio::test]
    async fn an_idle_process_stops_and_the_next_request_starts_it_again() {
        let fake = service(Duration::from_millis(300));
        // A request in flight keeps it up past the idle time: one process
        // answers a request three idle times long. (Reading the pid after a
        // request instead raced the idle stop itself on a loaded machine.)
        let long = fake
            .service
            .complete(completion("fake/m", "sleep 900 long"))
            .await;
        assert!(long.is_ok(), "{long:?}");
        assert_eq!(fake.service.starts(), 1);
        let first = fake.pids()[0];
        until("the idle stop", async || fake.service.pid().await.is_none()).await;
        until("the stopped process to go", async || gone(first)).await;
        fake.service
            .complete(completion("fake/m", "two"))
            .await
            .unwrap();
        assert_eq!(fake.service.starts(), 2);
    }

    #[tokio::test]
    async fn dropping_the_service_kills_its_process() {
        let fake = service(IDLE_AFTER);
        fake.service
            .complete(completion("fake/m", "one"))
            .await
            .unwrap();
        let pid = fake.service.pid().await.unwrap();
        drop(fake);
        until("the process to go", async || gone(pid)).await;
    }

    #[tokio::test]
    async fn without_a_runtime_service_it_is_unavailable_and_starts_nothing() {
        let service = ModelService::new(Arc::new(|| None));
        let outcome = service.complete(completion("fake/m", "x")).await;
        assert!(
            matches!(outcome, Err(ServiceError::Unavailable)),
            "{outcome:?}"
        );
        assert_eq!(service.starts(), 0);
    }

    #[tokio::test]
    async fn a_request_past_its_timeout_is_given_up_without_ending_the_process() {
        let fake = service(IDLE_AFTER);
        let mut slow = completion("fake/m", "sleep 2000 slow");
        slow.timeout = Duration::from_millis(200);
        let outcome = fake.service.complete(slow).await;
        assert!(
            matches!(outcome, Err(ServiceError::TimedOut(_))),
            "{outcome:?}"
        );
        assert_eq!(
            fake.service
                .complete(completion("fake/m", "next"))
                .await
                .unwrap(),
            "fake/m|minimal|next"
        );
        assert_eq!(fake.service.starts(), 1);
    }

    #[test]
    fn answers_parse_by_id_with_string_or_number_ids() {
        assert_eq!(
            parse_answer(r#"{"id":"7","ok":true,"text":"hi"}"#),
            Some((7, Ok("hi".into())))
        );
        assert_eq!(
            parse_answer(r#"{"id":8,"ok":false,"error":"unknown model"}"#),
            Some((8, Err("unknown model".into())))
        );
        assert_eq!(parse_answer(r#"{"id":null,"ok":false}"#), None);
        assert_eq!(parse_answer("not json"), None);
    }
}
