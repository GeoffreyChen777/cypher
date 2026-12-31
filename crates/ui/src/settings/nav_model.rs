//! Settings navigation structure, scope metadata, route parsing, and sidebar
//! search index. Pure so every group, route, scope pill, and jump target is
//! unit-tested without opening a window.

use cypher_proto::WorkspaceScope;

/// The three top-level groups in Settings navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsGroup {
    Host,
    App,
    AccountData,
}

impl SettingsGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::Host => "Host",
            Self::App => "App",
            Self::AccountData => "Account & Data",
        }
    }
}

/// The 13 top-level Settings sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    // Host (6 — follow the scoped host selector)
    Providers,
    Permissions,
    /// Local macOS desktop observation and control (`docs/design/computer-use.md`).
    ComputerUse,
    Behavior,
    Workflows,
    Integrations,
    // App (3 — client-local)
    Appearance,
    Notifications,
    Shortcuts,
    // Account & Data (4 — cross-device / data)
    AccountDevices,
    Encryption,
    Memory,
    Archived,
}

impl SettingsSection {
    /// Default landing page when opening Settings (`⌘,`, user menu, or `settings`).
    pub const DEFAULT: Self = Self::Providers;

    pub const HOST_SETTINGS: [Self; 6] = [
        Self::Providers,
        Self::Permissions,
        Self::ComputerUse,
        Self::Behavior,
        Self::Workflows,
        Self::Integrations,
    ];
    pub const APP_SETTINGS: [Self; 3] = [Self::Appearance, Self::Notifications, Self::Shortcuts];
    pub const ACCOUNT_SETTINGS: [Self; 4] = [
        Self::AccountDevices,
        Self::Encryption,
        Self::Memory,
        Self::Archived,
    ];
    pub const NAV_GROUPS: [(SettingsGroup, &'static [Self]); 3] = [
        (SettingsGroup::Host, &Self::HOST_SETTINGS),
        (SettingsGroup::App, &Self::APP_SETTINGS),
        (SettingsGroup::AccountData, &Self::ACCOUNT_SETTINGS),
    ];

    #[cfg(test)]
    pub const ALL: [Self; 13] = [
        Self::Providers,
        Self::Permissions,
        Self::ComputerUse,
        Self::Behavior,
        Self::Workflows,
        Self::Integrations,
        Self::Appearance,
        Self::Notifications,
        Self::Shortcuts,
        Self::AccountDevices,
        Self::Encryption,
        Self::Memory,
        Self::Archived,
    ];

    pub fn group(self) -> SettingsGroup {
        match self {
            Self::Providers
            | Self::Permissions
            | Self::ComputerUse
            | Self::Behavior
            | Self::Workflows
            | Self::Integrations => SettingsGroup::Host,
            Self::Appearance | Self::Notifications | Self::Shortcuts => SettingsGroup::App,
            Self::AccountDevices | Self::Encryption | Self::Memory | Self::Archived => {
                SettingsGroup::AccountData
            }
        }
    }

    #[cfg(test)]
    pub fn follows_device_target(self) -> bool {
        self.group() == SettingsGroup::Host
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Providers => "Providers",
            Self::Permissions => "Permissions",
            Self::ComputerUse => "Computer Use",
            Self::Behavior => "Behavior",
            Self::Workflows => "Workflows",
            Self::Integrations => "Integrations",
            Self::Appearance => "Appearance",
            Self::Notifications => "Notifications",
            Self::Shortcuts => "Shortcuts",
            Self::AccountDevices => "Account & Devices",
            Self::Encryption => "Encryption",
            Self::Memory => "Memory",
            Self::Archived => "Archived",
        }
    }
}

/// Collapsible cards inside Settings → Behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BehaviorCard {
    SystemPrompt,
    Titles,
    Translation,
    Goals,
    ContextRecovery,
}

impl BehaviorCard {
    pub const ALL: [Self; 5] = [
        Self::SystemPrompt,
        Self::Titles,
        Self::Translation,
        Self::Goals,
        Self::ContextRecovery,
    ];
}

