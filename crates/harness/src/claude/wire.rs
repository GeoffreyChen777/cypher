//! The driver wire (`protocol/vectors/agent-events-v1.json`): control
//! frames Rust writes on the driver's stdin, the driver frames it reads from
//! stdout, and the tool-call table the driver's mapper follows.
//!
//! Who maps tool calls: the DRIVER. Its `{"type":"event"}` lines already
//! carry the final `ToolCall` JSON (the vector file's `events` rows), and
//! Rust passes them through as they are. [`claude_typed_call`] is the Rust
//! half of the same table (`tool-kinds-v1.json`, `runtime: "claude"` rows):
//! the parity check the driver is tested against, and the decoder iOS and any
//! later Rust-side validation use. It is not applied to live events, so a
//! driver that knows a newer tool is never overruled by an older app.

use serde_json::{Map, Value, json};

use cypher_proto::{AgentEvent, TodoItem, ToolCall, UserInputAnswer, UserInputQuestion};

/// The wire major this harness speaks. A driver reporting another major is
/// refused at the handshake; a higher minor is additive and fine.
pub const WIRE_MAJOR: u64 = 1;

/// The prefix CC gives every tool of the driver's in-process `cypher` MCP
/// server. Stripped, the name is the Pi tool's (`pi_typed_call`).
pub const CYPHER_TOOL_PREFIX: &str = "mcp__cypher__";

/// One stdout line of the driver, decoded.
#[derive(Debug)]
pub enum DriverFrame {
    Ready {
        major: Option<u64>,
        minor: Option<u64>,
        versions: String,
    },
    Event(Box<AgentEvent>),
    PolicyAsk {
        request_id: String,
        questions: Vec<UserInputQuestion>,
        timeout_ms: Option<u64>,
    },
    AskWithdrawn {
        request_id: String,
    },
    Reaped(Value),
    /// The Antigravity driver (docs/design/antigravity.md §4): agy's sign-in
    /// state, sent instead of a session when agy wants a sign-in, and as the
    /// answer to `signIn`/`signOut`. Never carries a credential.
    Auth {
        signed_in: bool,
        methods: Vec<String>,
    },
    /// The Antigravity driver: Cypher's agy plugin is `missing` or `stale`
    /// (`want`: the bundle's version), so no session may start without the
    /// gate (§Q2).
    Plugin {
        state: String,
        want: Option<String>,
    },
    /// The Antigravity driver's answer to `listModels` (§Q5), as sent.
    AgyModels(Value),
    /// The Antigravity driver: per-turn `session/fork` with `forkAt` was
    /// rejected (e.g. `-32602` unknown `messageId` or agy `< 1.5.28`), so the
    /// engine should seamlessly fall back to a fresh handoff brief instead.
    ForkFallback {
        reason: String,
    },
    /// Driver-reported transition of in-memory / pending background activity
    /// (for example, pending background subagent outbox or delivery turns),
    /// wired into `RunControls::background_activity` so Layer 1's warm-pool
    /// reaper exempts parked sessions until settled.
    BackgroundActivity {
        active: bool,
    },
    /// A frame type this harness does not know (logged and ignored: the wire
    /// is forward compatible within a major).
    Unknown(String),
}

/// A line that is not a driver frame: not JSON, no `type`, or an `event` /
/// `policyAsk` whose payload does not decode. A protocol error, never a crash.
#[derive(Debug, PartialEq)]
pub struct BadFrame(pub String);

/// Decode one driver stdout line (a trailing `\r` is tolerated).
pub fn decode_line(line: &str) -> Result<DriverFrame, BadFrame> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let value: Value = serde_json::from_str(line)
        .map_err(|e| BadFrame(format!("driver line is not JSON ({e}): {}", clip(line))))?;
    decode_frame(value)
}

fn clip(line: &str) -> String {
    line.chars().take(200).collect()
}

