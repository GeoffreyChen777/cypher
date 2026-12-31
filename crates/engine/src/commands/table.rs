//! The command table (docs/design/commands.md §2.2): every Cypher command,
//! one definition for every runtime, with each runtime's class and how it
//! runs there. `protocol/vectors/commands-v1.json` `table` is this table
//! (`crates/engine/tests/it/commands/table.rs`).

use cypher_proto::{CommandChoice, CommandKind, HarnessId, SlashCommand};

/// The runtime a chat's turns run on: the table's per-runtime columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    Pi,
    Claude,
    /// Antigravity (docs/design/antigravity.md §Q6). Not yet a column of
    /// `commands-v1.json` (the clients' vector); its rows are pinned by
    /// this crate's tests.
    Agy,
}

impl Runtime {
    /// The runtime a harness id runs on; `None` for retired and test
    /// harnesses, which have no table.
    pub fn of(harness: HarnessId) -> Option<Self> {
        match harness {
            HarnessId::Pi => Some(Self::Pi),
            HarnessId::ClaudeCode => Some(Self::Claude),
            HarnessId::Antigravity => Some(Self::Agy),
            _ => None,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Claude => "claude",
            Self::Agy => "agy",
        }
    }
}

/// How a command runs on one runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run {
    /// Class 1, run by the engine itself.
    Engine,
    /// Class 1, answered by the shared capability layer in the runtime
    /// (`pi-runtime/tools/`, `pi-runtime/features/`): the text goes there.
    Shared,
    /// Class 1, a page the client opens; typed text that reaches the
    /// engine goes to the runtime when it has the command (`pass`), else
    /// is answered with the row's client note.
    Client { pass: bool },
    /// Class 1 or 2, the runtime's own implementation (`how` names it).
    Runtime(&'static str),
    /// Class 3: not on this runtime yet, and why. The `/` menu greys it
    /// with the reason.
    Unavailable(&'static str),
    /// Class 3 that this runtime will never run (another runtime's command):
    /// left out of the `/` menu on every runtime, so the menu lists only what
    /// can run or is still to come (owner decision A18, round 7; round 8 for
    /// Claude's `/export-html` and `/subagent-config`). `Unavailable` is only
    /// for a command still to come. Typed, it is answered
    /// with the reason like any class-3 row.
    Absent(&'static str),
}

impl Run {
    /// The wire's informational `run`, `None` for class 3.
    pub fn label(self, runtime: Runtime) -> Option<String> {
        match self {
            Self::Engine => Some("engine".into()),
            Self::Shared => Some("shared".into()),
            Self::Client { .. } => Some("client".into()),
            Self::Runtime(how) => Some(format!("{}:{how}", runtime.key())),
            Self::Unavailable(_) | Self::Absent(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ChoiceDef {
    pub value: &'static str,
    pub label: Option<&'static str>,
    pub description: &'static str,
    pub takes_text: bool,
}

const fn choice(value: &'static str, description: &'static str) -> ChoiceDef {
    ChoiceDef {
        value,
        label: None,
        description,
        takes_text: false,
    }
}

const fn level(value: &'static str, label: &'static str, description: &'static str) -> ChoiceDef {
    ChoiceDef {
        value,
        label: Some(label),
        description,
        takes_text: false,
    }
}

/// One table row.
#[derive(Debug, Clone, Copy)]
pub struct CommandDef {
    pub name: &'static str,
    pub description: &'static str,
    pub hint: Option<&'static str>,
    pub choices: &'static [ChoiceDef],
    pub group: &'static str,
    pub icon: &'static str,
    pub badge: Option<&'static str>,
    pub shown_by_default: bool,
    /// Class 2 (one name, each runtime's own) rather than class 1.
    pub runtime_command: bool,
    /// What a `client` row's typed text is answered with where the runtime
    /// has no such command.
    pub client_note: Option<&'static str>,
    pub pi: Run,
    pub claude: Run,
    pub agy: Run,
}

impl CommandDef {
    pub fn run_on(&self, runtime: Runtime) -> Run {
        match runtime {
            Runtime::Pi => self.pi,
            Runtime::Claude => self.claude,
            Runtime::Agy => self.agy,
        }
    }

    pub fn class_on(&self, runtime: Runtime) -> u8 {
        match self.run_on(runtime) {
            Run::Unavailable(_) | Run::Absent(_) => 3,
            Run::Runtime(_) if self.runtime_command => 2,
            _ => 1,
        }
    }

    pub fn kind(&self) -> CommandKind {
        if self.runtime_command {
            CommandKind::Runtime
        } else {
            CommandKind::Cypher
        }
    }

    /// The row as `ListCommands {table: 1}` sends it for `runtime`.
    pub fn wire(&self, runtime: Runtime) -> SlashCommand {
        let run = self.run_on(runtime);
        SlashCommand {
            name: self.name.into(),
            description: self.description.into(),
            input_hint: self.hint.map(str::to_owned),
            kind: Some(self.kind()),
            unavailable: match run {
                Run::Unavailable(reason) | Run::Absent(reason) => Some(reason.into()),
                _ => None,
            },
            choices: self
                .choices
                .iter()
                .map(|choice| CommandChoice {
                    value: choice.value.into(),
                    label: choice.label.map(str::to_owned),
                    description: choice.description.into(),
                    takes_text: choice.takes_text,
                })
                .collect(),
            group: Some(self.group.into()),
            icon: Some(self.icon.into()),
            badge: self.badge.map(str::to_owned),
            shown_by_default: self.shown_by_default,
            run: run.label(runtime),
            space_id: None,
        }
    }
}

const ORCHESTRATE: [ChoiceDef; 3] = [
    choice("on", "Let the main agent delegate to subagents"),
    choice("off", "Use subagents only when asked"),
    choice("status", "Show the current setting"),
];

const EXPLAIN: [ChoiceDef; 3] = [
    choice("on", "Write the explainer now and keep it up to date"),
    choice("off", "Stop updating the explainer"),
    choice("status", "Show whether the explainer is on"),
];

/// Why `/goal` is greyed on a Claude chat whose host's Runtime has no goal
/// tools yet (docs/design/commands.md §3.9).
pub const GOAL_NEEDS_RUNTIME: &str = "Needs a newer Pi Runtime";

// pi-goal's own completions and wording.
const GOAL: [ChoiceDef; 5] = [
    choice("status", "Show the current goal"),
    choice("pause", "Pause the active goal"),
    choice("resume", "Resume a stopped or budget-limited goal"),
    choice("clear", "Clear the current goal"),
    ChoiceDef {
        value: "edit",
        label: None,
        description: "Edit the current goal objective",
        takes_text: true,
    },
];

const FAST: [ChoiceDef; 2] = [
    choice("on", "Turn Fast mode on"),
    choice("off", "Turn Fast mode off"),
];

const SCRIPTS: [ChoiceDef; 2] = [
    choice("on", "Let the agent run several tools in one script"),
    choice("off", "One tool call at a time"),
];

/// The permission levels, strictest first (the desktop's
/// `pickers::PERMISSION_LEVELS`).
pub const PERMISSIONS: [ChoiceDef; 3] = [
    level(
        "ask",
        "Ask before edits",
        "Reads freely; every change needs your OK",
    ),
    level(
        "project",
        "Edit project",
        "Edits this project; asks before touching anything else",
    ),
    level(
        "full",
        "Full access",
        "No sandbox or review; only the riskiest actions still ask",
    ),
];

const PROVIDER: [ChoiceDef; 1] = [choice("add", "Add a provider in Settings")];

const OPENS_ON_THE_DESKTOP: &str = "Opens on the desktop";

/// Why `/topic` is greyed outside a workspace's own chat
/// (docs/design/workspace-segments.md §8.4).
pub const TOPIC_OUTSIDE_WORKSPACE: &str = "Starts a new topic in a workspace's own chat";

/// The reason a row is greyed in every chat but a workspace's own: `None`
/// for a row every chat may run.
pub fn workspace_chat_only(name: &str) -> Option<&'static str> {
    (name == "topic").then_some(TOPIC_OUTSIDE_WORKSPACE)
}
const OPENS_SETTINGS: &str = "Opens Settings on the desktop";

/// The table, in its display order within each group (clients order the
/// groups themselves).
pub const TABLE: &[CommandDef] = &[
    CommandDef {
        name: "compact",
        description: "Compact the conversation context",
        hint: Some("custom instructions"),
        choices: &[],
        group: "conversation",
        icon: "foldVertical",
        badge: Some("context"),
        shown_by_default: true,
        runtime_command: true,
        client_note: None,
        pi: Run::Runtime("compact"),
        claude: Run::Runtime("compact"),
        agy: Run::Runtime("compact"),
    },
    CommandDef {
        name: "usage",
        description: "Show session token usage and account quota",
        hint: None,
        choices: &[],
        group: "conversation",
        icon: "pulse",
        badge: None,
        shown_by_default: true,
        runtime_command: true,
        client_note: None,
        pi: Run::Absent("Usage runs in Antigravity chats only"),
        claude: Run::Absent("Usage runs in Antigravity chats only"),
        agy: Run::Runtime("usage"),
    },
    CommandDef {
        name: "export-html",
        description: "Export the session to an HTML file",
        hint: Some("output path"),
        choices: &[],
        group: "conversation",
        icon: "archiveUp",
        badge: None,
        shown_by_default: false,
        runtime_command: true,
        client_note: None,
        pi: Run::Runtime("export-html"),
        claude: Run::Absent("Export runs in Pi chats only"),
        agy: Run::Absent("Export runs in Pi chats only"),
    },
    CommandDef {
        name: "explain",
        description: "Explain this session's work in a page that keeps up with the chat",
        hint: None,
        choices: &EXPLAIN,
        group: "conversation",
        icon: "document",
        badge: Some("explain"),
        shown_by_default: true,
        runtime_command: false,
        client_note: None,
        pi: Run::Runtime("explain"),
        // The Claude and Antigravity drivers run the app's explain.ts (commands.md §1.2).
        claude: Run::Runtime("explain"),
        agy: Run::Runtime("explain"),
    },
    CommandDef {
        name: "memory",
        description: "What agents remember for this session's project",
        hint: None,
        choices: &[],
        group: "conversation",
        icon: "book",
        badge: None,
        shown_by_default: true,
        runtime_command: false,
        client_note: Some(OPENS_ON_THE_DESKTOP),
        pi: Run::Client { pass: false },
        claude: Run::Client { pass: false },
        agy: Run::Client { pass: false },
    },
    CommandDef {
        name: "topic",
        description: "Start a new topic in this workspace chat",
        hint: Some("first message"),
        choices: &[],
        group: "conversation",
        icon: "restart",
        badge: None,
        shown_by_default: false,
        runtime_command: false,
        client_note: None,
        // The workspace's host rolls its chat over
        // (docs/design/workspace-segments.md §3.2).
        pi: Run::Engine,
        claude: Run::Engine,
        agy: Run::Engine,
    },
    CommandDef {
        name: "permissions",
        description: "What the agent may do without asking in this chat",
        hint: None,
        choices: &PERMISSIONS,
        group: "agentModes",
        icon: "shieldCheck",
        badge: Some("permission"),
        shown_by_default: true,
        runtime_command: false,
        client_note: None,
        pi: Run::Engine,
        claude: Run::Engine,
        agy: Run::Engine,
    },
    CommandDef {
        name: "goal",
        description: "Work toward one objective until it is done",
        hint: Some("objective"),
        choices: &GOAL,
        group: "agentModes",
        icon: "flag",
        badge: Some("goal"),
        shown_by_default: true,
        runtime_command: false,
        client_note: None,
        // The engine runs `/goal` on both runtimes (commands.md §3); on a
        // host whose Runtime lacks the goal tools, Pi's pi-goal still does.
        pi: Run::Engine,
        claude: Run::Engine,
        agy: Run::Engine,
    },
    CommandDef {
        name: "fast",
        description: "Faster output on this chat's model",
        hint: None,
        choices: &FAST,
        group: "agentModes",
        icon: "bolt",
        badge: Some("fast"),
        shown_by_default: true,
        runtime_command: false,
        client_note: None,
        pi: Run::Shared,
        claude: Run::Shared,
        agy: Run::Absent("Fast mode is for Claude chats"),
    },
    CommandDef {
        name: "scripts",
        description: "Let the agent run several tools in one script. Faster, and uses less context.",
        hint: None,
        choices: &SCRIPTS,
        group: "agentModes",
        icon: "code",
        badge: Some("scripts"),
        shown_by_default: true,
        runtime_command: false,
        client_note: None,
        pi: Run::Runtime("codemode"),
        // Cypher's `codemode` tool on the Claude and Antigravity drivers (tools/codemode.ts).
        claude: Run::Runtime("codemode"),
        agy: Run::Runtime("codemode"),
    },
    CommandDef {
        name: "orchestrate",
        description: "Enable/disable adaptive subagent delegation (on|off|status, default off)",
        hint: None,
        choices: &ORCHESTRATE,
        group: "agentModes",
        icon: "hierarchy",
        badge: Some("orchestrate"),
        shown_by_default: true,
        runtime_command: false,
        client_note: None,
        pi: Run::Shared,
        claude: Run::Shared,
        agy: Run::Shared,
    },
    CommandDef {
        name: "subagents",
        description: "List available subagents",
        hint: None,
        choices: &[],
        group: "subagents",
        icon: "users",
        badge: None,
        shown_by_default: false,
        runtime_command: false,
        client_note: None,
        pi: Run::Shared,
        claude: Run::Shared,
        agy: Run::Shared,
    },
    CommandDef {
        name: "subagent-status",
        description: "Show live subagent tasks and current-branch task history",
        hint: None,
        choices: &[],
        group: "subagents",
        icon: "pulse",
        badge: Some("subagents"),
        shown_by_default: true,
        runtime_command: false,
        client_note: None,
        pi: Run::Shared,
        claude: Run::Shared,
        agy: Run::Shared,
    },
    CommandDef {
        name: "subagent-retry",
        description: "Retry an interrupted, failed, or cancelled background task",
        hint: Some("task id"),
        choices: &[],
        group: "subagents",
        icon: "restart",
        badge: None,
        shown_by_default: false,
        runtime_command: false,
        client_note: None,
        pi: Run::Shared,
        claude: Run::Shared,
        agy: Run::Shared,
    },
    CommandDef {
        name: "subagent-config",
        description: "Configure a subagent (model / thinking) via interactive menu",
        hint: None,
        choices: &[],
        group: "subagents",
        icon: "tuning",
        badge: None,
        shown_by_default: false,
        runtime_command: false,
        client_note: None,
        pi: Run::Runtime("subagent-config"),
        claude: Run::Absent("Subagent settings open from a Pi chat or Settings → Agents"),
        agy: Run::Absent("Subagent settings open from a Pi chat or Settings → Agents"),
    },
    CommandDef {
        name: "provider",
        description: "Open Settings → Providers (/provider add to add a service)",
        hint: None,
        choices: &PROVIDER,
        group: "settingsShortcuts",
        icon: "key",
        badge: None,
        shown_by_default: false,
        runtime_command: false,
        client_note: Some(OPENS_SETTINGS),
        pi: Run::Client { pass: true },
        claude: Run::Client { pass: false },
        agy: Run::Client { pass: false },
    },
    CommandDef {
        name: "login",
        description: "Authenticate a provider in Cypher's isolated Pi runtime",
        hint: None,
        choices: &[],
        group: "settingsShortcuts",
        icon: "key",
        badge: None,
        shown_by_default: false,
        runtime_command: false,
        client_note: Some(OPENS_SETTINGS),
        pi: Run::Client { pass: true },
        claude: Run::Client { pass: false },
        agy: Run::Client { pass: false },
    },
    CommandDef {
        name: "logout",
        description: "Remove a provider credential from Cypher's isolated Pi runtime",
        hint: None,
        choices: &[],
        group: "settingsShortcuts",
        icon: "logout",
        badge: None,
        shown_by_default: false,
        runtime_command: false,
        client_note: Some(OPENS_SETTINGS),
        pi: Run::Client { pass: true },
        claude: Run::Client { pass: false },
        agy: Run::Client { pass: false },
    },
];

pub fn find(name: &str) -> Option<&'static CommandDef> {
    TABLE.iter().find(|row| row.name == name)
}

/// A runtime's own command outside the table (§2.3) as the table reply
/// lists it: `private`, grouped and glyphed by its name (the desktop's
/// `placement`/`icon` for names the table doesn't know).
pub fn private_row(command: &SlashCommand) -> SlashCommand {
    let name = command.name.to_ascii_lowercase();
    let settings = matches!(name.as_str(), "mcp" | "web-search-model")
        || name.starts_with("mcp-")
        || name.starts_with("pi-mcp")
        || name.starts_with("newapi-")
        || name.starts_with("llama");
    let group = if name.starts_with("skill:") {
        "skills"
    } else if settings {
        "settingsShortcuts"
    } else {
        "other"
    };
    let icon = if name.starts_with("skill:") {
        "book"
    } else if name == "web-search-model" {
        "magnifier"
    } else if name == "mcp" || name.starts_with("mcp-") || name.starts_with("pi-mcp") {
        "global"
    } else if name.starts_with("newapi-") {
        "cloud"
    } else if name.starts_with("llama") {
        "laptop"
    } else if name.ends_with("-config") {
        "tuning"
    } else {
        "command"
    };
    SlashCommand {
        name: command.name.clone(),
        description: command.description.clone(),
        input_hint: command.input_hint.clone(),
        kind: Some(CommandKind::Private),
        group: Some(group.into()),
        icon: Some(icon.into()),
        ..SlashCommand::default()
    }
}

/// The level a `/permissions` argument names (by value or label; the old
/// `workspace` too), as the desktop's `permission_for`.
pub fn permission_for(value: &str) -> Option<cypher_proto::SandboxLevel> {
    use cypher_proto::SandboxLevel;
    let value = value.trim().to_lowercase();
    let levels = [
        SandboxLevel::ReadOnly,
        SandboxLevel::WorkspaceWrite,
        SandboxLevel::DangerFullAccess,
    ];
    if value == "workspace" {
        return Some(SandboxLevel::WorkspaceWrite);
    }
    PERMISSIONS
        .iter()
        .zip(levels)
        .find(|(choice, _)| {
            choice.value == value || choice.label.is_some_and(|l| l.to_lowercase() == value)
        })
        .map(|(_, level)| level)
}

/// A level's name (`Edit project`).
pub fn permission_label(level: cypher_proto::SandboxLevel) -> &'static str {
    use cypher_proto::SandboxLevel;
    match level {
        SandboxLevel::ReadOnly => "Ask before edits",
        SandboxLevel::WorkspaceWrite => "Edit project",
        SandboxLevel::DangerFullAccess => "Full access",
    }
}
