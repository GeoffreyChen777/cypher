//! Building and spawning the pi child: CLI resolution, launch flags, PATH,
//! the bundled engine client, and the Cypher bridge / child-subagent env.

use super::support;
use super::*;
use std::path::Path;

/// Env vars the subagents extension keys on (mirrors the Runtime's
/// `tools/subagent-messages.ts`, as pi-agent-squad's `message.ts` before it):
/// a child pi process loads `extensions/cypher-subagents.ts` in child mode and
/// registers only the generic messaging tools (a child never delegates).
const ENV_ROLE: &str = "PI_SUBAGENT_ROLE";
const ROLE_CHILD: &str = "child";
const ENV_CHANNEL_ROOT: &str = "PI_SUBAGENT_CHANNEL_ROOT";
const ENV_RUN_ID: &str = "PI_SUBAGENT_RUN_ID";
const ENV_AGENT: &str = "PI_SUBAGENT_AGENT";
const ENV_CHILD_INDEX: &str = "PI_SUBAGENT_CHILD_INDEX";
/// A read-only subagent profile's access, read by the policy library on
/// every runtime (`pi-runtime/policy/config.ts` `ACCESS_CAPS`).
pub(crate) const ENV_ACCESS: &str = "CYPHER_SUBAGENT_ACCESS";
/// The chat id this pi process belongs to (parent or child) — injected by the
/// harness as `CYPHER_CHAT_ID`, consumed by the subagents extension for the
/// Cypher bridge.
const ENV_CYPHER_CHAT_ID: &str = "CYPHER_CHAT_ID";
/// The task the run belongs to ([`RunHostContext::task_id`]), read by the
/// permission extension's ledger (`policy/ledger.ts`):
/// chats of one task are never each other's "other task". Set or cleared on
/// every spawn, like the chat id.
const ENV_CYPHER_TASK_ID: &str = "CYPHER_TASK_ID";
/// Local engine IPC socket path the extension's Cypher bridge helper dials
/// (`StartSubagent` / `WatchAgentEvents`).
const ENV_CYPHER_ENGINE_SOCKET: &str = "CYPHER_ENGINE_SOCKET";
/// Bridge protocol the engine speaks, set with the socket. Runtimes up to
/// 1.5.2.6 (pi-agent-squad's cypher-host patch) host child runs as Cypher
/// child chats only when they read a version they know, so an older engine
/// (which truncates the task to the 500-char label) keeps the squad's own
/// child processes. `2` = the `StartSubagent` `prompt` + `address` fields and
/// a lag-tolerant, de-duplicated `WatchAgentEvents`. The shared `subagent`
/// tool of later Runtimes always hosts its runs here (their
/// `minimumCypherVersion` excludes engines without the bridge).
const ENV_CYPHER_SUBAGENT_BRIDGE: &str = "CYPHER_SUBAGENT_BRIDGE";
const SUBAGENT_BRIDGE_VERSION: &str = "2";
const ENV_AGENT_DIR: &str = "PI_CODING_AGENT_DIR";
/// The chat's sandbox setting, read by the Runtime's permission extension
/// (`extensions/cypher-permissions.ts`): `read-only`, `workspace-write` or
/// `danger-full-access`. Absent for discovery and slash-command processes,
/// which then use the extension's configured default.
const ENV_PERMISSION_LEVEL: &str = "CYPHER_PERMISSION_LEVEL";
/// The owner's own words ([`RunHostContext::owner_words`]), read by the
/// same extension (`policy/explicit.ts`): the only
/// text a dangerous command may run on without a dialog. Set or cleared on
/// every spawn, so a run never inherits another chat's (or the engine's).
const ENV_OWNER_WORDS: &str = "CYPHER_OWNER_WORDS";
/// GPT Fast mode a run asks for (`on`/`off`; cypher-fast-mode.ts), from its
/// request's `modelOptions.fast`. Set or cleared on every spawn.
const ENV_FAST_MODE: &str = "CYPHER_FAST_MODE";
const ENV_PACKAGE_DIR: &str = "PI_PACKAGE_DIR";
/// Set only in agent-bot runs; the bot tools extension registers its tools
/// only when it sees this.
const ENV_CYPHER_BOT_ID: &str = "CYPHER_BOT_ID";
/// The workspace's display name in agent-bot runs; read by the permission
/// policy so options and cards name the workspace instead of its folder UUID.
const ENV_CYPHER_BOT_NAME: &str = "CYPHER_BOT_NAME";
/// A bot run's workspace roots (a JSON array of absolute paths): the bot
/// tools extension records them as the permission extension's extra roots
/// for this chat before that extension loads them, and removes stale ones.
const ENV_CYPHER_BOT_WORKSPACE_ROOTS: &str = "CYPHER_BOT_WORKSPACE_ROOTS";
/// The memory tools extension (`memory.ts`), loaded into every run; it
/// registers its tools only when this is set (the engine gave the run
/// memory).
const ENV_CYPHER_MEMORY: &str = "CYPHER_MEMORY";
/// The Computer Use v1 desktop tools extension (`desktop-tools.ts`), loaded
/// ONLY into normal local interactive macOS desktop runs when active (`1` for
/// direct tools / sub-runner, `run` for Mode B `desktop_run`).
const ENV_CYPHER_DESKTOP_CONTROL: &str = "CYPHER_DESKTOP_CONTROL";
/// Sliding-window screenshot retention count inside the dedicated `desktop_run`
/// sub-runner (`cypher-desktop-tools.ts` `context` hook and Claude/Agy drivers).
const ENV_CYPHER_DESKTOP_IMAGE_WINDOW: &str = "CYPHER_DESKTOP_IMAGE_WINDOW";
/// A new topic's chat grants, imported once by the permission extension
/// (pi-runtime/policy/grants.ts `importSeed`).
const ENV_PERMISSION_SEED: &str = "CYPHER_PERMISSION_SEED";

