//! Building the driver's command: `node <runtime>/claude-driver/main.mjs` in
//! its own process group, with the per-chat env a Pi child of the same chat
//! gets (`crate::pi::spawn`), and the `start` config.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::{Map, Value};
use tokio::io::AsyncBufReadExt;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use cypher_proto::RunRequest;

use super::ClaudeHarness;
use super::wire::StartConfig;
use crate::{HarnessError, RunHostContext, RunProfile};

/// Where the Runtime bundle stages the driver, relative to its root.
pub const DRIVER_ENTRY: [&str; 2] = ["claude-driver", "main.mjs"];
/// The per-chat pid file the driver appends its `bash` process groups to
/// (§6.3; [`super::reap`]).
pub const ENV_PID_FILE: &str = "CYPHER_CLAUDE_PID_FILE";
/// The level file the policy re-reads before each decision (the same file
/// Pi's permission extension reads, `crate::pi::level_file`).
pub const ENV_LEVEL_FILE: &str = "CYPHER_PERMISSION_LEVEL_FILE";

const ENV_CHAT_ID: &str = "CYPHER_CHAT_ID";
const ENV_TASK_ID: &str = "CYPHER_TASK_ID";
const ENV_OWNER_WORDS: &str = "CYPHER_OWNER_WORDS";
const ENV_PERMISSION_LEVEL: &str = "CYPHER_PERMISSION_LEVEL";
const ENV_ENGINE_SOCKET: &str = "CYPHER_ENGINE_SOCKET";
const ENV_AGENT_DIR: &str = "PI_CODING_AGENT_DIR";

/// A chat id as a single path component (as `crate::pi::level_file`).
pub fn safe_component(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A chat's pid file under the harness state dir:
/// `<state>/claude-runtime/<chat>/pids.jsonl`. Runs without a chat (none in
/// production) share `_`.
pub fn pid_file(state_dir: &Path, chat_id: Option<&str>) -> PathBuf {
    state_dir
        .join("claude-runtime")
        .join(safe_component(chat_id.unwrap_or("_")))
        .join("pids.jsonl")
}

/// The model id CC is asked for: a Claude-subscription pick
/// (`claude-bridge/<model>`, [`cypher_proto::CLAUDE_SUBSCRIPTION_PROVIDER`])
/// names it by its CC id, so the provider prefix goes.
pub fn cc_model(model: Option<&str>) -> Option<String> {
    let model = model?.trim();
    let model = model
        .strip_prefix(cypher_proto::CLAUDE_SUBSCRIPTION_PROVIDER)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(model);
    (!model.is_empty()).then(|| model.to_owned())
}

/// The owner's MCP servers (Settings → MCP keeps them in the agent dir's
/// `mcp.json`, as for Pi), passed on as the SDK config map. The driver
/// adds its own `cypher` server and refuses a user one by that name, so it
/// is left out here too.
pub fn owner_mcp_servers(agent_dir: Option<&Path>) -> Map<String, Value> {
    let Some(file) = agent_dir.map(|dir| dir.join("mcp.json")) else {
        return Map::new();
    };
    if std::fs::metadata(&file).is_ok_and(|meta| meta.len() > 1_048_576) {
        return Map::new();
    }
    std::fs::read_to_string(&file)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("mcpServers").and_then(Value::as_object).cloned())
        .map(|mut servers| {
            servers.remove("cypher");
            servers
        })
        .unwrap_or_default()
}

/// What a Claude chat's run says on a Runtime without the driver (1.5.2.6
/// and older; since phase 4b no other runtime runs Claude models,
/// docs/design/runtimes.md §15.14). The engine checks for a Runtime update
/// every 30 minutes while it lasts and installs it by itself.
pub const NEEDS_RUNTIME_UPDATE: &str = "Claude chats need a newer Pi Runtime on this device (one with Claude's own agent). Cypher installs it automatically when it is available; Settings → Agents → Pi Runtime shows the update.";

impl ClaudeHarness {
    /// The program and arguments a run spawns: `node <driver>`.
    pub(super) fn program(&self) -> Result<(PathBuf, Vec<String>), HarnessError> {
        if let Some((program, args)) = &self.command {
            return Ok((program.clone(), args.clone()));
        }
        let driver = self
            .driver_path()
            .ok_or_else(|| HarnessError::Unsupported(NEEDS_RUNTIME_UPDATE.into()))?;
        if !driver.is_file() {
            // A dev override that points nowhere is a setup error; the
            // Runtime's own driver missing is a Runtime that predates it.
            return Err(if self.driver_override.is_some() {
                HarnessError::NotInstalled(format!(
                    "the Claude runtime driver is missing ({})",
                    driver.display()
                ))
            } else {
                HarnessError::Unsupported(NEEDS_RUNTIME_UPDATE.into())
            });
        }
        let node = self
            .runtime_dir
            .as_ref()
            .map(|dir| dir.join("bin").join("node"))
            .filter(|node| node.is_file())
            .or_else(|| crate::resolve_cli("node"))
            .ok_or_else(|| HarnessError::NotInstalled("node (for the Claude runtime)".into()))?;
        Ok((node, vec![driver.display().to_string()]))
    }

