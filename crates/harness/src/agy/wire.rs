//! The Antigravity driver's start config and the model/effort mapping
//! (docs/design/antigravity.md §4, §Q5). Every other frame is the Claude
//! driver's ([`crate::claude::wire`]).

use serde_json::{Map, Value, json};

use cypher_proto::{Model, ReasoningLevel, SandboxLevel};

/// The levels agy's `thought_level` offers, as Cypher's (§Q5).
pub const AGY_LEVELS: [ReasoningLevel; 4] = [
    ReasoningLevel::Low,
    ReasoningLevel::Medium,
    ReasoningLevel::High,
    ReasoningLevel::XHigh,
];

/// The model id prefix a client may put on an agy model (`antigravity/<id>`);
/// the driver is given the bare id.
pub const MODEL_PREFIX: &str = "antigravity/";

/// Cypher's effort as agy's `thought_level` (§Q5, updated for 1.5.31+ / 1.6.7):
/// `Minimal` forwards `"minimal"` (which the 1.6.7+ driver maps to `"none"` when
/// the active model offers it and safely downgrades to `"low"` otherwise, and
/// which older drivers map to `"low"`). `Max`/`Ultra` and legacy high tiers
/// forward `"max"` (mapped to `"max"` when offered, else `"xhigh"`, and `"xhigh"`
/// on older drivers).
pub fn agy_level(level: ReasoningLevel) -> &'static str {
    match level {
        ReasoningLevel::Minimal => "minimal",
        ReasoningLevel::Low => "low",
        ReasoningLevel::Medium => "medium",
        ReasoningLevel::High => "high",
        ReasoningLevel::XHigh => "xhigh",
        ReasoningLevel::Max
        | ReasoningLevel::Ultra
        | ReasoningLevel::Ultracode
        | ReasoningLevel::Ultrathink => "max",
    }
}

/// agy's `thought_level` value as Cypher's level (unknown: none).
pub fn cypher_level(level: &str) -> Option<ReasoningLevel> {
    match level {
        "none" | "minimal" => Some(ReasoningLevel::Minimal),
        "low" => Some(ReasoningLevel::Low),
        "medium" => Some(ReasoningLevel::Medium),
        "high" => Some(ReasoningLevel::High),
        "xhigh" => Some(ReasoningLevel::XHigh),
        "max" => Some(ReasoningLevel::Max),
        _ => None,
    }
}

/// The agy model a pick names: `antigravity/<id>` or a bare id; blank: none
/// (agy's own default).
pub fn agy_model(model: Option<&str>) -> Option<String> {
    let model = model?.trim();
    let model = model.strip_prefix(MODEL_PREFIX).unwrap_or(model);
    (!model.is_empty()).then(|| model.to_owned())
}

/// agy's account tier: its id (`free-tier`) and, when agy names it, its
/// display name ("Antigravity Starter Quota").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyTier {
    pub id: String,
    pub name: Option<String>,
}

/// The tier in an `agyModels` frame. agy 1.5.25 sends it with `session/new`
/// as `_meta.antigravity.tier = {name, id, upgradeUri}` and the driver
/// forwards that object; a plain string (an older driver, the fake agy)
/// reads as its id. Reading only the string form left the tier null on
/// every real agy (3a finding 2).
pub fn agy_tier(frame: &Value) -> Option<AgyTier> {
    let non_empty = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let tier = frame.get("tier")?;
    if let Some(id) = non_empty(Some(tier)) {
        return Some(AgyTier { id, name: None });
    }
    let name = non_empty(tier.get("name"));
    let id = non_empty(tier.get("id")).or_else(|| name.clone())?;
    Some(AgyTier { id, name })
}

/// The model a new agy chat starts on, by the account's tier class (owner
/// decision A16b, round 7): the free quota's model on a free tier, the
/// flagship on a paid one. Every client's default is the catalogue's first
/// row (desktop `pickers::pure::default_model`, iOS the group's first row),
/// so [`models_from_frame`] leads with this row. A tier whose pick agy does
/// not list (or no tier at all) keeps agy's own order.
pub const AGY_DEFAULT_MODELS: &[(AgyTierClass, &str)] = &[
    (AgyTierClass::Free, "gemini-4-hydrogen"),
    (AgyTierClass::Paid, "gemini-4-neon"),
];