/// The messaging tools every child gets regardless of its allowlist (the
/// extension's `spawn.ts` appends the same trio), on either runtime.
pub(crate) const MESSAGING_TOOLS: [&str; 3] = ["send_message", "read_inbox", "reply_message"];

/// The file tools whose approvals go through `request_permission` (the
/// permission extension's `OWN_TOOLS`, less `bash`, which escalates instead).
const FILE_TOOLS: [&str; 6] = ["read", "write", "edit", "ls", "grep", "find"];
/// Every file-tool denial tells the agent to call this, so it comes with any
/// file tool: Pi drops a tool the allowlist does not name even when an
/// extension registers it. With permission control off nothing registers it
/// and Pi ignores the name.
const PERMISSION_TOOL: &str = "request_permission";

/// `tools` plus `request_permission` when it names a file tool.
pub(crate) fn with_permission_tool(mut tools: Vec<String>) -> Vec<String> {
    if tools.iter().any(|t| FILE_TOOLS.contains(&t.as_str()))
        && !tools.iter().any(|t| t == PERMISSION_TOOL)
    {
        tools.push(PERMISSION_TOOL.to_string());
    }
    tools
}

/// Whether an allowlist names a tool that reaches MCP tools. Pi offers MCP
/// tools only through `codemode` or `tool_search`; without either its MCP
/// extension still connects every server and warns that their tools cannot
/// be called, so such a run starts with `--no-mcp` instead.
fn reaches_mcp(tools: &[String]) -> bool {
    tools.iter().any(|tool| {
        tool == cypher_proto::view::CODEMODE_TOOL || tool == cypher_proto::view::TOOL_SEARCH_TOOL
    })
}

/// The tool set a run is locked to when its profile names the whole set, in
/// Pi's tool names.
pub(crate) struct LockedTools {
    pub tools: Vec<String>,
    /// Whether the set reaches MCP tools ([`reaches_mcp`]); without it the
    /// run connects no MCP server.
    pub mcp: bool,
}

/// The one rule both runtimes start a locked-down run from: a bot thread
/// (a workspace's chat and its topics, their close passes, its routine,
/// orchestration and peer threads: the engine's `bots::profile::tools_for`)
/// and a memory pass run with exactly their profile's list, an empty one
/// included, with `request_permission` beside file tools. Pi passes it as
/// `--tools` (and `--no-mcp` without `mcp`); the Claude driver gets it as
/// its `tools` through `claude::wire::claude_tool_names` (and no owner MCP
/// servers without `mcp`), so a thread has the same tools on either
/// runtime. `None`: the run's whole set (an ordinary session; a child's
/// profile, which each runtime adds its messaging tools to).
pub(crate) fn locked_tools(profile: &RunProfile) -> Option<LockedTools> {
    match profile {
        RunProfile::Bot(bot) => {
            let tools = with_permission_tool(bot.tools.clone());
            Some(LockedTools {
                mcp: reaches_mcp(&tools),
                tools,
            })
        }
        RunProfile::Memory(pass) => {
            let tools = with_permission_tool(pass.tools.clone());
            Some(LockedTools {
                mcp: reaches_mcp(&tools),
                tools,
            })
        }
        RunProfile::DesktopSubRunner(_) => Some(LockedTools {
            tools: cypher_proto::COMPUTER_USE_TOOLS
                .iter()
                .map(|tool| (*tool).to_string())
                .collect(),
            mcp: false,
        }),
        RunProfile::Root | RunProfile::Child(_) => None,
    }
}

/// A child run's tool list in Pi's names (runtimes.md §15.16), the one rule
/// Pi, Claude and Antigravity start a child from: its profile's list, the
/// messaging tools, the memory tools when the run has memory, and
/// `request_permission` beside file tools. `None` when the profile names no
/// tools: the run's whole set, on every runtime (Pi passes no `--tools`, the
/// drivers no `tools`).
pub(crate) fn child_tools(child: &crate::ChildRunEnv, memory: bool) -> Option<Vec<String>> {
    if child.tools.is_empty() {
        return None;
    }
    let mut tools = child.tools.clone();
    let memory = cypher_proto::MEMORY_TOOLS.iter().filter(|_| memory);
    for tool in MESSAGING_TOOLS.iter().chain(memory) {
        if !tools.iter().any(|t| t == tool) {
            tools.push(tool.to_string());
        }
    }
    Some(with_permission_tool(tools))
}