    /// The driver entry point: the dev override, else the Runtime's.
    pub(super) fn driver_path(&self) -> Option<PathBuf> {
        if let Some(path) = &self.driver_override {
            return Some(path.clone());
        }
        let dir = self.runtime_dir.as_ref()?;
        Some(dir.join(DRIVER_ENTRY[0]).join(DRIVER_ENTRY[1]))
    }

    /// Settings → Agents → System prompt (`APPEND_SYSTEM.md`), placed by the
    /// shared rule ([`crate::RunHostContext::appended_prompt_with_owner`]):
    /// beside the memory section, replaced only by a profile's prompt. On
    /// Pi's bridge it reached Claude chats through Pi's prompt (phase 4b,
    /// docs/design/runtimes.md §15.14, §15.17).
    pub(super) fn owner_system_prompt(&self) -> Option<String> {
        crate::owner_system_prompt(self.agent_dir.as_ref()?)
    }

    /// The model list beside the driver entry point
    /// (`claude-driver/models.json`), when there is a driver.
    pub(super) fn models_file(&self) -> Option<PathBuf> {
        Some(
            self.driver_path()?
                .parent()?
                .join(super::models::MODELS_FILE),
        )
    }

    /// Test seam: the command a run spawns, without spawning it.
    #[doc(hidden)]
    pub fn spawn_command(
        &self,
        request: &RunRequest,
        host: &RunHostContext,
    ) -> Result<Command, HarnessError> {
        let (program, args) = self.program()?;
        let mut cmd = Command::new(&program);
        cmd.args(args);
        crate::compose_child_path(&mut cmd, &program);
        if !request.cwd.is_empty() && Path::new(&request.cwd).is_dir() {
            cmd.current_dir(&request.cwd);
        }
        // Set or cleared on every spawn, as for Pi: no run inherits another
        // chat's identity, words or level.
        for key in [
            ENV_CHAT_ID,
            ENV_TASK_ID,
            ENV_OWNER_WORDS,
            ENV_PERMISSION_LEVEL,
            ENV_ENGINE_SOCKET,
            ENV_LEVEL_FILE,
            ENV_PID_FILE,
            "CYPHER_ENGINE_WS_URL",
            "CLAUDE_CONFIG_DIR",
        ] {
            cmd.env_remove(key);
        }
        let chat = host.chat_id.as_deref().filter(|id| !id.is_empty());
        if let Some(chat) = chat {
            cmd.env(ENV_CHAT_ID, chat);
        }
        if let Some(task) = host.task_id.as_deref().filter(|id| !id.is_empty()) {
            cmd.env(ENV_TASK_ID, task);
        }
        if let Some(words) = host.owner_words.as_deref().filter(|w| !w.is_empty()) {
            cmd.env(ENV_OWNER_WORDS, words);
        }
        cmd.env(ENV_PERMISSION_LEVEL, request.sandbox.wire());
        if let Some(socket) = self.engine_socket.as_deref().filter(|s| !s.is_empty()) {
            cmd.env(ENV_ENGINE_SOCKET, socket);
        }
        if let Some(agent_dir) = &self.agent_dir {
            // The policy library keeps its state (rules, ledger, levels)
            // under the same agent directory Pi's extension uses.
            cmd.env(ENV_AGENT_DIR, agent_dir);
            if !host.is_ephemeral_sub_runner()
                && let Some(chat) = chat
            {
                cmd.env(ENV_LEVEL_FILE, crate::pi::level_file(agent_dir, chat));
            }
        }
        cmd.env(
            ENV_PID_FILE,
            pid_file(&self.state_dir, host.pid_file_chat_id()),
        );
        // The bot/memory profile env and the engine client module, exactly
        // as a Pi child of the same chat.
        let support = crate::pi::support_dir(self.support_dir.as_deref())?;
        crate::pi::apply_profile_env(&mut cmd, host, &support);
        Ok(cmd)
    }

