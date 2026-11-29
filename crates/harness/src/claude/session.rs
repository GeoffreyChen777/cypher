//! One driver process for one chat run: handshake, the event loop, and the
//! teardown (close → SIGTERM → SIGKILL of the group, then the pid-file
//! sweep). The run's lifecycle is the Pi harness's: one run spans many
//! turns while the chat's mailbox lives; each turn ends with the driver's
//! Done and parks; an interrupt or an errored turn ends the run; a closed
//! mailbox while parked writes `close` (D9).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use cypher_proto::{AgentEvent, DoneStatus, RunRequest};

use super::wire::{
    self, DriverFrame, StartConfig, WIRE_MAJOR, answer_frame, close_frame, interrupt_frame,
    send_frame,
};
use crate::process::{StderrTail, crash_message};
use crate::{HarnessError, RunControls, SteerMessage};

const AGENT_NAME: &str = "Claude runtime driver";

/// Minimum gap between forwarded ToolProgress events of one tool call (the
/// Pi harness's `PROGRESS_THROTTLE`; the first always forwards).
const PROGRESS_THROTTLE: Duration = Duration::from_millis(500);

type InputFn = Arc<
    Box<
        dyn Fn(
                Vec<cypher_proto::UserInputQuestion>,
            ) -> tokio::sync::oneshot::Receiver<Vec<cypher_proto::UserInputAnswer>>
            + Send
            + Sync,
    >,
>;

pub(super) type Live = Arc<Mutex<HashMap<String, (u64, mpsc::UnboundedSender<Value>)>>>;

pub(super) struct Session {
    pub child: Child,
    pub tail: StderrTail,
    /// The stderr reader: a crash message waits for it, so the tail holds
    /// the driver's last words (stdout's EOF can overtake them).
    pub stderr_reader: Option<JoinHandle<()>>,
    pub event_tx: mpsc::Sender<Result<AgentEvent, HarnessError>>,
    pub controls: RunControls,
    pub request: RunRequest,
    pub start: StartConfig,
    pub interrupt_grace: Duration,
    pub kill_grace: Duration,
    pub close_grace: Duration,
    pub handshake_timeout: Duration,
    pub pid_file: PathBuf,
    pub live: Live,
    pub live_token: u64,
}

/// Stdin writer: one task owns the pipe, so frames never interleave.
fn spawn_writer(mut stdin: ChildStdin) -> (mpsc::UnboundedSender<Value>, JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    let task = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            let mut line = frame.to_string();
            line.push('\n');
            if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                break;
            }
        }
    });
    (tx, task)
}

#[cfg(unix)]
fn signal_group(pgid: u32, signal: libc::c_int) {
    // SAFETY: kill(2) on the negative pid of the group we spawned.
    unsafe {
        libc::kill(-(pgid as libc::pid_t), signal);
    }
}

async fn emit(tx: &mpsc::Sender<Result<AgentEvent, HarnessError>>, event: AgentEvent) -> bool {
    tx.send(Ok(event)).await.is_ok()
}

fn done(status: DoneStatus, error: Option<String>, session_id: Option<String>) -> AgentEvent {
    AgentEvent::Done {
        status,
        result: None,
        error,
        session_id,
    }
}

enum Flow {
    Continue,
    Break,
}

enum Handshake {
    Ready,
    Failed(String),
    Interrupted,
}

struct Run {
    event_tx: mpsc::Sender<Result<AgentEvent, HarnessError>>,
    control: mpsc::UnboundedSender<Value>,
    request_input: InputFn,
    /// The CC session id: the resume id until the driver reports its own.
    session_id: Option<String>,
    started: bool,
    in_turn: bool,
    steering_open: bool,
    interrupted: bool,
    /// The run owes no Done: the last turn's arrived, or the consumer left.
    done_sent: bool,
    asks: HashMap<String, JoinHandle<()>>,
    progress_last: HashMap<String, Instant>,
    progress_ended: HashSet<String>,
    escalation: Option<JoinHandle<()>>,
    pgid: Option<u32>,
    interrupt_grace: Duration,
    kill_grace: Duration,
}