/// The tool list a run is held to, in Pi's names: a locked run's
/// ([`locked_tools`]) or a child's ([`child_tools`]); `None` for the whole
/// set. What the Claude and Antigravity drivers get as their start config's
/// `tools` (each maps the names to its own runtime's tools).
pub(crate) fn run_tools(host: &RunHostContext) -> Option<Vec<String>> {
    if let Some(locked) = locked_tools(&host.profile) {
        return Some(locked.tools);
    }
    match &host.profile {
        RunProfile::Child(child) => child_tools(child, host.memory_prompt.is_some()),
        _ => None,
    }
}

/// Every env var a [`RunProfile`] sets; each spawn clears them all first.
const PROFILE_ENV: [&str; 15] = [
    "CYPHER_DESKTOP_GRANT",
    "CYPHER_DESKTOP_GRANT_FD",
    ENV_ACCESS,
    ENV_CYPHER_MEMORY,
    ENV_CYPHER_DESKTOP_CONTROL,
    ENV_CYPHER_DESKTOP_IMAGE_WINDOW,
    ENV_PERMISSION_SEED,
    ENV_ROLE,
    ENV_CHANNEL_ROOT,
    ENV_RUN_ID,
    ENV_AGENT,
    ENV_CHILD_INDEX,
    ENV_CYPHER_BOT_ID,
    ENV_CYPHER_BOT_NAME,
    ENV_CYPHER_BOT_WORKSPACE_ROOTS,
];

/// The CLI args and env one run profile adds to the pi command.
struct ProfileLaunch {
    args: Vec<String>,
    env: Vec<(&'static str, String)>,
}

/// The one place a [`RunProfile`] becomes pi flags and env: the tool
/// allowlist, extra extensions and the appended prompt. `append_prompt` is
/// the temp file holding [`RunProfile::appended_prompt`]; `support` the
/// checked support folder ([`support::dir`]).
fn profile_launch(
    host: &RunHostContext,
    append_prompt: Option<&PathBuf>,
    support: &Path,
) -> ProfileLaunch {
    let profile = &host.profile;
    let memory = host.memory_prompt.is_some();
    let mut args = Vec::new();
    let mut env = Vec::new();
    if memory {
        env.push((ENV_CYPHER_MEMORY, "1".to_string()));
    }
    match host.effective_desktop_mode() {
        crate::DesktopControlMode::Off => {}
        crate::DesktopControlMode::Direct => {
            args.push("-e".into());
            args.push(support.join(support::DESKTOP_TOOLS).display().to_string());
            env.push((ENV_CYPHER_DESKTOP_CONTROL, "1".to_string()));
        }
        crate::DesktopControlMode::DelegatedRun => {
            args.push("-e".into());
            args.push(support.join(support::DESKTOP_TOOLS).display().to_string());
            env.push((ENV_CYPHER_DESKTOP_CONTROL, "run".to_string()));
        }
        crate::DesktopControlMode::SubRunner => {
            args.push("-e".into());
            args.push(support.join(support::DESKTOP_TOOLS).display().to_string());
            env.push((ENV_CYPHER_DESKTOP_CONTROL, "1".to_string()));
            if let Some(window) = host.desktop_image_window() {
                env.push((ENV_CYPHER_DESKTOP_IMAGE_WINDOW, window.to_string()));
            }
        }
    }
    if let Some(seed) = host
        .permission_seed
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        env.push((ENV_PERMISSION_SEED, seed.to_string()));
    }
    // Bot runs and passes see only their allowlist, even an empty one: an
    // absent `--tools` would hand them every tool ([`locked_tools`]).
    if let Some(locked) = locked_tools(profile) {
        args.push("--tools".into());
        args.push(locked.tools.join(","));
        if !locked.mcp {
            args.push("--no-mcp".into());
        }
    }
    match profile {
        RunProfile::Root => {}
        // Child-subagent semantics (Cypher-hosted child chats): the persisted
        // agent allowlist plus the messaging tools (and `request_permission`
        // beside file tools), and the child-mode env the subagents extension
        // keys on.
        RunProfile::Child(child) => {
            // A profile that names no tools runs the whole set, the one rule
            // every runtime starts a child from ([`child_tools`], [`run_tools`]):
            // no `--tools`, so the child's messaging and memory tools come with
            // the rest. It used to pass the messaging trio alone (an allowlist:
            // nothing else), while Claude and Antigravity passed no list.
            if let Some(tools) = child_tools(child, memory) {
                args.push("--tools".into());
                args.push(tools.join(","));
            }
            env.push((ENV_ROLE, ROLE_CHILD.to_string()));
            // The messaging channel is host-local and only exists for the
            // initial run; later child turns have no channel and the child's
            // messaging tools honestly report "unavailable".
            if let Some(channel_root) = &child.channel_root {
                env.push((ENV_CHANNEL_ROOT, channel_root.clone()));
            }
            env.push((ENV_RUN_ID, child.run_id.clone()));
            env.push((ENV_AGENT, child.agent.clone()));
            env.push((ENV_CHILD_INDEX, child.child_index.to_string()));
            // A read-only profile's bash runs in a read-only sandbox (owner, 2026-12-12).
            if child.read_only {
                env.push((ENV_ACCESS, "read-only".to_string()));
            }
        }
        // A bot run: its allowlist above (no shell or file access unless
        // the engine lists them, no subagents, MCP only through codemode or
        // tool_search when the engine lists one of them: the owner's own
        // chat), and the bot tools. The engine enforces the bot's scope
        // inside each bot tool.
        RunProfile::Bot(bot) => {
            args.push("-e".into());
            args.push(support.join(support::BOT_TOOLS).display().to_string());
            env.push((ENV_CYPHER_BOT_ID, bot.bot_id.clone()));
            if let Some(name) = bot
                .bot_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                env.push((ENV_CYPHER_BOT_NAME, name.to_string()));
            }
            // Always set, even empty: the extension then drops roots an
            // earlier run of this chat recorded.
            env.push((
                ENV_CYPHER_BOT_WORKSPACE_ROOTS,
                serde_json::to_string(&bot.workspace_roots).unwrap_or_else(|_| "[]".to_string()),
            ));
        }
        // A pass sees only its allowlist (the memory tools), like a bot.
        RunProfile::Memory(_) => {}
        // An ephemeral desktop sub-runner sees only the 4 desktop_* tools.
        RunProfile::DesktopSubRunner(_) => {}
    }
    if let Some(path) = append_prompt
        && host.appended_prompt().is_some()
    {
        args.push("--append-system-prompt".into());
        args.push(path.display().to_string());
    }
    ProfileLaunch { args, env }
}

