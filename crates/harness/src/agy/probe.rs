//! The short-lived driver (docs/design/antigravity.md §Q5, §Q7): one
//! control frame (`listModels`, `signIn`, `signOut`), one answer
//! (`agyModels`, `auth`, `plugin`), then `close`. No chat, no prompt, no
//! quota: `session/new` + `session/close` cost no model call.

use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use cypher_proto::SandboxLevel;

use super::AgyHarness;
use crate::HarnessError;
use crate::claude::session::{self, Handshake};
use crate::claude::wire::{self, DriverFrame};
use crate::process::StderrTail;

/// How long a probe may take: a `listModels` starts agy and a session
/// (seconds); a `signIn` waits on the owner in a browser.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(90);
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(600);

/// What a probe driver answered.
#[derive(Debug, Clone, PartialEq)]
pub enum ProbeReply {
    /// `agyModels`, as sent ([`super::models_from_frame`] reads it).
    Models(Value),
    /// `auth`: agy's sign-in state and the methods it offers.
    Auth {
        signed_in: bool,
        methods: Vec<String>,
    },
    /// `plugin`: Cypher's gate plugin is `missing` or `stale`.
    Plugin { state: String, want: Option<String> },
}

impl ProbeReply {
    /// Whether this answer says agy is signed in (`agyModels` needs a
    /// session, so it does); `None` when it doesn't say.
    pub fn signed_in(&self) -> Option<bool> {
        match self {
            Self::Models(_) => Some(true),
            Self::Auth { signed_in, .. } => Some(*signed_in),
            Self::Plugin { .. } => None,
        }
    }
}

/// The tracing target of the agy driver's stderr lines (with the chat's id).
/// Every line goes to the engine log at debug for as long as the driver runs
/// (a chat's whole run, not only a probe): the long-running default filter
/// enables this target ([`STDERR_LOG_DIRECTIVE`]). The tail is kept as well,
/// for the crash message.
pub const STDERR_TARGET: &str = "agy_driver_stderr";

/// The filter directive that keeps [`STDERR_TARGET`] at debug in the engine
/// log under an `info` default (apps/cypher `main.rs`).
pub const STDERR_LOG_DIRECTIVE: &str = "agy_driver_stderr=debug";

/// Spawn a driver command in its own process group: stderr to the engine log
/// ([`STDERR_TARGET`], tagged with `chat` when it runs one) and into a tail.
pub(crate) fn spawn(
    mut cmd: Command,
    chat: Option<&str>,
) -> Result<(Child, StderrTail, Option<JoinHandle<()>>), HarnessError> {
    let program = cmd.as_std().get_program().to_string_lossy().into_owned();
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            HarnessError::NotInstalled(program.clone())
        } else {
            HarnessError::Io(e)
        }
    })?;
    let tail = StderrTail::default();
    let mut reader = None;
    if let Some(stderr) = child.stderr.take() {
        let tail = tail.clone();
        let chat = chat.unwrap_or("-").to_owned();
        reader = Some(tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(target: STDERR_TARGET, chat = %chat, %line, "agy driver stderr");
                tail.push(&line);
            }
        }));
    }
    Ok((child, tail, reader))
}

impl AgyHarness {
    /// `listModels {cwd}`: agy's models and levels, or its sign-in state.
    pub async fn list_models(&self, cwd: &str) -> Result<ProbeReply, HarnessError> {
        self.probe(cwd, super::wire::list_models_frame(cwd), LIST_TIMEOUT)
            .await
    }

    /// `signIn {method}`: ACP `authenticate` (agy opens the browser).
    pub async fn sign_in(&self, method: &str) -> Result<ProbeReply, HarnessError> {
        self.forget_models();
        let cwd = std::env::temp_dir().display().to_string();
        let reply = self
            .probe(&cwd, super::wire::sign_in_frame(method), SIGN_IN_TIMEOUT)
            .await;
        self.forget_models();
        reply
    }

    /// `signOut`: ACP `logout`.
    pub async fn sign_out(&self) -> Result<ProbeReply, HarnessError> {
        self.forget_models();
        let cwd = std::env::temp_dir().display().to_string();
        self.probe(&cwd, super::wire::sign_out_frame(), LIST_TIMEOUT)
            .await
    }