impl Run {
    async fn on_line(&mut self, line: &str) -> Flow {
        if line.trim().is_empty() {
            return Flow::Continue;
        }
        match wire::decode_line(line) {
            Ok(DriverFrame::Event(event)) => self.on_event(*event).await,
            Ok(DriverFrame::PolicyAsk {
                request_id,
                questions,
                timeout_ms,
            }) => {
                self.on_ask(request_id, questions, timeout_ms);
                Flow::Continue
            }
            Ok(DriverFrame::AskWithdrawn { request_id }) => {
                // Dropping the receiver makes the engine emit InputResolved;
                // the driver ignores a late answer for the id anyway.
                if let Some(task) = self.asks.remove(&request_id) {
                    task.abort();
                }
                Flow::Continue
            }
            Ok(DriverFrame::Reaped(groups)) => {
                tracing::info!(%groups, "Claude driver reaped process groups");
                Flow::Continue
            }
            Ok(DriverFrame::Ready { .. }) => {
                tracing::warn!("Claude driver sent a second ready frame; ignored");
                Flow::Continue
            }
            Ok(DriverFrame::Unknown(kind)) => {
                tracing::debug!(%kind, "unknown Claude driver frame; ignored");
                Flow::Continue
            }
            Err(wire::BadFrame(message)) => {
                tracing::warn!(%message, "Claude driver protocol error");
                let message = format!("Claude runtime protocol error: {message}");
                if emit(&self.event_tx, AgentEvent::Error { message }).await {
                    Flow::Continue
                } else {
                    Flow::Break
                }
            }
        }
    }

    async fn on_event(&mut self, event: AgentEvent) -> Flow {
        let event = match event {
            AgentEvent::SessionStarted { .. } => {
                self.started = true;
                if let AgentEvent::SessionStarted { session_id, .. } = &event
                    && !session_id.is_empty()
                {
                    self.session_id = Some(session_id.clone());
                }
                event
            }
            AgentEvent::ToolProgress { id, output } => {
                if self.progress_ended.contains(&id) {
                    return Flow::Continue;
                }
                let now = Instant::now();
                let due = self
                    .progress_last
                    .get(&id)
                    .is_none_or(|last| now.duration_since(*last) >= PROGRESS_THROTTLE);
                if !due {
                    return Flow::Continue;
                }
                self.progress_last.insert(id.clone(), now);
                AgentEvent::ToolProgress {
                    id,
                    output: crate::cap_text(&output, crate::OUTPUT_CAP),
                }
            }
            AgentEvent::ToolResult {
                id,
                is_error,
                output,
                diff,
                permission,
            } => {
                self.progress_last.remove(&id);
                self.progress_ended.insert(id.clone());
                AgentEvent::ToolResult {
                    id,
                    is_error,
                    output: output.map(|text| crate::cap_text(&text, crate::OUTPUT_CAP)),
                    diff,
                    permission,
                }
            }
            AgentEvent::Done {
                status,
                result,
                error,
                session_id,
            } => {
                // A turn the driver answers itself (`/fast` before Claude Code
                // has started a session) is answered: no handshake to wait for.
                self.started = true;
                if let Some(id) = session_id.as_ref().filter(|id| !id.is_empty()) {
                    self.session_id = Some(id.clone());
                }
                // An interrupt that raced a turn finishing anyway keeps the
                // turn's own status; either way the run ends below.
                self.in_turn = false;
                self.done_sent = true;
                if let Some(task) = self.escalation.take() {
                    task.abort();
                }
                let ends =
                    self.interrupted || status != DoneStatus::Completed || !self.steering_open;
                let sent = emit(
                    &self.event_tx,
                    AgentEvent::Done {
                        status,
                        result,
                        error,
                        session_id: session_id.or_else(|| self.session_id.clone()),
                    },
                )
                .await;
                return if sent && !ends {
                    Flow::Continue
                } else {
                    Flow::Break
                };
            }
            other => other,
        };
        if emit(&self.event_tx, event).await {
            Flow::Continue
        } else {
            Flow::Break
        }
    }