/// Write the child agent's persisted system prompt to a 0600 temp file
/// (`--append-system-prompt` takes a path) and return it for later cleanup.
pub(super) fn write_temp_prompt(agent: &str, prompt: &str) -> std::io::Result<PathBuf> {
    let safe = agent.replace(
        |c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_',
        "_",
    );
    let dir = std::env::temp_dir().join(format!("pi-subagent-{safe}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("prompt.md");
    std::fs::write(&path, prompt)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

fn inject_engine_client(cmd: &mut Command, support: &Path) {
    cmd.env(
        "CYPHER_ENGINE_CLIENT_MODULE",
        support.join(support::ENGINE_CLIENT),
    );
}

/// Clear every [`RunProfile`] env var on `cmd`, so no child (including
/// discovery/probe processes) inherits another role's variables.
pub(crate) fn clear_profile_env(cmd: &mut Command) {
    for key in PROFILE_ENV {
        cmd.env_remove(key);
    }
}

// Do not put bearer material in argv, the environment, a file or Debug output.
// Only the spawned driver inherits this read end. The worker path instead uses
// a private field on its existing per-session stdin frame.
fn attach_desktop_grant(cmd: &mut Command, host: &RunHostContext) {
    #[cfg(unix)]
    if host.desktop_control_enabled()
        && let Some(grant) = &host.desktop_grant
    {
        use std::{io::Write, os::fd::AsRawFd};
        let Ok((reader, mut writer)) = std::io::pipe() else {
            return;
        };
        if reader.as_raw_fd() < 3
            || writer
                .write_all(grant.expose_to_driver().as_bytes())
                .is_err()
        {
            return; // unavailable handoff: the RPC refuses a missing credential
        }
        drop(writer);
        cmd.env("CYPHER_DESKTOP_GRANT_FD", reader.as_raw_fd().to_string());
        // SAFETY: reader is owned by this command. After fork, only fcntl
        // (async-signal-safe) is used, and only the child's descriptor changes.
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(reader.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = (cmd, host);
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn desktop_grant_reaches_only_the_driver_through_the_pipe() {
    let token = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    let host = RunHostContext {
        chat_id: Some("local".into()),
        desktop_prompt: Some(crate::DESKTOP_CONTROL_PROMPT.into()),
        desktop_grant: Some(crate::DesktopGrant::from_nonce(token.into())),
        ..Default::default()
    };
    let mut cmd = Command::new("node");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap());
    cmd.arg("-e").arg(
        r#"const fs = require("node:fs");
        const fd = Number(process.env.CYPHER_DESKTOP_GRANT_FD);
        const buf = Buffer.alloc(36);
        if (fs.readSync(fd,buf,0,36,null) !== 36) process.exit(1);
        fs.closeSync(fd);
        if (Object.values(process.env).includes(buf.toString())) process.exit(2);
        process.stdout.write(buf);"#,
    );
    attach_desktop_grant(&mut cmd, &host);
    assert!(!format!("{cmd:?}").contains(token));
    let out = cmd.output().await.unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, token.as_bytes());
}

/// The run profile's env (bot id, name and roots, memory switch, child role)
/// and the engine client module, on another runtime's process: the Claude
/// driver loads the same app-shipped bot/memory tool files Pi does, and
/// they key on the same variables. Cleared first, as for Pi. `support` is
/// the checked support folder ([`support_dir`]).
pub(crate) fn apply_profile_env(cmd: &mut Command, host: &RunHostContext, support: &Path) {
    clear_profile_env(cmd);
    attach_desktop_grant(cmd, host);
    for (key, value) in profile_launch(host, None, support).env {
        cmd.env(key, value);
    }
    inject_engine_client(cmd, support);
}

/// The support folder (`configured`, else a private temp folder) with every
/// file checked and restored right now ([`support::dir`]); call it once per
/// launch.
pub(crate) fn support_dir(configured: Option<&Path>) -> std::io::Result<PathBuf> {
    support::dir(configured)
}

/// The bot tools file (`bot-tools.ts`) in a checked support folder.
pub(crate) fn bot_tools_module(support: &Path) -> PathBuf {
    support.join(support::BOT_TOOLS)
}

/// The chat-rendering block's file (`chat-rendering.ts`) as written for Pi's
/// `--extension`; the Claude driver reads `CHAT_RENDERING` from it
/// (docs/design/commands.md §1.2).
pub(crate) fn chat_rendering_module(support: &Path) -> PathBuf {
    support.join(support::CHAT_RENDERING)
}

/// The `/explain` file (`explain.ts`) as written for Pi's `--extension`;
/// the Claude driver runs `/explain` from it (docs/design/commands.md §1.2).
pub(crate) fn explain_module(support: &Path) -> PathBuf {
    support.join(support::EXPLAIN)
}

/// The memory tools file (`memory.ts`) as written for Pi's `--extension`.
pub(crate) fn memory_tools_module(support: &Path) -> PathBuf {
    support.join(support::MEMORY)
}

/// The Computer Use v1 desktop tools file (`desktop-tools.ts`) in a checked support folder.
pub(crate) fn desktop_tools_module(support: &Path) -> PathBuf {
    support.join(support::DESKTOP_TOOLS)
}

/// The wire name of a sandbox level (`SandboxLevel`'s serde form).
/// What a process is launched with beyond its host context: the requested
/// model and thinking level, the permission level and GPT Fast mode.
/// Discovery processes launch with none.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Launch<'a> {
    pub model: Option<&'a str>,
    pub thinking: Option<&'a str>,
    pub sandbox: Option<SandboxLevel>,
    pub fast: Option<bool>,
}

impl<'a> Launch<'a> {
    /// A run's launch, from its request.
    pub fn of(request: &'a RunRequest) -> Self {
        Self {
            model: request.model.as_deref(),
            thinking: request.reasoning.map(thinking_level),
            sandbox: Some(request.sandbox),
            fast: request
                .model_options
                .get(cypher_proto::FAST_MODEL_OPTION)
                .and_then(serde_json::Value::as_bool),
        }
    }
}

fn permission_level(level: SandboxLevel) -> &'static str {
    level.wire()
}

/// Where a chat's live permission level is kept for its running Pi
/// (`policy/level.ts` `levelFile`): under the agent
/// directory's `cypher-permissions/`, which is the permission system's own
/// (config.ts `permissionSystemPatterns`): outside every sandbox's writable
/// roots, and on the floor for a file tool or a command that would write
/// it. The extension re-reads it before each decision, and takes a level
/// above the one it runs at only once the engine confirms it
/// (`PermissionLevel` on the agent socket), so a forged file can lower a
/// run's level but never raise it.
pub fn level_file(agent_dir: &std::path::Path, chat_id: &str) -> PathBuf {
    let safe: String = chat_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    agent_dir
        .join("cypher-permissions")
        .join("levels")
        .join(format!("{safe}.json"))
}

/// Whether the Runtime whose Pi package is `package_dir` (`<runtime>/pi`)
/// ships a permission extension that follows [`level_file`]: its
/// `extensions/cypher-permissions/level.ts`. An older Runtime's never reads
/// the file. (The library now lives in the Runtime's `policy/`; the package
/// script keeps this file as a re-export so the check still holds.)
pub fn follows_live_levels(package_dir: &std::path::Path) -> bool {
    package_dir.parent().is_some_and(|runtime| {
        runtime
            .join("extensions")
            .join("cypher-permissions")
            .join("level.ts")
            .is_file()
    })
}

/// Write `level` as `chat_id`'s live level ([`level_file`]), whole or not
/// at all (a temporary file renamed over it).
pub fn write_level_file(
    agent_dir: &std::path::Path,
    chat_id: &str,
    level: SandboxLevel,
) -> std::io::Result<()> {
    let path = level_file(agent_dir, chat_id);
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("level file has no folder"))?;
    std::fs::create_dir_all(dir)?;
    let body = serde_json::json!({
        "level": level.wire(),
        "at": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64),
    });
    let temporary = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("level"),
        std::process::id()
    ));
    std::fs::write(&temporary, format!("{body}\n"))?;
    std::fs::rename(&temporary, &path)
}