/// In-page tabs inside Settings → Workflows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkflowsTab {
    Commands,
    Subagents,
}

impl WorkflowsTab {
    pub const ALL: [Self; 2] = [Self::Commands, Self::Subagents];

    pub fn label(self) -> &'static str {
        match self {
            Self::Commands => "Commands",
            Self::Subagents => "Subagents",
        }
    }
}

/// In-page tabs inside Settings → Integrations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntegrationsTab {
    Mcp,
    Github,
}

impl IntegrationsTab {
    pub const ALL: [Self; 2] = [Self::Mcp, Self::Github];

    pub fn label(self) -> &'static str {
        match self {
            Self::Mcp => "MCP",
            Self::Github => "GitHub",
        }
    }
}

/// Deep-link target into Settings: a section plus optional initial sub-tab or
/// Behavior card to auto-expand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsTarget {
    pub section: SettingsSection,
    pub behavior_card: Option<BehaviorCard>,
    pub workflows_tab: Option<WorkflowsTab>,
    pub integrations_tab: Option<IntegrationsTab>,
}

impl SettingsTarget {
    pub const fn section(section: SettingsSection) -> Self {
        Self {
            section,
            behavior_card: None,
            workflows_tab: None,
            integrations_tab: None,
        }
    }

    pub const fn behavior(card: BehaviorCard) -> Self {
        Self {
            section: SettingsSection::Behavior,
            behavior_card: Some(card),
            workflows_tab: None,
            integrations_tab: None,
        }
    }

    pub const fn workflows(tab: WorkflowsTab) -> Self {
        Self {
            section: SettingsSection::Workflows,
            behavior_card: None,
            workflows_tab: Some(tab),
            integrations_tab: None,
        }
    }

    pub const fn integrations(tab: IntegrationsTab) -> Self {
        Self {
            section: SettingsSection::Integrations,
            behavior_card: None,
            workflows_tab: None,
            integrations_tab: Some(tab),
        }
    }
}

/// Backward-compatible route parsing for `CYPHER_OPEN_ROUTE` / `CYPHER_ROUTE`.
pub fn parse_settings_route(raw: &str) -> Option<SettingsTarget> {
    match raw.trim() {
        "settings" | "settings/providers" => {
            Some(SettingsTarget::section(SettingsSection::Providers))
        }
        "settings/permissions" => Some(SettingsTarget::section(SettingsSection::Permissions)),
        "settings/computer-use" | "settings/computer_use" => {
            Some(SettingsTarget::section(SettingsSection::ComputerUse))
        }
        "settings/behavior" | "settings/harnesses" => {
            Some(SettingsTarget::section(SettingsSection::Behavior))
        }
        "settings/titles" => Some(SettingsTarget::behavior(BehaviorCard::Titles)),
        "settings/workflows" => Some(SettingsTarget::section(SettingsSection::Workflows)),
        "settings/commands" => Some(SettingsTarget::workflows(WorkflowsTab::Commands)),
        "settings/subagents" => Some(SettingsTarget::workflows(WorkflowsTab::Subagents)),
        "settings/integrations" => Some(SettingsTarget::section(SettingsSection::Integrations)),
        "settings/mcp" => Some(SettingsTarget::integrations(IntegrationsTab::Mcp)),
        "settings/github" => Some(SettingsTarget::integrations(IntegrationsTab::Github)),
        "settings/appearance" => Some(SettingsTarget::section(SettingsSection::Appearance)),
        "settings/notifications" => Some(SettingsTarget::section(SettingsSection::Notifications)),
        "settings/shortcuts" => Some(SettingsTarget::section(SettingsSection::Shortcuts)),
        "settings/devices" | "settings/account" => {
            Some(SettingsTarget::section(SettingsSection::AccountDevices))
        }
        "settings/encryption" => Some(SettingsTarget::section(SettingsSection::Encryption)),
        "settings/memory" => Some(SettingsTarget::section(SettingsSection::Memory)),
        "settings/archived" => Some(SettingsTarget::section(SettingsSection::Archived)),
        _ => None,
    }
}