    fn on_ask(
        &mut self,
        request_id: String,
        questions: Vec<cypher_proto::UserInputQuestion>,
        timeout_ms: Option<u64>,
    ) {
        let receiver = (self.request_input)(questions);
        let control = self.control.clone();
        let id = request_id.clone();
        let task = tokio::spawn(async move {
            let answers = match timeout_ms {
                Some(ms) => tokio::time::timeout(Duration::from_millis(ms), receiver)
                    .await
                    .ok()
                    .and_then(Result::ok),
                None => receiver.await.ok(),
            };
            // A dropped/timed-out dialog answers as cancelled (`[]`).
            let _ = control.send(answer_frame(&id, &answers.unwrap_or_default()));
        });
        if let Some(old) = self.asks.insert(request_id, task) {
            old.abort();
        }
    }

    fn on_steer(&mut self, message: SteerMessage) {
        let uuid = message
            .message_id
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let _ = self
            .control
            .send(send_frame(&uuid, &message.prompt, &message.attachments));
        // Parked: this send opens the next turn (the driver emits Steered
        // when CC starts it). Mid-turn: a steer the turn folds.
        self.in_turn = true;
        self.done_sent = false;
    }

    fn on_interrupt(&mut self) -> Flow {
        self.interrupted = true;
        if !self.in_turn {
            return Flow::Break;
        }
        let _ = self.control.send(interrupt_frame());
        // The driver answers with Done {interrupted} (its own 5 s fallback
        // included); if it doesn't, the group is signalled.
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            let (interrupt_grace, kill_grace) = (self.interrupt_grace, self.kill_grace);
            self.escalation = Some(tokio::spawn(async move {
                tokio::time::sleep(interrupt_grace).await;
                signal_group(pgid, libc::SIGTERM);
                tokio::time::sleep(kill_grace).await;
                signal_group(pgid, libc::SIGKILL);
            }));
        }
        Flow::Continue
    }

    /// The driver's stdout closed. Parked, that is a clean end; mid-turn it
    /// is a crash: Error with the stderr tail, then Done {errored} with the
    /// last session id, so the next send resumes the conversation.
    async fn on_eof(&mut self, child: &mut Child, tail: &StderrTail) {
        if self.done_sent && !self.in_turn {
            return;
        }
        self.done_sent = true;
        if self.interrupted {
            let _ = emit(
                &self.event_tx,
                done(DoneStatus::Interrupted, None, self.session_id.clone()),
            )
            .await;
            return;
        }
        // Give the exit status a moment to land after the pipe closed.
        let status = match tokio::time::timeout(Duration::from_millis(500), child.wait()).await {
            Ok(Ok(status)) => Some(status),
            _ => child.try_wait().ok().flatten(),
        };
        let message = crash_message(AGENT_NAME, status, tail);
        let _ = emit(
            &self.event_tx,
            AgentEvent::Error {
                message: message.clone(),
            },
        )
        .await;
        let _ = emit(
            &self.event_tx,
            done(DoneStatus::Errored, Some(message), self.session_id.clone()),
        )
        .await;
    }
}