/// Decode one driver frame.
pub fn decode_frame(value: Value) -> Result<DriverFrame, BadFrame> {
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| BadFrame(format!("driver frame without a type: {value}")))?
        .to_owned();
    let str_field = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| BadFrame(format!("driver `{kind}` frame without `{key}`")))
    };
    Ok(match kind.as_str() {
        "ready" => {
            let wire = value.get("wire");
            let num = |key: &str| wire.and_then(|w| w.get(key)).and_then(Value::as_u64);
            let part = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("?");
            // The agy driver names its runtime and sends `agy`/`acp` in
            // place of `sdk`/`cli` (docs/design/antigravity.md §4).
            let versions = if value.get("runtime").and_then(Value::as_str) == Some("agy") {
                format!(
                    "driver {} agy {} acp {}",
                    part("driver"),
                    part("agy"),
                    value.get("acp").and_then(Value::as_u64).unwrap_or(0)
                )
            } else {
                format!(
                    "driver {} sdk {} cli {}",
                    part("driver"),
                    part("sdk"),
                    part("cli")
                )
            };
            DriverFrame::Ready {
                major: num("major"),
                minor: num("minor"),
                versions,
            }
        }
        "event" => {
            let event = value
                .get("event")
                .cloned()
                .ok_or_else(|| BadFrame("driver event frame without `event`".into()))?;
            let event: AgentEvent = serde_json::from_value(event.clone()).map_err(|e| {
                BadFrame(format!(
                    "driver event does not decode ({e}): {}",
                    clip(&event.to_string())
                ))
            })?;
            DriverFrame::Event(Box::new(event))
        }
        "policyAsk" => {
            let questions = value
                .get("questions")
                .cloned()
                .ok_or_else(|| BadFrame("policyAsk without `questions`".into()))?;
            let questions: Vec<UserInputQuestion> = serde_json::from_value(questions)
                .map_err(|e| BadFrame(format!("policyAsk questions do not decode: {e}")))?;
            DriverFrame::PolicyAsk {
                request_id: str_field("requestId")?,
                questions,
                timeout_ms: value.get("timeoutMs").and_then(Value::as_u64),
            }
        }
        "askWithdrawn" => DriverFrame::AskWithdrawn {
            request_id: str_field("requestId")?,
        },
        "reaped" => DriverFrame::Reaped(value.get("groups").cloned().unwrap_or(Value::Null)),
        "auth" => DriverFrame::Auth {
            signed_in: str_field("state")? == "signedIn",
            methods: value
                .get("methods")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        },
        "plugin" => DriverFrame::Plugin {
            state: str_field("state")?,
            want: value.get("want").and_then(Value::as_str).map(str::to_owned),
        },
        "agyModels" => DriverFrame::AgyModels(value),
        "forkFallback" => DriverFrame::ForkFallback {
            reason: value
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("session/fork with fork point failed")
                .to_owned(),
        },
        "backgroundActivity" => {
            let active = value
                .get("active")
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    BadFrame("driver `backgroundActivity` frame without boolean `active`".into())
                })?;
            DriverFrame::BackgroundActivity { active }
        }
        _ => DriverFrame::Unknown(kind),
    })
}

/// The `start` frame: the session's config, written once right after
/// `ready` (camelCase; unknown keys are ignored by the driver).
#[derive(Debug, Clone)]
pub struct StartConfig {
    pub cwd: String,
    pub model: Option<String>,
    pub reasoning: Option<cypher_proto::ReasoningLevel>,
    /// The run's Fast mode request (`modelOptions.fast`); `None` asks for
    /// nothing, so the chat's own toggle stands (the driver's fast-mode.ts,
    /// as `CYPHER_FAST_MODE` unset on Pi).
    pub fast_mode: Option<bool>,
    pub sandbox: cypher_proto::SandboxLevel,
    pub resume: Option<String>,
    /// A fork (§9): resume `resume` with `forkSession: true`, cut after this
    /// CC assistant uuid when set.
    pub fork_session: bool,
    pub resume_session_at: Option<String>,
    /// A profile's tools as the names the driver offers (§4, §6.4;
    /// [`claude_tool_names`]): a child's, a bot thread's or a pass's
    /// (`crate::pi::locked_tools`); `None`: the chat's whole set.
    pub tools: Option<Vec<String>>,
    /// `false` for a one-shot run ([`crate::RunHostContext::one_shot`]): the
    /// driver passes the SDK's `persistSession: false` and writes no sidecar.
    pub persist_session: bool,
    pub append_system_prompt: Option<String>,
    pub mcp_servers: Map<String, Value>,
    pub bot_tools_module: Option<String>,
    pub memory_tools_module: Option<String>,
    pub desktop_tools_module: Option<String>,
    /// Computer Use tool mode (`"direct"` or `"run"`); omitted when desktop control is off.
    pub desktop_mode: Option<&'static str>,
    /// Sliding-window screenshot retention limit for dedicated desktop sub-runners.
    pub desktop_image_window: Option<usize>,
    /// The app's prompt files the engine loads into every Pi with `-e`
    /// (`chat-rendering.ts`, `explain.ts`): the driver puts the same blocks
    /// in a Claude chat's prompt and runs `/explain` from them
    /// (docs/design/commands.md §1.2).
    pub chat_rendering_module: Option<String>,
    pub explain_module: Option<String>,
}