/// Resolve the pi CLI: `PI_EXECUTABLE` override, then the shared CLI resolver
/// (PATH + login-shell PATH + npm-global bins + node-version-manager bins).
pub(super) fn resolve_executable() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PI_EXECUTABLE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    crate::resolve_cli("pi")
}

impl PiHarness {
    pub(super) fn resolve_program(&self) -> Result<(PathBuf, Vec<String>), HarnessError> {
        let args = vec![
            "--mode".into(),
            "rpc".into(),
            "--session-dir".into(),
            self.session_dir.display().to_string(),
        ];
        if let Some(exe) = &self.executable {
            if exe.is_file() {
                return Ok((exe.clone(), args));
            }
            return Err(HarnessError::NotInstalled(format!(
                "Cypher Pi Runtime is not installed ({})",
                exe.display()
            )));
        }
        match resolve_executable() {
            Some(exe) => Ok((exe, args)),
            None => Err(HarnessError::NotInstalled(
                "pi (searched PATH, the login shell's PATH, npm global bins, and \
                 fnm/nvm/volta/pnpm/bun install dirs; install with \
                 `npm install -g @earendil-works/pi-coding-agent`; set \
                 PI_EXECUTABLE to override)"
                    .into(),
            )),
        }
    }

    /// Test seam: the `std::process::Command` a run would spawn — CLI args,
    /// PATH composition, cwd, and the bridge env — without spawning a child.
    /// Lets tests assert `CYPHER_ENGINE_SOCKET` (and child-env) injection
    /// deterministically.
    #[doc(hidden)]
    pub fn spawn_command(
        &self,
        cwd: Option<&str>,
        host: &RunHostContext,
        append_prompt: Option<&PathBuf>,
    ) -> Result<Command, HarnessError> {
        self.spawn_command_with_config(cwd, host, append_prompt, Launch::default())
    }