/// Calm scope pill copy for the Settings main panel header.
pub fn scope_pill_label(
    section: SettingsSection,
    host_name: &str,
    scope: Option<WorkspaceScope>,
) -> String {
    match section.group() {
        SettingsGroup::Host => format!("Host: {host_name}"),
        SettingsGroup::App => "This client".into(),
        SettingsGroup::AccountData => match scope {
            Some(WorkspaceScope::Synced) => "Synced".into(),
            Some(WorkspaceScope::Local) => "Local only".into(),
            Some(WorkspaceScope::Development) => "Development".into(),
            None => "Account".into(),
        },
    }
}

/// One searchable Settings entry (section or sub-feature).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsSearchEntry {
    pub id: &'static str,
    pub title: &'static str,
    pub breadcrumb: &'static str,
    pub description: &'static str,
    pub keywords: &'static [&'static str],
    pub target: SettingsTarget,
}

/// Complete search index for the Settings sidebar search field.
pub const SETTINGS_SEARCH_INDEX: &[SettingsSearchEntry] = &[
    SettingsSearchEntry {
        id: "providers",
        title: "Providers",
        breadcrumb: "Host · Providers",
        description: "Connect Claude, ChatGPT, Antigravity, Devin, and custom API gateways.",
        keywords: &[
            "claude",
            "chatgpt",
            "openai",
            "antigravity",
            "agy",
            "devin",
            "api",
            "gateway",
            "newapi",
            "models",
            "oauth",
            "key",
            "login",
            "provider",
        ],
        target: SettingsTarget::section(SettingsSection::Providers),
    },
    SettingsSearchEntry {
        id: "agent-runtime",
        title: "Agent Runtime",
        breadcrumb: "Host · Providers",
        description: "Check runtime version or download Cypher's isolated coding agent runtime.",
        keywords: &[
            "runtime", "download", "install", "agent", "pi", "harness", "version", "binary",
        ],
        target: SettingsTarget::section(SettingsSection::Providers),
    },
    SettingsSearchEntry {
        id: "permissions",
        title: "Permissions",
        breadcrumb: "Host · Permissions",
        description: "Configure sandbox mode, command approvals, network access, and the judge.",
        keywords: &[
            "sandbox", "judge", "approval", "allow", "deny", "network", "tools", "safety",
            "landlock", "seatbelt", "security",
        ],
        target: SettingsTarget::section(SettingsSection::Permissions),
    },
    SettingsSearchEntry {
        id: "computer-use",
        title: "Computer Use",
        breadcrumb: "Host · Computer Use",
        description: "Configure macOS desktop control, permissions, default model, and blocked apps.",
        keywords: &[
            "computer",
            "use",
            "desktop",
            "screen",
            "recording",
            "accessibility",
            "tcc",
            "cursor",
            "background",
            "blocklist",
            "automation",
        ],
        target: SettingsTarget::section(SettingsSection::ComputerUse),
    },
    SettingsSearchEntry {
        id: "behavior",
        title: "Behavior",
        breadcrumb: "Host · Behavior",
        description: "Configure system prompt, titles, translation, goals, and context recovery.",
        keywords: &["agents", "behavior", "chat", "defaults", "host"],
        target: SettingsTarget::section(SettingsSection::Behavior),
    },
    SettingsSearchEntry {
        id: "system-prompt",
        title: "System prompt",
        breadcrumb: "Host · Behavior",
        description: "Custom instructions appended to every chat on this host.",
        keywords: &[
            "system",
            "prompt",
            "instructions",
            "append",
            "append_system",
        ],
        target: SettingsTarget::behavior(BehaviorCard::SystemPrompt),
    },
    SettingsSearchEntry {
        id: "automatic-titles",
        title: "Automatic titles & progress",
        breadcrumb: "Host · Behavior",
        description: "Choose the model that names new sessions and estimates turn progress.",
        keywords: &[
            "titles",
            "automatic",
            "progress",
            "naming",
            "helper",
            "model",
        ],
        target: SettingsTarget::behavior(BehaviorCard::Titles),
    },
    SettingsSearchEntry {
        id: "message-translation",
        title: "Message translation",
        breadcrumb: "Host · Behavior",
        description: "Automatically translate prompts and responses for selected models.",
        keywords: &[
            "translation",
            "translate",
            "language",
            "chinese",
            "english",
            "auto",
        ],
        target: SettingsTarget::behavior(BehaviorCard::Translation),
    },
    SettingsSearchEntry {
        id: "goals",
        title: "Goals & usage-limit retries",
        breadcrumb: "Host · Behavior",
        description: "Automatic turn limits, no-progress pauses, and usage-limit retries for /goal.",
        keywords: &[
            "goals", "goal", "turns", "pause", "retry", "usage", "limit", "rate",
        ],
        target: SettingsTarget::behavior(BehaviorCard::Goals),
    },
    SettingsSearchEntry {
        id: "context-recovery",
        title: "Context recovery",
        breadcrumb: "Host · Behavior",
        description: "Restart failed or refused turns with a freshly summarized context.",
        keywords: &[
            "context", "recovery", "trigger", "restart", "overflow", "retry", "error",
        ],
        target: SettingsTarget::behavior(BehaviorCard::ContextRecovery),
    },
    SettingsSearchEntry {
        id: "commands",
        title: "Commands",
        breadcrumb: "Host · Workflows · Commands",
        description: "Manage custom prompts and which slash commands appear in the / menu.",
        keywords: &[
            "commands",
            "slash",
            "custom",
            "prompts",
            "menu",
            "workflows",
        ],
        target: SettingsTarget::workflows(WorkflowsTab::Commands),
    },
    SettingsSearchEntry {
        id: "subagents",
        title: "Subagents",
        breadcrumb: "Host · Workflows · Subagents",
        description: "Create and customize specialist subagent profiles on this host.",
        keywords: &[
            "subagents",
            "subagent-config",
            "specialists",
            "profiles",
            "spawn",
            "workflows",
        ],
        target: SettingsTarget::workflows(WorkflowsTab::Subagents),
    },
    SettingsSearchEntry {
        id: "mcp",
        title: "MCP",
        breadcrumb: "Host · Integrations · MCP",
        description: "Add, authenticate, and toggle Model Context Protocol tool servers.",
        keywords: &[
            "mcp",
            "servers",
            "tools",
            "oauth",
            "stdio",
            "http",
            "integrations",
        ],
        target: SettingsTarget::integrations(IntegrationsTab::Mcp),
    },
    SettingsSearchEntry {
        id: "github",
        title: "GitHub",
        breadcrumb: "Host · Integrations · GitHub",
        description: "Sign in to GitHub on this host for # issue and pull-request references.",
        keywords: &[
            "github",
            "gh",
            "issues",
            "pull requests",
            "pr",
            "repos",
            "integrations",
        ],
        target: SettingsTarget::integrations(IntegrationsTab::Github),
    },
    SettingsSearchEntry {
        id: "appearance",
        title: "Appearance",
        breadcrumb: "App · Appearance",
        description: "Theme mode, surface styling, chat palette, and typography.",
        keywords: &[
            "theme", "dark", "light", "system", "font", "colors", "glass", "style",
        ],
        target: SettingsTarget::section(SettingsSection::Appearance),
    },
    SettingsSearchEntry {
        id: "notifications",
        title: "Notifications",
        breadcrumb: "App · Notifications",
        description: "Desktop alerts, chimes, background-only gating, and Dock badge.",
        keywords: &[
            "sound",
            "chime",
            "banner",
            "dock",
            "badge",
            "alerts",
            "routines",
            "background",
        ],
        target: SettingsTarget::section(SettingsSection::Notifications),
    },
    SettingsSearchEntry {
        id: "shortcuts",
        title: "Shortcuts",
        breadcrumb: "App · Shortcuts",
        description: "Customize keyboard shortcuts for navigation, splits, and panels.",
        keywords: &[
            "keyboard",
            "keybindings",
            "hotkeys",
            "keymap",
            "cmd",
            "ctrl",
        ],
        target: SettingsTarget::section(SettingsSection::Shortcuts),
    },
    SettingsSearchEntry {
        id: "account-sync",
        title: "Account & Sync",
        breadcrumb: "Account & Data · Account & Devices",
        description: "View sign-in status, enable cross-device sync, or sign out.",
        keywords: &[
            "account",
            "sync",
            "sign in",
            "sign out",
            "enable sync",
            "local only",
            "cloud",
            "profile",
        ],
        target: SettingsTarget::section(SettingsSection::AccountDevices),
    },
    SettingsSearchEntry {
        id: "devices-pairing",
        title: "Devices & Pairing",
        breadcrumb: "Account & Data · Account & Devices",
        description: "Pair machines, manage trust access, rename, update, or remove devices.",
        keywords: &[
            "devices",
            "pairing",
            "pair",
            "trust",
            "rename",
            "remove",
            "update",
            "receive-only",
            "full control",
        ],
        target: SettingsTarget::section(SettingsSection::AccountDevices),
    },
    SettingsSearchEntry {
        id: "encryption",
        title: "Encryption",
        breadcrumb: "Account & Data · Encryption",
        description: "End-to-end chat encryption, recovery passphrase, and device keys.",
        keywords: &[
            "e2e",
            "end-to-end",
            "passphrase",
            "recovery",
            "key",
            "ciphertext",
            "lock",
        ],
        target: SettingsTarget::section(SettingsSection::Encryption),
    },
    SettingsSearchEntry {
        id: "memory",
        title: "Memory",
        breadcrumb: "Account & Data · Memory",
        description: "Inspect and edit persistent agent memory for you, projects, and workspaces.",
        keywords: &[
            "memory",
            "remember",
            "notes",
            "yours",
            "project",
            "workspace",
            "files",
        ],
        target: SettingsTarget::section(SettingsSection::Memory),
    },
    SettingsSearchEntry {
        id: "archived",
        title: "Archived",
        breadcrumb: "Account & Data · Archived",
        description: "Browse and unarchive archived chat sessions across devices.",
        keywords: &["archived", "unarchive", "sessions", "chats", "restore"],
        target: SettingsTarget::section(SettingsSection::Archived),
    },
];