    /// The `start` config for a run.
    pub(super) fn start_config(
        &self,
        request: &RunRequest,
        host: &RunHostContext,
    ) -> Result<StartConfig, HarnessError> {
        // Checked right before the launch, as for Pi (`pi/support.rs`).
        let support = crate::pi::support_dir(self.support_dir.as_deref())?;
        let bot_tools_module = match &host.profile {
            RunProfile::Bot(_) => Some(crate::pi::bot_tools_module(&support)),
            _ => None,
        };
        let memory_tools_module = host
            .memory_prompt
            .as_ref()
            .map(|_| crate::pi::memory_tools_module(&support));
        let desktop_mode = match host.effective_desktop_mode() {
            crate::DesktopControlMode::Off => None,
            crate::DesktopControlMode::Direct | crate::DesktopControlMode::SubRunner => {
                Some("direct")
            }
            crate::DesktopControlMode::DelegatedRun => Some("run"),
        };
        let desktop_tools_module = desktop_mode.map(|_| crate::pi::desktop_tools_module(&support));
        let resume = request.resume.clone().filter(|id| !id.is_empty());
        // A fork needs the parent's session; without one it is a fresh start.
        let fork = host.native_fork.as_ref().filter(|_| resume.is_some());
        let chat = host.chat_id.as_deref().unwrap_or_default();
        // The run's own request wins; else a `/` menu toggle made while no
        // driver was live (taken once). Ephemeral sub-runners never consume
        // the parent chat's pending fast-mode toggle.
        let fast_mode = if host.is_ephemeral_sub_runner() {
            None
        } else {
            request
                .model_options
                .get(cypher_proto::FAST_MODEL_OPTION)
                .and_then(Value::as_bool)
                .or_else(|| crate::lock(&self.pending_fast).remove(chat))
        };
        // A bot thread or a pass connects no owner MCP server when its list
        // reaches none (`crate::pi::locked_tools`).
        let locked = crate::pi::locked_tools(&host.profile);
        // A bot thread or a pass (Pi's `--tools`, `crate::pi::locked_tools`)
        // or a child (`crate::pi::child_tools`): the one rule for every
        // runtime, in Claude's names.
        let tools = crate::pi::run_tools(host)
            .as_deref()
            .map(super::wire::claude_tool_names);
        Ok(StartConfig {
            cwd: request.cwd.clone(),
            model: cc_model(request.model.as_deref()),
            reasoning: request.reasoning,
            fast_mode,
            sandbox: request.sandbox,
            fork_session: fork.is_some(),
            resume_session_at: fork.and_then(|fork| fork.resume_session_at.clone()),
            tools,
            resume,
            persist_session: !host.one_shot && !host.is_ephemeral_sub_runner(),
            append_system_prompt: host
                .appended_prompt_with_owner(self.owner_system_prompt().as_deref())
                .map(|(_, prompt)| prompt),
            // A locked run whose list reaches no MCP (Pi's `--no-mcp`)
            // connects none of the owner's servers.
            mcp_servers: if locked.as_ref().is_some_and(|locked| !locked.mcp) {
                Map::new()
            } else {
                owner_mcp_servers(self.agent_dir.as_deref())
            },
            bot_tools_module: bot_tools_module.map(|p| p.display().to_string()),
            memory_tools_module: memory_tools_module.map(|p| p.display().to_string()),
            desktop_tools_module: desktop_tools_module.map(|p| p.display().to_string()),
            desktop_mode,
            desktop_image_window: host.desktop_image_window(),
            // Every chat, as every Pi loads them (docs/design/commands.md §1.2);
            // ephemeral desktop sub-runners omit chat rendering & /explain.
            chat_rendering_module: (!host.is_ephemeral_sub_runner()).then(|| {
                crate::pi::chat_rendering_module(&support)
                    .display()
                    .to_string()
            }),
            explain_module: (!host.is_ephemeral_sub_runner())
                .then(|| crate::pi::explain_module(&support).display().to_string()),
        })
    }

    /// Spawn the driver in its own process group (§6.3: a signal to the
    /// group reaches the CC child too), stderr into a tail.
    pub(super) fn spawn_driver(
        &self,
        request: &RunRequest,
        host: &RunHostContext,
    ) -> Result<(Child, crate::process::StderrTail, Option<JoinHandle<()>>), HarnessError> {
        let mut cmd = self.spawn_command(request, host)?;
        if !host.is_ephemeral_sub_runner()
            && let (Some(agent_dir), Some(chat)) = (
                self.agent_dir.as_deref(),
                host.chat_id.as_deref().filter(|id| !id.is_empty()),
            )
            && let Err(err) = crate::pi::write_level_file(agent_dir, chat, request.sandbox)
        {
            tracing::warn!(chat = %chat, error = %err, "could not write the live level file");
        }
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
        let tail = crate::process::StderrTail::default();
        let mut reader = None;
        if let Some(stderr) = child.stderr.take() {
            let tail = tail.clone();
            reader = Some(tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(%line, "claude driver stderr");
                    tail.push(&line);
                }
            }));
        }
        Ok((child, tail, reader))
    }
}