/// Read stdout until the driver's `ready`, ignoring (logging) anything else.
async fn await_ready(
    lines: &mut tokio::io::Lines<BufReader<ChildStdout>>,
    tail: &StderrTail,
) -> Handshake {
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => match wire::decode_line(&line) {
                Ok(DriverFrame::Ready {
                    major,
                    minor,
                    versions,
                }) => {
                    if major == Some(WIRE_MAJOR) {
                        tracing::debug!(%versions, minor = ?minor, "Claude driver ready");
                        return Handshake::Ready;
                    }
                    let theirs = major.map_or_else(|| "none".to_owned(), |m| m.to_string());
                    return Handshake::Failed(format!(
                        "The Claude runtime driver speaks wire version {theirs}, this app speaks \
                         version {WIRE_MAJOR} ({versions}). Update Cypher and its Runtime \
                         together."
                    ));
                }
                Ok(_) | Err(_) => {
                    tracing::warn!(%line, "Claude driver line before ready; ignored");
                }
            },
            Ok(None) | Err(_) => {
                return Handshake::Failed(crash_message(AGENT_NAME, None, tail));
            }
        }
    }
}

pub(super) async fn run_session(session: Session) {
    let Session {
        mut child,
        tail,
        mut stderr_reader,
        event_tx,
        controls,
        request,
        start,
        interrupt_grace,
        kill_grace,
        close_grace,
        handshake_timeout,
        pid_file,
        live,
        live_token,
    } = session;
    let RunControls {
        request_input,
        mut steering,
        interrupt,
        host,
    } = controls;
    let pgid = child.id();
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = emit(
            &event_tx,
            done(
                DoneStatus::Errored,
                Some("the Claude runtime driver has no stdio".into()),
                None,
            ),
        )
        .await;
        teardown(&mut child, pgid, None, close_grace, kill_grace, &pid_file).await;
        return;
    };
    let (control, writer) = spawn_writer(stdin);
    if let Some(chat) = host.chat_id.clone() {
        crate::lock(&live).insert(chat, (live_token, control.clone()));
    }
    let mut lines = BufReader::new(stdout).lines();
    let deadline = tokio::time::Instant::now() + handshake_timeout;

    let ready = tokio::select! {
        biased;
        _ = interrupt.cancelled() => Handshake::Interrupted,
        outcome = tokio::time::timeout_at(deadline, await_ready(&mut lines, &tail)) => match outcome {
            Ok(outcome) => outcome,
            Err(_) => Handshake::Failed(format!(
                "The Claude runtime driver did not start within {}s",
                handshake_timeout.as_secs()
            )),
        },
    };
    let resume = start.resume.clone();
    match ready {
        Handshake::Ready => {}
        Handshake::Failed(message) => {
            let _ = emit(
                &event_tx,
                AgentEvent::Error {
                    message: message.clone(),
                },
            )
            .await;
            let _ = emit(&event_tx, done(DoneStatus::Errored, Some(message), resume)).await;
            finish(
                &mut child,
                pgid,
                Some(&control),
                close_grace,
                kill_grace,
                &pid_file,
                &live,
                &host,
                live_token,
            )
            .await;
            writer.abort();
            return;
        }
        Handshake::Interrupted => {
            let _ = emit(&event_tx, done(DoneStatus::Interrupted, None, resume)).await;
            finish(
                &mut child,
                pgid,
                Some(&control),
                close_grace,
                kill_grace,
                &pid_file,
                &live,
                &host,
                live_token,
            )
            .await;
            writer.abort();
            return;
        }
    }

    // `start`, then the first `send`, back to back.
    let _ = control.send(start.frame());
    let first_uuid = host
        .message_id
        .clone()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let _ = control.send(send_frame(
        &first_uuid,
        &request.prompt,
        &request.attachments,
    ));

    let mut run = Run {
        event_tx,
        control: control.clone(),
        request_input: Arc::new(request_input),
        session_id: resume,
        started: false,
        in_turn: true,
        steering_open: true,
        interrupted: false,
        done_sent: false,
        asks: HashMap::new(),
        progress_last: HashMap::new(),
        progress_ended: HashSet::new(),
        escalation: None,
        pgid,
        interrupt_grace,
        kill_grace,
    };
    let handshake_left = tokio::time::sleep_until(deadline);
    tokio::pin!(handshake_left);

    loop {
        let flow = tokio::select! {
            biased;
            line = lines.next_line() => match line {
                Ok(Some(line)) => run.on_line(&line).await,
                Ok(None) | Err(_) => {
                    if let Some(reader) = stderr_reader.as_mut() {
                        let _ = tokio::time::timeout(Duration::from_millis(500), reader).await;
                    }
                    run.on_eof(&mut child, &tail).await;
                    Flow::Break
                }
            },
            _ = interrupt.cancelled(), if !run.interrupted => run.on_interrupt(),
            message = steering.recv(), if run.steering_open && !run.interrupted => match message {
                Some(message) => {
                    run.on_steer(message);
                    Flow::Continue
                }
                None => {
                    run.steering_open = false;
                    if run.in_turn { Flow::Continue } else { Flow::Break }
                }
            },
            _ = &mut handshake_left, if !run.started => {
                let message = format!(
                    "The Claude session did not start within {}s",
                    handshake_timeout.as_secs()
                );
                let _ = emit(&run.event_tx, AgentEvent::Error { message: message.clone() }).await;
                let _ = emit(&run.event_tx, done(DoneStatus::Errored, Some(message), run.session_id.clone())).await;
                run.done_sent = true;
                run.in_turn = false;
                Flow::Break
            },
        };
        if matches!(flow, Flow::Break) {
            break;
        }
    }

    // A Done the run still owes (the consumer hung up mid-turn, or the loop
    // ended on an interrupt): never end the stream without one.
    if !run.done_sent && !run.event_tx.is_closed() {
        let status = if run.interrupted {
            DoneStatus::Interrupted
        } else {
            DoneStatus::Errored
        };
        let _ = emit(&run.event_tx, done(status, None, run.session_id.clone())).await;
    }
    for (_, task) in run.asks.drain() {
        task.abort();
    }
    if let Some(task) = run.escalation.take() {
        task.abort();
    }
    finish(
        &mut child,
        pgid,
        Some(&control),
        close_grace,
        kill_grace,
        &pid_file,
        &live,
        &host,
        live_token,
    )
    .await;
    writer.abort();
}