    async fn probe(
        &self,
        cwd: &str,
        frame: Value,
        timeout: Duration,
    ) -> Result<ProbeReply, HarnessError> {
        let agy = self
            .agy_path()
            .ok_or_else(|| HarnessError::NotInstalled(super::AGY_NOT_INSTALLED.into()))?;
        let mut cmd = self.spawn_command(cwd, SandboxLevel::ReadOnly, None)?;
        // The probe has no start frame: it learns agy's path from here.
        cmd.env("CYPHER_AGY_PATH", &agy);
        let (mut child, tail, _reader) = spawn(cmd, None)?;
        let pid_file = self.pid_file(Some("_probe"));
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(HarnessError::Protocol(
                "the Antigravity driver has no stdio".into(),
            ));
        };
        let (control, writer) = session::writer(stdin);
        let mut lines = BufReader::new(stdout).lines();
        let mut frame = frame;
        if let Some(config) = frame.as_object_mut() {
            config.insert("agyPath".into(), Value::String(agy.display().to_string()));
        }
        let outcome = tokio::time::timeout(timeout, async {
            match session::await_ready(&session::AGY, &mut lines, &tail).await {
                Handshake::Ready => {}
                Handshake::Failed(message) => return Err(HarnessError::Protocol(message)),
                Handshake::Interrupted => {
                    return Err(HarnessError::Protocol("probe interrupted".into()));
                }
            }
            let _ = control.send(frame);
            loop {
                let Ok(Some(line)) = lines.next_line().await else {
                    return Err(HarnessError::Protocol(crate::process::crash_message(
                        session::AGY.agent_name,
                        None,
                        &tail,
                    )));
                };
                if line.trim().is_empty() {
                    continue;
                }
                match wire::decode_line(&line) {
                    Ok(DriverFrame::AgyModels(frame)) => return Ok(ProbeReply::Models(frame)),
                    Ok(DriverFrame::Auth { signed_in, methods }) => {
                        return Ok(ProbeReply::Auth { signed_in, methods });
                    }
                    Ok(DriverFrame::Plugin { state, want }) => {
                        return Ok(ProbeReply::Plugin { state, want });
                    }
                    Ok(DriverFrame::Event(event)) => {
                        if let cypher_proto::AgentEvent::Error { message } = *event {
                            return Err(HarnessError::Protocol(message));
                        }
                    }
                    Ok(_) => {}
                    Err(wire::BadFrame(message)) => {
                        tracing::warn!(%message, "Antigravity probe protocol error");
                    }
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            Err(HarnessError::Protocol(format!(
                "the Antigravity driver did not answer within {}s",
                timeout.as_secs()
            )))
        });
        session::end_probe(
            &mut child,
            Some(&control),
            self.close_grace,
            self.kill_grace,
            &pid_file,
        )
        .await;
        writer.abort();
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// One logged event: target, level, `chat`, `line`.
    type Logged = (String, tracing::Level, String, String);

    /// A subscriber that keeps every event.
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<Logged>>>);

    #[derive(Default)]
    struct Fields {
        chat: String,
        line: String,
    }

    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            match field.name() {
                "chat" => self.chat = format!("{value:?}"),
                "line" => self.line = format!("{value:?}"),
                _ => {}
            }
        }
    }

    impl tracing::Subscriber for Capture {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = Fields::default();
            event.record(&mut fields);
            self.0.lock().unwrap().push((
                event.metadata().target().to_owned(),
                *event.metadata().level(),
                fields.chat,
                fields.line,
            ));
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// Every stderr line of a running driver reaches the log at debug under
    /// its own target, tagged with the chat, for as long as it runs (lines
    /// spread over the process's life); the tail still keeps the last lines
    /// for the crash message.
    #[tokio::test(flavor = "current_thread")]
    async fn a_chats_driver_stderr_goes_to_the_log_and_its_tail_is_kept() {
        let capture = Capture::default();
        let _guard = tracing::subscriber::set_default(capture.clone());
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg("for i in 1 2 3 4 5 6 7 8; do echo line$i >&2; sleep 0.05; done");
        let (mut child, tail, reader) = spawn(cmd, Some("chat-1")).unwrap();
        child.wait().await.unwrap();
        reader.expect("a stderr reader").await.unwrap();
        let logged: Vec<Logged> = capture
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|(target, ..)| target == STDERR_TARGET)
            .cloned()
            .collect();
        let lines: Vec<&str> = logged.iter().map(|(.., line)| line.as_str()).collect();
        assert_eq!(
            lines,
            [
                "line1", "line2", "line3", "line4", "line5", "line6", "line7", "line8"
            ]
        );
        assert!(
            logged
                .iter()
                .all(|(_, level, chat, _)| *level == tracing::Level::DEBUG && chat == "chat-1"),
            "{logged:?}"
        );
        assert_eq!(
            tail.snapshot().as_deref(),
            Some("line3\nline4\nline5\nline6\nline7\nline8")
        );
        assert_eq!(STDERR_LOG_DIRECTIVE, format!("{STDERR_TARGET}=debug"));
    }
}