    /// Test seam for the exact command used by a normal run, including the
    /// requested model and thinking level. Starting Pi on the selected model
    /// avoids briefly initializing its persisted/default model and, more
    /// importantly, avoids racing RPC `set_model` against Pi's asynchronously
    /// populated model-catalog snapshot.
    #[doc(hidden)]
    pub fn spawn_run_command(
        &self,
        cwd: Option<&str>,
        host: &RunHostContext,
        append_prompt: Option<&PathBuf>,
        request: &RunRequest,
    ) -> Result<Command, HarnessError> {
        self.spawn_command_with_config(cwd, host, append_prompt, Launch::of(request))
    }

    fn spawn_command_with_config(
        &self,
        cwd: Option<&str>,
        host: &RunHostContext,
        append_prompt: Option<&PathBuf>,
        launch: Launch<'_>,
    ) -> Result<Command, HarnessError> {
        let Launch {
            model: requested_model,
            thinking: requested_thinking,
            sandbox,
            fast,
        } = launch;
        let (exe, mut args) = self.resolve_program()?;
        // Checked now, right before this launch: a folder emptied since the
        // last one is filled again (support.rs).
        let support = support_dir(self.support_dir.as_deref())?;
        if host.is_ephemeral_sub_runner() {
            // Ephemeral desktop sub-runner: never persist a Pi session file
            // and never load coding/chat/memory extensions — only
            // cypher-desktop-tools.ts (added by profile_launch below).
            if let Some(idx) = args.iter().position(|a| a == "--session-dir") {
                args.drain(idx..=(idx + 1).min(args.len() - 1));
            }
            args.push("--no-session".into());
        } else {
            for extension in [support::CHAT_RENDERING, support::EXPLAIN, support::MEMORY] {
                args.push("--extension".into());
                args.push(support.join(extension).display().to_string());
            }
        }
        let profile = profile_launch(host, append_prompt, &support);
        args.extend(profile.args);
        // A child profile is authoritative for model/thinking when it
        // supplies either launch value; otherwise the RunRequest value is
        // used, just like a root chat.
        let child = host.profile.child();
        let launch_model = child
            .and_then(|child| child.model.as_deref())
            .or(requested_model)
            .filter(|model| concrete_model(model));
        let launch_thinking = launch_model.and_then(|_| {
            child
                .and_then(|child| child.thinking.as_deref())
                .or(requested_thinking)
        });
        if let Some(model) = launch_model {
            args.push("--model".into());
            args.push(model.into());
        }
        if let Some(thinking) = launch_thinking {
            args.push("--thinking".into());
            args.push(thinking.into());
        }
        let mut cmd = Command::new(&exe);
        cmd.args(args);
        crate::compose_child_path(&mut cmd, &exe);
        if let Some(agent_dir) = &self.agent_dir {
            cmd.env(ENV_AGENT_DIR, agent_dir);
        }
        if let Some(package_dir) = &self.package_dir {
            cmd.env(ENV_PACKAGE_DIR, package_dir);
        }
        inject_engine_client(&mut cmd, &support);
        cmd.env_remove(ENV_PERMISSION_LEVEL);
        if let Some(level) = sandbox {
            cmd.env(ENV_PERMISSION_LEVEL, permission_level(level));
        }
        cmd.env_remove(ENV_FAST_MODE);
        if let Some(fast) = fast {
            cmd.env(ENV_FAST_MODE, if fast { "on" } else { "off" });
        }
        cmd.env_remove(ENV_OWNER_WORDS);
        if let Some(words) = host.owner_words.as_deref().filter(|w| !w.is_empty()) {
            cmd.env(ENV_OWNER_WORDS, words);
        }
        if let Some(cwd) = cwd.filter(|c| !c.is_empty()) {
            cmd.current_dir(cwd);
        }
        // Cypher bridge identity: the chat this run belongs to plus the local
        // engine IPC socket path (so the extension can StartSubagent +
        // WatchAgentEvents). Discovery processes pass an empty host context
        // and therefore never receive a parent chat id.
        cmd.env_remove(ENV_CYPHER_CHAT_ID);
        cmd.env_remove(ENV_CYPHER_TASK_ID);
        cmd.env_remove(ENV_CYPHER_ENGINE_SOCKET);
        cmd.env_remove(ENV_CYPHER_SUBAGENT_BRIDGE);
        cmd.env_remove("CYPHER_ENGINE_WS_URL");
        if let Some(chat_id) = host.chat_id.as_deref().filter(|s| !s.is_empty()) {
            cmd.env(ENV_CYPHER_CHAT_ID, chat_id);
        }
        if let Some(task_id) = host.task_id.as_deref().filter(|s| !s.is_empty()) {
            cmd.env(ENV_CYPHER_TASK_ID, task_id);
        }
        if let Some(url) = self.engine_socket.as_deref().filter(|s| !s.is_empty()) {
            cmd.env(ENV_CYPHER_ENGINE_SOCKET, url);
            cmd.env(ENV_CYPHER_SUBAGENT_BRIDGE, SUBAGENT_BRIDGE_VERSION);
        }
        // Profile env: cleared first, so no run inherits another role's.
        for key in PROFILE_ENV {
            cmd.env_remove(key);
        }
        for (key, value) in profile.env {
            cmd.env(key, value);
        }
        attach_desktop_grant(&mut cmd, host);
        Ok(cmd)
    }