impl StartConfig {
    pub fn frame(&self) -> Value {
        let mut config = json!({
            "cwd": self.cwd,
            "model": self.model,
            "reasoning": self.reasoning,
            "fastMode": self.fast_mode,
            "sandbox": self.sandbox,
            "resume": self.resume,
            "resumeSessionAt": self.resume_session_at,
            "forkSession": self.fork_session,
            "tools": self.tools,
            "persistSession": self.persist_session,
            // D2's fallback (probe d): CC's own ~/.claude.
            "configDir": null,
            "appendSystemPrompt": self.append_system_prompt,
            "mcpServers": self.mcp_servers,
            "botToolsModule": self.bot_tools_module,
            "memoryToolsModule": self.memory_tools_module,
            "desktopToolsModule": self.desktop_tools_module,
            "chatRenderingModule": self.chat_rendering_module,
            "explainModule": self.explain_module,
            "translation": null,
            // docs/design/commands.md §2.3: the only Claude Code commands
            // the driver passes through; it refuses CC's others.
            "nativeCommands": super::CC_COMMANDS,
        });
        if let Some(obj) = config.as_object_mut() {
            if let Some(mode) = self.desktop_mode {
                obj.insert("desktopMode".into(), json!(mode));
            }
            if let Some(window) = self.desktop_image_window {
                obj.insert("desktopImageWindow".into(), json!(window));
            }
        }
        json!({
            "type": "start",
            "config": config,
        })
    }
}

pub fn send_frame(uuid: &str, text: &str, attachments: &[String]) -> Value {
    json!({ "type": "send", "uuid": uuid, "text": text, "attachments": attachments })
}

pub fn answer_frame(request_id: &str, answers: &[UserInputAnswer]) -> Value {
    json!({ "type": "answer", "requestId": request_id, "answers": answers })
}

pub fn level_frame(sandbox: cypher_proto::SandboxLevel) -> Value {
    json!({ "type": "level", "sandbox": sandbox })
}

/// The `/` menu's Fast mode toggle for a live driver (§7.1: `level
/// {fastMode}` sets a value; `/fast` would be a prompt that flips it).
pub fn fast_mode_frame(enabled: bool) -> Value {
    json!({ "type": "level", "fastMode": enabled })
}

/// A profile's Pi tool names (`agents/<name>.md` `tools`, §6.4; a bot
/// thread's allowlist) as the names a Claude chat offers, through §4's
/// table: Pi's `read`/`find` and web tools are CC's built-ins (D3; Pi's
/// `url_context` reads a page as CC's `WebFetch` does, commands.md §1.3),
/// `todo` is `TodoWrite`, everything else is the Cypher tool of that name
/// (`mcp__cypher__<name>`); an `mcp__…` name or a CC built-in name passes as
/// written. Order kept, duplicates dropped.
pub fn claude_tool_names(pi_tools: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in pi_tools.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        let mapped = match name {
            "read" => "Read".to_owned(),
            "find" | "glob" => "Glob".to_owned(),
            "web_search" | "websearch" => "WebSearch".to_owned(),
            "web_fetch" | "webfetch" | "url_context" => "WebFetch".to_owned(),
            "todo" | "todo_write" => "TodoWrite".to_owned(),
            _ if name.starts_with("mcp__") => name.to_owned(),
            _ if name.chars().next().is_some_and(char::is_uppercase) => name.to_owned(),
            _ => format!("{CYPHER_TOOL_PREFIX}{name}"),
        };
        if !out.contains(&mapped) {
            out.push(mapped);
        }
    }
    out
}

pub fn interrupt_frame() -> Value {
    json!({ "type": "interrupt" })
}

pub fn close_frame() -> Value {
    json!({ "type": "close" })
}

/// The `tool-kinds-v1.json` table for `runtime: "claude"`: CC's built-ins
/// by their own input names, `mcp__cypher__<tool>` as the Pi tool `<tool>`,
/// any other `mcp__` name as an owner's MCP server tool (`mcp_servers` gives
/// the names Settings shows), everything else `Unknown` with CC's internal
/// `__…` keys dropped from the input.
pub fn claude_typed_call(name: &str, input: &Value, mcp_servers: &[String]) -> ToolCall {
    if let Some(bare) = name.strip_prefix(CYPHER_TOOL_PREFIX) {
        return crate::pi::typed_call(bare, input, mcp_servers);
    }
    let arg = |key: &str| -> Option<String> {
        input
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    match name {
        "Read" => ToolCall::ReadFile {
            path: arg("file_path").unwrap_or_default(),
        },
        "Glob" => ToolCall::Glob {
            pattern: arg("pattern").unwrap_or_default(),
        },
        "WebSearch" if arg("query").is_some() => ToolCall::WebSearch {
            query: arg("query").unwrap_or_default(),
        },
        "WebFetch" if arg("url").is_some() => ToolCall::WebFetch {
            url: arg("url").unwrap_or_default(),
            prompt: arg("prompt"),
        },
        "TodoWrite" => ToolCall::Todo {
            items: input
                .get("todos")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|todo| TodoItem {
                    text: todo
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    done: todo.get("status").and_then(Value::as_str) == Some("completed"),
                })
                .collect(),
        },
        _ if name.starts_with("mcp__") => crate::pi::typed_call(name, input, mcp_servers),
        _ => ToolCall::Unknown {
            name: name.to_owned(),
            input: Some(without_internal_keys(input)),
        },
    }
}

/// CC adds `__artifact…` bookkeeping keys to some tool inputs; they are not
/// the model's input and never reach the transcript.
fn without_internal_keys(input: &Value) -> Value {
    match input {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| !key.starts_with("__"))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}