/// agy's tier ids that are a free quota; any other tier is a paid plan
/// (agy 1.5.25 names `free-tier`; the owner's account reports `g1-ultra-tier`).
pub const AGY_FREE_TIER_IDS: &[&str] = &["free-tier"];

/// Free quota or a paid plan: what picks the default model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyTierClass {
    Free,
    Paid,
}

impl AgyTier {
    pub fn class(&self) -> AgyTierClass {
        if AGY_FREE_TIER_IDS.contains(&self.id.as_str()) {
            AgyTierClass::Free
        } else {
            AgyTierClass::Paid
        }
    }
}

/// The model catalogue from an `agyModels` frame
/// (`{models:[{id,name,levels}], current, tier}`): one row per agy model,
/// under its bare id, with the levels agy offers for it. The tier is said
/// once, in the picker's Antigravity group header (`Model::group_detail`),
/// by the name agy gives it ("Antigravity Starter Quota"); a bare tier id
/// (`g1-ultra-tier`) means nothing to the owner, so it is left out (audit
/// A16c). The row for the tier's default model ([`AGY_DEFAULT_MODELS`])
/// comes first (A16b).
pub fn models_from_frame(frame: &Value) -> Vec<Model> {
    let tier = agy_tier(frame);
    let group_detail = tier.as_ref().and_then(|tier| tier.name.clone());
    let mut models: Vec<Model> = frame
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let id = model.get("id").and_then(Value::as_str)?.trim();
            if id.is_empty() {
                return None;
            }
            let mut levels: Vec<ReasoningLevel> = model
                .get("levels")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(cypher_level)
                .collect();
            levels.sort();
            levels.dedup();
            Some(Model {
                id: id.to_owned(),
                label: model
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or(id)
                    .to_owned(),
                // The picker names the runtime under each row.
                description: None,
                reasoning_levels: levels,
                options: Vec::new(),
                group_detail: group_detail.clone(),
            })
        })
        .collect();
    let default = tier.map(|tier| tier.class()).and_then(|class| {
        AGY_DEFAULT_MODELS
            .iter()
            .find(|(c, _)| *c == class)
            .map(|(_, id)| *id)
    });
    if let Some(ix) = default.and_then(|id| models.iter().position(|m| m.id == id)) {
        let row = models.remove(ix);
        models.insert(0, row);
    }
    models
}

/// The `start` frame of an Antigravity run (camelCase; Claude-only keys are
/// absent, agy-only keys per design §4).
#[derive(Debug, Clone)]
pub struct StartConfig {
    pub cwd: String,
    pub model: Option<String>,
    /// agy's `thought_level` value ([`agy_level`]).
    pub reasoning: Option<&'static str>,
    pub sandbox: SandboxLevel,
    pub resume: Option<String>,
    /// The agy session to `session/fork` from (a fork's first run).
    pub fork_from: Option<String>,
    /// Per-turn fork cut point (`agy` ACP `messageId`, e.g. `"step-5"`,
    /// agy 1.5.28+ `_meta.jetbrains.air.fork.messageId`). Omitted for whole-
    /// session forks.
    pub fork_at: Option<String>,
    /// A locked profile's Cypher tools (Pi names); `None`: the chat's set.
    pub tools: Option<Vec<String>>,
    pub persist_session: bool,
    pub append_system_prompt: Option<String>,
    pub mcp_servers: Map<String, Value>,
    pub bot_tools_module: Option<String>,
    pub memory_tools_module: Option<String>,
    pub desktop_tools_module: Option<String>,
    /// Computer Use tool exposure mode (`"direct"` or `"run"`), omitted when inactive.
    pub desktop_mode: Option<&'static str>,
    /// Sliding-window screenshot retention limit for dedicated desktop sub-runs.
    pub desktop_image_window: Option<usize>,
    pub chat_rendering_module: Option<String>,
    pub explain_module: Option<String>,
    /// The owner's agy (Rust's detection).
    pub agy_path: String,
    /// Always false for a run that reaches a driver (§Q8; the harness
    /// refuses a peer run before spawning); the driver refuses `true`.
    pub peer_run: bool,
}