    pub(super) async fn spawn_child(
        &self,
        cwd: Option<&str>,
        host: &RunHostContext,
        append_prompt: Option<&PathBuf>,
        launch: Launch<'_>,
    ) -> Result<(Child, crate::process::StderrTail), HarnessError> {
        let mut cmd = self.spawn_command_with_config(cwd, host, append_prompt, launch)?;
        // The live level starts as the one it launches with: a file a
        // previous run of the chat left says nothing about this one.
        if !host.is_ephemeral_sub_runner()
            && let (Some(agent_dir), Some(chat_id), Some(level)) = (
                self.agent_dir.as_deref(),
                host.chat_id.as_deref().filter(|id| !id.is_empty()),
                launch.sandbox,
            )
            && let Err(err) = write_level_file(agent_dir, chat_id, level)
        {
            tracing::warn!(chat = %chat_id, error = %err, "could not write the live level file");
        }
        let exe = cmd.as_std().get_program().to_string_lossy().into_owned();
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                HarnessError::NotInstalled(exe.clone())
            } else {
                HarnessError::Io(e)
            }
        })?;
        let stderr_tail = crate::process::StderrTail::default();
        if let Some(stderr) = child.stderr.take() {
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(%line, "pi stderr");
                    tail.push(&line);
                }
            });
        }
        Ok((child, stderr_tail))
    }

    /// Build the [`worker_pool::WorkerOpenSpec`] for one multiplexed session
    /// inside a shared Pi worker, mirroring [`Self::spawn_command_with_config`]
    /// and [`Self::spawn_child`] from the same launch rules.
    pub(super) fn worker_open_spec(
        &self,
        cwd: &str,
        host: &RunHostContext,
        append_system_prompt_text: Option<String>,
        launch: Launch<'_>,
    ) -> Result<worker_pool::WorkerOpenSpec, HarnessError> {
        let Launch {
            model: requested_model,
            thinking: requested_thinking,
            sandbox,
            fast,
        } = launch;
        let support = support_dir(self.support_dir.as_deref())?;
        let mut extensions = if host.is_ephemeral_sub_runner() {
            Vec::new()
        } else {
            vec![
                support.join(support::CHAT_RENDERING).display().to_string(),
                support.join(support::EXPLAIN).display().to_string(),
                support.join(support::MEMORY).display().to_string(),
            ]
        };
        if matches!(host.profile, RunProfile::Bot(_)) {
            extensions.push(support.join(support::BOT_TOOLS).display().to_string());
        }
        if host.desktop_control_enabled() {
            extensions.push(support.join(support::DESKTOP_TOOLS).display().to_string());
        }
        let profile = profile_launch(host, None, &support);
        let (tools, no_mcp) = if let Some(locked) = locked_tools(&host.profile) {
            (Some(locked.tools), !locked.mcp)
        } else if let RunProfile::Child(child) = &host.profile {
            (child_tools(child, host.memory_prompt.is_some()), false)
        } else {
            (None, false)
        };
        let child = host.profile.child();
        let launch_model = child
            .and_then(|c| c.model.as_deref())
            .or(requested_model)
            .filter(|model| concrete_model(model))
            .map(str::to_owned);
        let launch_thinking = launch_model.as_ref().and_then(|_| {
            child
                .and_then(|c| c.thinking.as_deref())
                .or(requested_thinking)
                .map(str::to_owned)
        });
        let mut env = HashMap::new();
        if let Some(agent_dir) = &self.agent_dir {
            env.insert(ENV_AGENT_DIR.to_string(), agent_dir.display().to_string());
        }
        if let Some(package_dir) = &self.package_dir {
            env.insert(
                ENV_PACKAGE_DIR.to_string(),
                package_dir.display().to_string(),
            );
        }
        env.insert(
            "CYPHER_ENGINE_CLIENT_MODULE".to_string(),
            support.join(support::ENGINE_CLIENT).display().to_string(),
        );
        if let Some(level) = sandbox {
            env.insert(
                ENV_PERMISSION_LEVEL.to_string(),
                permission_level(level).to_string(),
            );
        }
        if let Some(fast) = fast {
            env.insert(
                ENV_FAST_MODE.to_string(),
                if fast { "on" } else { "off" }.to_string(),
            );
        }
        if let Some(words) = host.owner_words.as_deref().filter(|w| !w.is_empty()) {
            env.insert(ENV_OWNER_WORDS.to_string(), words.to_string());
        }
        if let Some(chat_id) = host.chat_id.as_deref().filter(|s| !s.is_empty()) {
            env.insert(ENV_CYPHER_CHAT_ID.to_string(), chat_id.to_string());
        }
        if let Some(task_id) = host.task_id.as_deref().filter(|s| !s.is_empty()) {
            env.insert(ENV_CYPHER_TASK_ID.to_string(), task_id.to_string());
        }
        if let Some(url) = self.engine_socket.as_deref().filter(|s| !s.is_empty()) {
            env.insert(ENV_CYPHER_ENGINE_SOCKET.to_string(), url.to_string());
            env.insert(
                ENV_CYPHER_SUBAGENT_BRIDGE.to_string(),
                SUBAGENT_BRIDGE_VERSION.to_string(),
            );
        }
        for (key, value) in profile.env {
            env.insert(key.to_string(), value);
        }
        let mut permission_level_file = None;
        if !host.is_ephemeral_sub_runner()
            && let (Some(agent_dir), Some(chat_id)) = (
                self.agent_dir.as_deref(),
                host.chat_id.as_deref().filter(|id| !id.is_empty()),
            )
        {
            permission_level_file = Some(level_file(agent_dir, chat_id).display().to_string());
            if let Some(level) = sandbox
                && let Err(err) = write_level_file(agent_dir, chat_id, level)
            {
                tracing::warn!(chat = %chat_id, error = %err, "could not write the live level file");
            }
        }
        Ok(worker_pool::WorkerOpenSpec {
            desktop_grant: host
                .desktop_grant
                .clone()
                .filter(|_| host.desktop_control_enabled()),
            cwd: cwd.to_owned(),
            // Ephemeral desktop sub-runners use an in-memory Pi session.
            session_dir: if host.is_ephemeral_sub_runner() {
                String::new()
            } else {
                self.session_dir.display().to_string()
            },
            agent_dir: self.agent_dir.as_ref().map(|p| p.display().to_string()),
            package_dir: self.package_dir.as_ref().map(|p| p.display().to_string()),
            extensions,
            tools,
            no_mcp,
            append_system_prompt: None,
            append_system_prompt_text,
            model: launch_model,
            thinking: launch_thinking,
            permission_level_file,
            env,
        })
    }
}