/// Rank matching search entries for a user query. Empty/whitespace queries return
/// an empty vec. Every whitespace-separated token must match at least one field
/// (title, breadcrumb, keywords, or description), case-insensitively.
pub fn search_settings(query: &str) -> Vec<&'static SettingsSearchEntry> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|token| token.to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut ranked: Vec<(u8, usize, &'static SettingsSearchEntry)> = SETTINGS_SEARCH_INDEX
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let title = entry.title.to_ascii_lowercase();
            let breadcrumb = entry.breadcrumb.to_ascii_lowercase();
            let description = entry.description.to_ascii_lowercase();
            let mut best_tier = 4u8;
            for token in &tokens {
                let tier = if title == *token {
                    0
                } else if title.starts_with(token) {
                    1
                } else if title.contains(token)
                    || entry
                        .keywords
                        .iter()
                        .any(|kw| kw.to_ascii_lowercase().starts_with(token))
                {
                    2
                } else if entry
                    .keywords
                    .iter()
                    .any(|kw| kw.to_ascii_lowercase().contains(token))
                    || breadcrumb.contains(token)
                    || description.contains(token)
                {
                    3
                } else {
                    return None;
                };
                best_tier = best_tier.min(tier);
            }
            Some((best_tier, index, entry))
        })
        .collect();
    ranked.sort_by_key(|(tier, index, _)| (*tier, *index));
    ranked.into_iter().map(|(_, _, entry)| entry).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_groups_are_disjoint_complete_and_ordered() {
        let listed: Vec<SettingsSection> = SettingsSection::NAV_GROUPS
            .iter()
            .flat_map(|(_, sections)| sections.iter().copied())
            .collect();
        assert_eq!(listed.len(), 13);
        assert_eq!(listed.len(), SettingsSection::ALL.len());
        for section in SettingsSection::ALL {
            assert_eq!(
                listed.iter().filter(|s| **s == section).count(),
                1,
                "{section:?}"
            );
        }
        assert_eq!(SettingsSection::DEFAULT, SettingsSection::Providers);
        assert_eq!(
            SettingsSection::HOST_SETTINGS,
            [
                SettingsSection::Providers,
                SettingsSection::Permissions,
                SettingsSection::ComputerUse,
                SettingsSection::Behavior,
                SettingsSection::Workflows,
                SettingsSection::Integrations,
            ]
        );
        assert_eq!(
            SettingsSection::APP_SETTINGS,
            [
                SettingsSection::Appearance,
                SettingsSection::Notifications,
                SettingsSection::Shortcuts,
            ]
        );
        assert_eq!(
            SettingsSection::ACCOUNT_SETTINGS,
            [
                SettingsSection::AccountDevices,
                SettingsSection::Encryption,
                SettingsSection::Memory,
                SettingsSection::Archived,
            ]
        );
        for section in SettingsSection::HOST_SETTINGS {
            assert!(section.follows_device_target());
        }
        for section in SettingsSection::APP_SETTINGS
            .into_iter()
            .chain(SettingsSection::ACCOUNT_SETTINGS)
        {
            assert!(!section.follows_device_target());
        }
    }

    #[test]
    fn route_parsing_supports_new_and_legacy_routes() {
        assert_eq!(
            parse_settings_route("settings"),
            Some(SettingsTarget::section(SettingsSection::Providers))
        );
        assert_eq!(
            parse_settings_route("settings/providers"),
            Some(SettingsTarget::section(SettingsSection::Providers))
        );
        assert_eq!(
            parse_settings_route("settings/harnesses"),
            Some(SettingsTarget::section(SettingsSection::Behavior))
        );
        assert_eq!(
            parse_settings_route("settings/behavior"),
            Some(SettingsTarget::section(SettingsSection::Behavior))
        );
        assert_eq!(
            parse_settings_route("settings/titles"),
            Some(SettingsTarget::behavior(BehaviorCard::Titles))
        );
        assert_eq!(
            parse_settings_route("settings/commands"),
            Some(SettingsTarget::workflows(WorkflowsTab::Commands))
        );
        assert_eq!(
            parse_settings_route("settings/subagents"),
            Some(SettingsTarget::workflows(WorkflowsTab::Subagents))
        );
        assert_eq!(
            parse_settings_route("settings/mcp"),
            Some(SettingsTarget::integrations(IntegrationsTab::Mcp))
        );
        assert_eq!(
            parse_settings_route("settings/github"),
            Some(SettingsTarget::integrations(IntegrationsTab::Github))
        );
        assert_eq!(
            parse_settings_route("settings/permissions"),
            Some(SettingsTarget::section(SettingsSection::Permissions))
        );
        assert_eq!(
            parse_settings_route("settings/computer-use"),
            Some(SettingsTarget::section(SettingsSection::ComputerUse))
        );
        assert_eq!(
            parse_settings_route("settings/computer_use"),
            Some(SettingsTarget::section(SettingsSection::ComputerUse))
        );
        assert_eq!(
            parse_settings_route("settings/devices"),
            Some(SettingsTarget::section(SettingsSection::AccountDevices))
        );
        assert_eq!(
            parse_settings_route("settings/account"),
            Some(SettingsTarget::section(SettingsSection::AccountDevices))
        );
        assert_eq!(
            parse_settings_route("settings/appearance"),
            Some(SettingsTarget::section(SettingsSection::Appearance))
        );
        assert_eq!(
            parse_settings_route("settings/notifications"),
            Some(SettingsTarget::section(SettingsSection::Notifications))
        );
        assert_eq!(
            parse_settings_route("settings/shortcuts"),
            Some(SettingsTarget::section(SettingsSection::Shortcuts))
        );
        assert_eq!(
            parse_settings_route("settings/memory"),
            Some(SettingsTarget::section(SettingsSection::Memory))
        );
        assert_eq!(
            parse_settings_route("settings/archived"),
            Some(SettingsTarget::section(SettingsSection::Archived))
        );
        assert_eq!(
            parse_settings_route("settings/encryption"),
            Some(SettingsTarget::section(SettingsSection::Encryption))
        );
        assert_eq!(parse_settings_route("settings/unknown"), None);
    }

    #[test]
    fn scope_pill_reflects_section_group_and_workspace_scope() {
        assert_eq!(
            scope_pill_label(
                SettingsSection::Providers,
                "Mac mini",
                Some(WorkspaceScope::Synced)
            ),
            "Host: Mac mini"
        );
        assert_eq!(
            scope_pill_label(
                SettingsSection::ComputerUse,
                "Mac mini",
                Some(WorkspaceScope::Synced)
            ),
            "Host: Mac mini"
        );
        assert_eq!(
            scope_pill_label(
                SettingsSection::Appearance,
                "Mac mini",
                Some(WorkspaceScope::Synced)
            ),
            "This client"
        );
        assert_eq!(
            scope_pill_label(
                SettingsSection::AccountDevices,
                "Mac mini",
                Some(WorkspaceScope::Synced)
            ),
            "Synced"
        );
        assert_eq!(
            scope_pill_label(
                SettingsSection::Memory,
                "Mac mini",
                Some(WorkspaceScope::Local)
            ),
            "Local only"
        );
    }

    #[test]
    fn search_index_covers_every_section_and_sub_targets() {
        for section in SettingsSection::ALL {
            assert!(
                SETTINGS_SEARCH_INDEX
                    .iter()
                    .any(|entry| entry.target.section == section),
                "missing search index coverage for {section:?}"
            );
        }
        assert!(search_settings("").is_empty());
        assert!(search_settings("   ").is_empty());

        assert_eq!(
            search_settings("translation")[0].target,
            SettingsTarget::behavior(BehaviorCard::Translation)
        );
        assert_eq!(
            search_settings("titles")[0].target,
            SettingsTarget::behavior(BehaviorCard::Titles)
        );
        assert_eq!(
            search_settings("system prompt")[0].target,
            SettingsTarget::behavior(BehaviorCard::SystemPrompt)
        );
        assert_eq!(
            search_settings("goals")[0].target,
            SettingsTarget::behavior(BehaviorCard::Goals)
        );
        assert_eq!(
            search_settings("context recovery")[0].target,
            SettingsTarget::behavior(BehaviorCard::ContextRecovery)
        );
        assert_eq!(
            search_settings("subagent")[0].target,
            SettingsTarget::workflows(WorkflowsTab::Subagents)
        );
        assert_eq!(
            search_settings("commands")[0].target,
            SettingsTarget::workflows(WorkflowsTab::Commands)
        );
        assert_eq!(
            search_settings("github")[0].target,
            SettingsTarget::integrations(IntegrationsTab::Github)
        );
        assert_eq!(
            search_settings("mcp")[0].target,
            SettingsTarget::integrations(IntegrationsTab::Mcp)
        );
        assert_eq!(
            search_settings("runtime")[0].target,
            SettingsTarget::section(SettingsSection::Providers)
        );
        assert_eq!(
            search_settings("sync")[0].target,
            SettingsTarget::section(SettingsSection::AccountDevices)
        );
        assert_eq!(
            search_settings("computer use")[0].target,
            SettingsTarget::section(SettingsSection::ComputerUse)
        );
        assert_eq!(
            search_settings("screen recording")[0].target,
            SettingsTarget::section(SettingsSection::ComputerUse)
        );
    }
}