impl StartConfig {
    pub fn frame(&self) -> Value {
        let mut config = json!({
            "cwd": self.cwd,
            "model": self.model,
            "reasoning": self.reasoning,
            "sandbox": self.sandbox,
            "resume": self.resume,
            "forkFrom": self.fork_from,
            "tools": self.tools,
            "persistSession": self.persist_session,
            "appendSystemPrompt": self.append_system_prompt,
            "mcpServers": self.mcp_servers,
            "botToolsModule": self.bot_tools_module,
            "memoryToolsModule": self.memory_tools_module,
            "desktopToolsModule": self.desktop_tools_module,
            "chatRenderingModule": self.chat_rendering_module,
            "explainModule": self.explain_module,
            "agyPath": self.agy_path,
            "peerRun": self.peer_run,
            "nativeCommands": super::AGY_COMMANDS,
        });
        if let Some(obj) = config.as_object_mut() {
            if let Some(fork_at) = self.fork_at.as_deref().filter(|s| !s.is_empty()) {
                obj.insert("forkAt".into(), json!(fork_at));
            }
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

/// `listModels {cwd}`: the probe driver's catalogue request.
pub fn list_models_frame(cwd: &str) -> Value {
    json!({ "type": "listModels", "cwd": cwd })
}

/// `signIn {method}`: ACP `authenticate` through the probe driver (the
/// headless fallback; agy opens the browser itself).
pub fn sign_in_frame(method: &str) -> Value {
    json!({ "type": "signIn", "method": method })
}

/// `signOut`: ACP `logout` through the probe driver.
pub fn sign_out_frame() -> Value {
    json!({ "type": "signOut" })
}

/// agy tools that report the live plan: (tool, list arg, item text arg, item
/// status arg). `update_steps` recorded live 2026-12-11
/// (`protocol/vectors/agy-update-steps-v1.json`).
pub const AGY_PLAN_TOOLS: &[(&str, &str, &str, &str)] =
    &[("update_steps", "steps", "title", "status")];

/// A plan step's status: (status, done, kept in the text). `TodoItem` has
/// only `text` and `done`, so a status it cannot carry (skipped, failed, or
/// one not listed) is kept as `<title> (<status>)` with the step open.
pub const AGY_STEP_STATUS: &[(&str, bool, bool)] = &[
    ("pending", false, false),
    ("in_progress", false, false),
    ("done", true, false),
    ("skipped", false, true),
    ("failed", false, true),
];

/// agy's lazy MCP calls: (tool, server arg, tool arg, arguments arg)
/// (`call_mcp_tool`, read from agy 1.5.25's binary; the driver's
/// agy-driver/tool-kinds.ts `AGY_MCP_CALLS`).
pub const AGY_MCP_CALLS: &[(&str, &str, &str, &str)] =
    &[("call_mcp_tool", "ServerName", "ToolName", "Arguments")];

/// Drop agy's own label (`toolSummary`), which is never part of a call's input
/// (the driver's `agyInput`).
fn strip_agy_labels(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| key.as_str() != "toolSummary")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn is_cypher_server(server: &str) -> bool {
    matches!(server, "cypher" | "cypher-antigravity_cypher")
}

/// The call a lazy MCP call makes, `(server, tool, arguments)`: when the
/// server is Cypher's or one of `mcp_servers` and both names are readable;
/// the arguments an object or a JSON string of one (else `{}`), with agy's
/// label keys dropped. The driver's `agyMcpCall`, which the policy decides by too.
fn agy_mcp_call(
    name: &str,
    input: &Value,
    mcp_servers: &[String],
) -> Option<(String, String, Value)> {
    let (_, server_key, tool_key, args_key) = AGY_MCP_CALLS.iter().find(|row| row.0 == name)?;
    let server = input.get(*server_key)?.as_str().filter(|s| !s.is_empty())?;
    let tool = input.get(*tool_key)?.as_str().filter(|s| !s.is_empty())?;
    if !is_cypher_server(server) && !mcp_servers.iter().any(|known| known == server) {
        return None;
    }
    let args = match input.get(*args_key) {
        Some(Value::String(text)) => serde_json::from_str(text).ok(),
        other => other.cloned(),
    }
    .filter(Value::is_object)
    .map(|value| strip_agy_labels(&value))
    .unwrap_or_else(|| Value::Object(Default::default()));
    Some((server.to_owned(), tool.to_owned(), args))
}

/// The `tool-kinds-v1.json` table for `runtime: "agy"`: agy's own tools by
/// their recorded input names, `mcp_cypher_<tool>` as the Pi tool `<tool>`,
/// `mcp_<server>_<tool>` of an owner's MCP server (`mcp_servers`, longest
/// name first) as that server's tool with agy's `toolSummary` dropped, and
/// everything else `Unknown`. As for Claude, the DRIVER maps live events;
/// this is the Rust half of the same table (the parity check).
///
/// A plan tool ([`AGY_PLAN_TOOLS`]) is the live plan, as Claude's
/// `TodoWrite`: `Todo` items, reported under `LIVE_PLAN_TOOL_ID` by the
/// driver (agy-driver/tool-kinds.ts `AGY_PLAN_TOOLS`, `AGY_STEP_STATUS`).
pub fn agy_typed_call(name: &str, input: &Value, mcp_servers: &[String]) -> cypher_proto::ToolCall {
    use cypher_proto::ToolCall;
    if let Some((_, list, text, status)) = AGY_PLAN_TOOLS.iter().find(|row| row.0 == name) {
        return ToolCall::Todo {
            items: input
                .get(*list)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|item| {
                    let title = item.get(*text).and_then(Value::as_str).unwrap_or_default();
                    let status = item
                        .get(*status)
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let known = AGY_STEP_STATUS.iter().find(|row| row.0 == status);
                    let shown = !status.is_empty() && known.is_none_or(|row| row.2);
                    cypher_proto::TodoItem {
                        text: if shown {
                            format!("{title} ({})", status.replace('_', " "))
                        } else {
                            title.to_owned()
                        },
                        done: known.is_some_and(|row| row.1),
                    }
                })
                .collect(),
        };
    }
    let arg = |key: &str| -> Option<String> {
        input
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    // agy's own label on every call is never part of a call's input (as the driver's `agyInput`).
    let input = &strip_agy_labels(input);
    // A lazy MCP call is the call it makes, as its eager `mcp_<server>_<tool>` form.
    if let Some((server, tool, args)) = agy_mcp_call(name, input, mcp_servers) {
        return if is_cypher_server(&server) {
            crate::pi::typed_call(&tool, &args, mcp_servers)
        } else {
            ToolCall::Mcp {
                server,
                tool,
                input: Some(args),
            }
        };
    }
    if let Some(bare) = name
        .strip_prefix("mcp_cypher-antigravity_cypher_")
        .or_else(|| name.strip_prefix("mcp_cypher_"))
    {
        return crate::pi::typed_call(bare, input, mcp_servers);
    }
    if let Some(rest) = name.strip_prefix("mcp_") {
        let mut servers: Vec<&String> = mcp_servers.iter().collect();
        servers.sort_by_key(|server| std::cmp::Reverse(server.len()));
        for server in servers {
            if let Some(tool) = rest
                .strip_prefix(server.as_str())
                .and_then(|tail| tail.strip_prefix('_'))
                .filter(|tool| !tool.is_empty())
            {
                return ToolCall::Mcp {
                    server: server.clone(),
                    tool: tool.to_owned(),
                    input: Some(input.clone()),
                };
            }
        }
    }
    match name {
        "run_command" if arg("CommandLine").is_some() => ToolCall::Exec {
            command: arg("CommandLine").unwrap_or_default(),
        },
        "read_file" if arg("Path").is_some() => ToolCall::ReadFile {
            path: arg("Path").unwrap_or_default(),
        },
        "write_file" if arg("Path").is_some() => ToolCall::WriteFile {
            path: arg("Path").unwrap_or_default(),
            content: input
                .get("Content")
                .and_then(Value::as_str)
                .map(str::to_owned),
        },
        _ => ToolCall::Unknown {
            name: name.to_owned(),
            input: Some(input.clone()),
        },
    }
}