#[cfg(test)]
mod level_tests {
    use super::*;

    #[test]
    fn a_live_level_is_written_where_the_extension_reads_it() {
        let root = tempfile::tempdir().unwrap();
        let agent = root.path().join("agent");
        // The extension's `levelFile`: the same folder and the same name.
        assert_eq!(
            level_file(&agent, "chat/../x y"),
            agent.join("cypher-permissions/levels/chat_.._x_y.json")
        );
        let runtime = root.path().join("runtime");
        let harness = PiHarness::new(root.path().join("sessions"))
            .with_runtime_environment(&agent, runtime.join("pi"));
        // A Runtime whose extension doesn't follow the file: nothing to tell.
        assert!(!harness.apply_level("c-1", SandboxLevel::DangerFullAccess));
        assert!(!level_file(&agent, "c-1").exists());
        std::fs::create_dir_all(runtime.join("extensions/cypher-permissions")).unwrap();
        std::fs::write(runtime.join("extensions/cypher-permissions/level.ts"), "").unwrap();
        assert!(harness.apply_level("c-1", SandboxLevel::DangerFullAccess));
        let read = |chat: &str| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(level_file(&agent, chat)).unwrap()).unwrap()
        };
        assert_eq!(read("c-1")["level"], "danger-full-access");
        assert!(harness.apply_level("c-1", SandboxLevel::WorkspaceWrite));
        assert_eq!(read("c-1")["level"], "workspace-write");
        // Nothing but the file is left in its folder.
        let names: Vec<_> = std::fs::read_dir(agent.join("cypher-permissions/levels"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["c-1.json"]);
        // No agent directory of its own: no file it would read.
        assert!(!PiHarness::new(root.path().join("s2")).apply_level("c-1", SandboxLevel::ReadOnly));
    }
}