#[allow(clippy::too_many_arguments)]
async fn finish(
    child: &mut Child,
    pgid: Option<u32>,
    control: Option<&mpsc::UnboundedSender<Value>>,
    close_grace: Duration,
    kill_grace: Duration,
    pid_file: &std::path::Path,
    live: &Live,
    host: &crate::RunHostContext,
    live_token: u64,
) {
    if let Some(chat) = host.chat_id.as_deref() {
        let mut live = crate::lock(live);
        if live
            .get(chat)
            .is_some_and(|(token, _)| *token == live_token)
        {
            live.remove(chat);
        }
    }
    teardown(child, pgid, control, close_grace, kill_grace, pid_file).await;
}

/// `close`, a grace for the driver's own exit, then SIGTERM/SIGKILL of its
/// group; then the pid-file sweep for `bash` groups it left behind.
async fn teardown(
    child: &mut Child,
    pgid: Option<u32>,
    control: Option<&mpsc::UnboundedSender<Value>>,
    close_grace: Duration,
    kill_grace: Duration,
    pid_file: &std::path::Path,
) {
    if !matches!(child.try_wait(), Ok(Some(_))) {
        if let Some(control) = control {
            let _ = control.send(close_frame());
        }
        if tokio::time::timeout(close_grace, child.wait())
            .await
            .is_err()
        {
            #[cfg(unix)]
            if let Some(pgid) = pgid {
                signal_group(pgid, libc::SIGTERM);
            }
            if tokio::time::timeout(kill_grace, child.wait())
                .await
                .is_err()
            {
                #[cfg(unix)]
                if let Some(pgid) = pgid {
                    signal_group(pgid, libc::SIGKILL);
                }
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        }
    }
    let path = pid_file.to_path_buf();
    let grace = kill_grace;
    let _ = tokio::task::spawn_blocking(move || super::reap::sweep_file(&path, grace)).await;
}
