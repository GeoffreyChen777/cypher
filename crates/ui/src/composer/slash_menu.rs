//! The composer's `/` menu as data: which rows it shows, in what order, and
//! what each one says about the current chat. Rendering and keys live in the
//! composer.
//!
//! The menu has levels. Typing `/` lists Cypher's own actions for the message
//! (Attach files), then the commands turned on in Settings → Commands under
//! the same group headers as that page, each with a badge for what it
//! controls ("On" for Fast mode, a paused goal, how full the context is). A
//! command that takes named choices — `/orchestrate on|off|status`, `/explain
//! on|off|status`, `/goal
//! pause|resume|…`, `/provider add` — shows a chevron, and choosing it (or
//! typing its name and a space) opens the list of its choices, the one in
//! effect checked.
//!
//! `/permissions` is the composer's own: the chat's permission level, under
//! Agent modes whatever Settings → Commands turns on. Its choices set the
//! level directly; nothing is sent to the agent.

use std::ops::Range;

use cypher_engine::pi::session_modes::PiSessionModes;
use cypher_proto::{ContextUsage, SandboxLevel, SlashCommand};

use crate::pickers::{PERMISSION_LEVELS, PermissionLevel, permission_level};
use crate::prefs::slash_commands::{CommandGroup, placement};

/// One named choice of a command: what gets typed after the command, and
/// what it does. `takes_text` choices need more typing after them.
#[derive(Debug, PartialEq, Eq)]
pub struct Choice {
    pub value: &'static str,
    /// Shown instead of `value` when set (the permission levels).
    pub label: Option<&'static str>,
    pub description: &'static str,
    pub takes_text: bool,
}

impl Choice {
    pub fn title(&self) -> &'static str {
        self.label.unwrap_or(self.value)
    }
}

const fn choice(value: &'static str, description: &'static str) -> Choice {
    Choice {
        value,
        label: None,
        description,
        takes_text: false,
    }
}

const ORCHESTRATE: [Choice; 3] = [
    choice("on", "Let the main agent delegate to subagents"),
    choice("off", "Use subagents only when asked"),
    choice("status", "Show the current setting"),
];

// The app's `/explain` (crates/harness/src/pi/explain.ts); anything else
// typed after it is what the explainer focuses on.
const EXPLAIN: [Choice; 3] = [
    choice("on", "Write the explainer now and keep it up to date"),
    choice("off", "Stop updating the explainer"),
    choice("status", "Show whether the explainer is on"),
];

// pi-goal's own completions and wording.
const GOAL: [Choice; 5] = [
    choice("status", "Show the current goal"),
    choice("pause", "Pause the active goal"),
    choice("resume", "Resume a stopped or budget-limited goal"),
    choice("clear", "Clear the current goal"),
    Choice {
        value: "edit",
        label: None,
        description: "Edit the current goal objective",
        takes_text: true,
    },
];

const PROVIDER: [Choice; 1] = [choice("add", "Add a provider in Settings")];

/// The composer's own command for the chat's permission level.
pub const PERMISSIONS: &str = "permissions";

const fn level_choice(level: PermissionLevel) -> Choice {
    Choice {
        value: level.value,
        label: Some(level.label),
        description: level.description,
        takes_text: false,
    }
}

const PERMISSION_CHOICES: [Choice; 3] = [
    level_choice(PERMISSION_LEVELS[0]),
    level_choice(PERMISSION_LEVELS[1]),
    level_choice(PERMISSION_LEVELS[2]),
];

/// The level a `/permissions` choice (or a typed value) stands for.
pub fn permission_for(value: &str) -> Option<SandboxLevel> {
    let value = value.trim().to_lowercase();
    // `workspace` was this level's name before Workspaces meant something
    // else; typed out of habit, it still sets it.
    if value == "workspace" {
        return Some(SandboxLevel::WorkspaceWrite);
    }
    PERMISSION_LEVELS
        .iter()
        .find(|entry| entry.value == value || entry.label.to_lowercase() == value)
        .map(|entry| entry.level)
}

/// The named choices of a command, empty for commands without any.
pub fn choices(command: &str) -> &'static [Choice] {
    match command {
        "orchestrate" => &ORCHESTRATE,
        "explain" => &EXPLAIN,
        "goal" => &GOAL,
        "provider" => &PROVIDER,
        PERMISSIONS => &PERMISSION_CHOICES,
        _ => &[],
    }
}

/// Something the composer itself does from the menu, rather than a command
/// sent to the agent. Choosing one removes the typed `/…`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Open the file picker (the composer's former paperclip button).
    Attach,
    /// Open the permission level's choices (`/permissions`).
    Permissions,
    /// Open what agents remember for this session (`/memory`): its
    /// project's memory in Settings, or yours without a project.
    Memory,
    /// Switch a native Claude chat's Fast mode (`/fast`): the host's
    /// `SetChatFastMode`, set to the opposite of what is in effect. A Pi
    /// chat's `/fast` is its plugin's command, sent as a prompt.
    FastMode,
}

impl Action {
    /// Every action, in menu order. A composer offers the ones that apply
    /// to it (`/permissions` only for a Pi chat's own composer, `/fast` only
    /// for a native Claude chat's).
    pub const ALL: [Self; 4] = [
        Self::Attach,
        Self::Permissions,
        Self::Memory,
        Self::FastMode,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Attach => "Attach files",
            Self::Permissions => "/permissions",
            Self::Memory => "/memory",
            Self::FastMode => "/fast",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Attach => "Add files or images to this message",
            Self::Permissions => "What the agent may do without asking in this chat",
            Self::Memory => "What agents remember for this session's project",
            Self::FastMode => "Faster output on this chat's model",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Attach => crate::kit::icons::PAPERCLIP,
            Self::Permissions => crate::kit::icons::SHIELD_CHECK,
            Self::Memory => crate::kit::icons::BOOK,
            Self::FastMode => crate::kit::icons::BOLT,
        }
    }

    /// The command whose choices the action opens.
    pub fn choices_command(self) -> Option<&'static str> {
        match self {
            Self::Attach | Self::Memory | Self::FastMode => None,
            Self::Permissions => Some(PERMISSIONS),
        }
    }

    /// The group it is listed under; `None` is the message's own heading.
    pub fn group(self) -> Option<CommandGroup> {
        match self {
            Self::Attach => None,
            Self::Permissions | Self::FastMode => Some(CommandGroup::AgentModes),
            Self::Memory => Some(CommandGroup::Conversation),
        }
    }

    /// What typing after `/` matches: the label and the words someone
    /// looking for it would type.
    fn search_text(self) -> &'static str {
        match self {
            Self::Attach => "attach files images upload",
            Self::Permissions => "permissions access sandbox",
            Self::Memory => "memory remember notes",
            Self::FastMode => "fast mode speed",
        }
    }
}

/// The heading over [`Action`]s: they act on the message being written.
pub const ACTIONS_HEADING: &str = "Message";

#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    /// A group's heading; never selected.
    Header(&'static str),
    /// One of the composer's own actions.
    Action(Action),
    /// A command, by its index in the agent's command list.
    Command(usize),
    /// One choice of the command whose choices are open.
    Choice(&'static Choice),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Menu {
    pub rows: Vec<Row>,
    /// Positions in `rows` the keyboard moves between, top to bottom.
    pub selectable: Vec<usize>,
    /// The row to highlight first, as a position in `selectable`: the best
    /// match for what was typed.
    pub preferred: Option<usize>,
}

/// The command list: the `actions` and the commands `shown` lets through
/// that match `query`, the actions first under their own heading, then the
/// commands grouped under headers in the Settings page's group order. Within
/// a group the best matches come first (catalog order with nothing typed).
/// Once something is typed, the overall best match is preferred even when
/// its group is not the first; with nothing typed, the top row is.
pub fn command_level(
    actions: &[Action],
    commands: &[SlashCommand],
    shown: impl Fn(&str) -> bool,
    query: &str,
) -> Menu {
    let visible: Vec<usize> = (0..commands.len())
        .filter(|&ix| shown(&commands[ix].name))
        .collect();
    // Actions and commands rank together, so the best match wins whichever
    // it is.
    let candidates: Vec<Row> = actions
        .iter()
        .map(|&action| Row::Action(action))
        .chain(visible.iter().map(|&ix| Row::Command(ix)))
        .collect();
    let labels: Vec<&str> = candidates
        .iter()
        .map(|row| match row {
            Row::Action(action) => action.search_text(),
            Row::Command(ix) => commands[*ix].name.as_str(),
            Row::Header(_) | Row::Choice(_) => "",
        })
        .collect();
    let ranked: Vec<&Row> = crate::kit::popover::filter_indices(query, &labels)
        .into_iter()
        .map(|position| &candidates[position])
        .collect();
    fn push_group(menu: &mut Menu, heading: &'static str, members: Vec<Row>) {
        if members.is_empty() {
            return;
        }
        menu.rows.push(Row::Header(heading));
        for row in members {
            menu.selectable.push(menu.rows.len());
            menu.rows.push(row);
        }
    }
    let mut menu = Menu::default();
    let actions_found: Vec<Row> = ranked
        .iter()
        .filter(|row| matches!(row, Row::Action(action) if action.group().is_none()))
        .map(|row| (*row).clone())
        .collect();
    push_group(&mut menu, ACTIONS_HEADING, actions_found);
    for group in CommandGroup::ALL {
        // A group's own actions (`/permissions`) lead it.
        let mut members: Vec<Row> = ranked
            .iter()
            .filter(|row| matches!(row, Row::Action(action) if action.group() == Some(group)))
            .map(|row| (*row).clone())
            .collect();
        members.extend(
            ranked
                .iter()
                .filter(|row| {
                    matches!(row, Row::Command(ix) if placement(&commands[*ix].name).group == group)
                })
                .map(|row| (*row).clone()),
        );
        push_group(&mut menu, group.title(), members);
    }
    menu.preferred = if query.trim().is_empty() {
        (!menu.selectable.is_empty()).then_some(0)
    } else {
        ranked.first().and_then(|best| {
            menu.selectable
                .iter()
                .position(|&row| menu.rows[row] == **best)
        })
    };
    menu
}

/// The choices of `command` that start with `query`.
pub fn choice_level(command: &str, query: &str) -> Menu {
    let query = query.to_lowercase();
    let rows: Vec<Row> = choices(command)
        .iter()
        .filter(|choice| {
            choice.value.starts_with(&query)
                || choice
                    .label
                    .is_some_and(|label| label.to_lowercase().starts_with(&query))
        })
        .map(Row::Choice)
        .collect();
    Menu {
        selectable: (0..rows.len()).collect(),
        preferred: (!rows.is_empty()).then_some(0),
        rows,
    }
}

/// `/command partial` with the cursor in the first word after the command:
/// the choice level's token. `range` covers that word.
#[derive(Debug, Clone, PartialEq)]
pub struct ChoiceToken {
    pub command: String,
    pub range: Range<usize>,
    pub query: String,
}

/// The choice token under the cursor, if the prompt is a command followed by
/// at most one word that the cursor is in (or right after the space).
/// Whether `command` has choices at all is the caller's question.
pub fn choice_token(text: &str, cursor: usize) -> Option<ChoiceToken> {
    if !text.starts_with('/') || cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let command_end = text.find(char::is_whitespace)?;
    let command = &text[1..command_end];
    if command.is_empty() || command.contains('/') {
        return None;
    }
    let rest = &text[command_end..];
    // The argument starts after the spaces; a line break ends the command.
    let gap = rest.len() - rest.trim_start_matches(' ').len();
    if gap == 0 {
        return None;
    }
    let start = command_end + gap;
    let end = text[start..]
        .find(char::is_whitespace)
        .map_or(text.len(), |at| start + at);
    if cursor < start || cursor > end || !text[end..].trim().is_empty() {
        return None;
    }
    Some(ChoiceToken {
        command: command.to_string(),
        range: start..end,
        query: text[start..cursor].to_string(),
    })
}

/// What the menu knows about the current chat.
#[derive(Debug, Clone, Copy, Default)]
pub struct Facts<'a> {
    /// The Pi plugins' switches (`None` until the host answered, or for an
    /// agent other than Pi).
    pub modes: Option<&'a PiSessionModes>,
    pub context: Option<ContextUsage>,
    pub running_subagents: usize,
    /// The chat's permission level (the draft's for a new chat).
    pub permission: Option<SandboxLevel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Something is switched on or running.
    On,
    /// Switched off.
    Off,
    /// A plain reading.
    Neutral,
    /// A reading worth acting on (a nearly full context).
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Badge {
    pub label: String,
    pub tone: Tone,
}

fn badge(label: impl Into<String>, tone: Tone) -> Badge {
    Badge {
        label: label.into(),
        tone,
    }
}

fn on_off(on: bool) -> Badge {
    if on {
        badge("On", Tone::On)
    } else {
        badge("Off", Tone::Off)
    }
}

/// Context use at or above this share warns.
const CONTEXT_WARNING: f32 = 0.8;

/// The badge a command's row carries, if the menu knows something about
/// what it controls.
pub fn command_badge(command: &str, facts: &Facts) -> Option<Badge> {
    match command {
        "fast" => facts.modes.map(|modes| on_off(modes.fast)),
        "scripts" => facts.modes.map(|modes| on_off(modes.codemode)),
        "orchestrate" => facts.modes.map(|modes| on_off(modes.orchestrate)),
        "explain" => facts.modes.map(|modes| on_off(modes.explain)),
        "goal" => facts.modes?.goal.as_ref().map(|goal| {
            let tone = if goal.status == "active" {
                Tone::On
            } else {
                Tone::Neutral
            };
            badge(goal_status(&goal.status), tone)
        }),
        "compact" => facts.context.filter(|usage| usage.size > 0).map(|usage| {
            let fraction = usage.fraction();
            let tone = if fraction >= CONTEXT_WARNING {
                Tone::Warning
            } else {
                Tone::Neutral
            };
            badge(format!("{}% used", (fraction * 100.0).round()), tone)
        }),
        "subagent-status" => (facts.running_subagents > 0)
            .then(|| badge(format!("{} running", facts.running_subagents), Tone::On)),
        _ => None,
    }
}

/// The badge an action's row carries: the permission level in effect,
/// amber at Full access.
pub fn action_badge(action: Action, facts: &Facts) -> Option<Badge> {
    match action {
        Action::Attach | Action::Memory => None,
        // What the host reported for the chat (`PiSessionModes.fast`).
        Action::FastMode => facts.modes.map(|modes| on_off(modes.fast)),
        Action::Permissions => facts.permission.map(|level| {
            let tone = if level == SandboxLevel::DangerFullAccess {
                Tone::Warning
            } else {
                Tone::Neutral
            };
            badge(permission_level(level).label, tone)
        }),
    }
}

/// Whether `choice` is the one in effect (the check on its row).
pub fn choice_in_effect(command: &str, choice: &Choice, facts: &Facts) -> bool {
    if command == PERMISSIONS {
        return facts.permission.is_some() && facts.permission == permission_for(choice.value);
    }
    match (command, facts.modes) {
        ("orchestrate", Some(modes)) => {
            choice.value == if modes.orchestrate { "on" } else { "off" }
        }
        ("explain", Some(modes)) => choice.value == if modes.explain { "on" } else { "off" },
        _ => false,
    }
}

/// The line above a command's choices: what is in effect now.
pub fn choice_summary(command: &str, facts: &Facts) -> Option<String> {
    if command == PERMISSIONS {
        return facts
            .permission
            .map(|level| format!("Now: {}", permission_level(level).label));
    }
    let modes = facts.modes?;
    match command {
        "orchestrate" => Some(format!(
            "Adaptive orchestration is {}",
            if modes.orchestrate { "on" } else { "off" }
        )),
        "explain" => Some(
            if modes.explain {
                "The session explainer is on and follows the chat"
            } else {
                "The session explainer is off"
            }
            .into(),
        ),
        "goal" => Some(match &modes.goal {
            Some(goal) => format!("{}: {}", goal_status(&goal.status), goal.text),
            None => "No goal yet. Type one to start it.".into(),
        }),
        _ => None,
    }
}

/// pi-goal's status in words.
fn goal_status(status: &str) -> String {
    match status {
        "active" => "Running".into(),
        "paused" => "Paused".into(),
        "blocked" => "Blocked".into(),
        "usage_limited" => "Usage limit".into(),
        "budget_limited" => "Budget limit".into(),
        "complete" => "Done".into(),
        other => other.replace('_', " "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cypher_engine::pi::session_modes::PiGoal;

    /// A Pi chat's own composer: every action but a native chat's `/fast`.
    const PI_ACTIONS: [Action; 3] = [Action::Attach, Action::Permissions, Action::Memory];

    /// A native Claude chat's composer lists its own `/fast` under Agent
    /// modes, badged with the host's reading, found by what one would type.
    #[test]
    fn a_native_chats_fast_mode_is_an_agent_mode_with_its_state() {
        let commands = catalog();
        let actions = [Action::Attach, Action::Memory, Action::FastMode];
        let menu = command_level(&actions, &commands, |_| false, "");
        assert_eq!(
            names(&menu, &commands),
            [
                "# Message",
                "Attach files",
                "# Conversation",
                "/memory",
                "# Agent modes",
                "/fast"
            ]
        );
        for query in ["fast", "speed"] {
            let menu = command_level(&actions, &commands, |_| false, query);
            assert_eq!(
                menu.rows,
                [
                    Row::Header(CommandGroup::AgentModes.title()),
                    Row::Action(Action::FastMode)
                ],
                "{query}"
            );
        }
        let on = PiSessionModes {
            fast: true,
            ..PiSessionModes::default()
        };
        let off = PiSessionModes::default();
        let facts = |modes| Facts {
            modes,
            context: None,
            running_subagents: 0,
            permission: None,
        };
        assert_eq!(
            action_badge(Action::FastMode, &facts(Some(&on))),
            Some(badge("On", Tone::On))
        );
        assert_eq!(
            action_badge(Action::FastMode, &facts(Some(&off))),
            Some(badge("Off", Tone::Off))
        );
        assert_eq!(action_badge(Action::FastMode, &facts(None)), None);
    }

    /// docs/design/runtimes.md §15.12: a native chat's `/` menu lists its
    /// host's commands as a Pi chat's does: `/compact` (Claude Code's own,
    /// the host's `nativeCommands` in chat-controls-v1.json) under
    /// Conversation, beside the chat's own `/fast`; since §15.16 the
    /// subagents' commands too, grouped and shown by default as on Pi
    /// (`orchestrate` among the modes, `subagent-status` under Subagents;
    /// `subagents` and `subagent-retry` turned on in Settings → Commands).
    #[test]
    fn a_native_chats_menu_offers_its_hosts_compact() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../protocol/vectors/chat-controls-v1.json"
        ))
        .unwrap();
        let commands: Vec<SlashCommand> =
            serde_json::from_value(vectors["nativeCommands"].clone()).unwrap();
        let actions = [Action::Attach, Action::Memory, Action::FastMode];
        let shown = |name: &str| crate::prefs::slash_commands::SHOWN_BY_DEFAULT.contains(&name);
        let menu = command_level(&actions, &commands, shown, "");
        assert_eq!(
            names(&menu, &commands),
            [
                "# Message",
                "Attach files",
                "# Conversation",
                "/memory",
                "compact",
                "# Agent modes",
                "/fast",
                "orchestrate",
                "# Subagents",
                "subagent-status"
            ]
        );
        let all = command_level(&actions, &commands, |_| true, "");
        assert_eq!(
            names(&all, &commands)[6..],
            [
                "/fast",
                "orchestrate",
                "# Subagents",
                "subagents",
                "subagent-retry",
                "subagent-status"
            ]
        );
        let menu = command_level(&actions, &commands, shown, "comp");
        assert_eq!(
            menu.preferred
                .map(|ix| menu.rows[menu.selectable[ix]].clone()),
            Some(Row::Command(0))
        );
    }

    fn command(name: &str) -> SlashCommand {
        SlashCommand {
            name: name.into(),
            description: String::new(),
            input_hint: None,
            ..Default::default()
        }
    }

    fn catalog() -> Vec<SlashCommand> {
        [
            "goal",
            "fast",
            "orchestrate",
            "subagents",
            "subagent-status",
            "skill:wiki",
            "compact",
            "mcp",
        ]
        .into_iter()
        .map(command)
        .collect()
    }

    fn names(menu: &Menu, commands: &[SlashCommand]) -> Vec<String> {
        menu.rows
            .iter()
            .map(|row| match row {
                Row::Header(title) => format!("# {title}"),
                Row::Action(action) => action.label().to_string(),
                Row::Command(ix) => commands[*ix].name.clone(),
                Row::Choice(choice) => choice.value.to_string(),
            })
            .collect()
    }

    #[test]
    fn commands_group_under_headers_in_page_order() {
        let commands = catalog();
        let menu = command_level(&PI_ACTIONS, &commands, |name| name != "mcp", "");
        assert_eq!(
            names(&menu, &commands),
            [
                "# Message",
                "Attach files",
                "# Conversation",
                "/memory",
                "compact",
                "# Agent modes",
                "/permissions",
                "goal",
                "fast",
                "orchestrate",
                "# Subagents",
                "subagents",
                "subagent-status",
                "# Skills",
                "skill:wiki",
            ]
        );
        // Headers are skipped by the keyboard; the top row is preferred.
        assert_eq!(menu.selectable, [1, 3, 4, 6, 7, 8, 9, 11, 12, 14]);
        assert_eq!(menu.preferred, Some(0));
    }

    #[test]
    fn attach_is_offered_with_no_command_turned_on() {
        let commands = catalog();
        let menu = command_level(&[Action::Attach], &commands, |_| false, "");
        assert_eq!(names(&menu, &commands), ["# Message", "Attach files"]);
        // Found by what someone looking for it would type.
        for query in ["att", "files", "image", "upload"] {
            let menu = command_level(&[Action::Attach], &commands, |_| false, query);
            assert_eq!(
                menu.rows,
                [Row::Header(ACTIONS_HEADING), Row::Action(Action::Attach)],
                "{query}"
            );
        }
        assert!(
            command_level(&[Action::Attach], &commands, |_| false, "fast")
                .rows
                .is_empty()
        );
    }

    #[test]
    fn the_best_match_is_preferred_even_in_a_later_group() {
        let commands = catalog();
        let menu = command_level(&[Action::Attach], &commands, |_| true, "fa");
        assert_eq!(names(&menu, &commands), ["# Agent modes", "fast"]);
        // Prefix matches beat substrings: `subagents` (Subagents group) wins
        // over `fast` and `orchestrate`, which only contain an "s" and sit in
        // the earlier Agent modes group.
        let menu = command_level(&[], &commands, |_| true, "s");
        assert_eq!(menu.rows[0], Row::Header(CommandGroup::AgentModes.title()));
        let preferred = menu.selectable[menu.preferred.unwrap()];
        assert_eq!(menu.rows[preferred], Row::Command(3));
    }

    #[test]
    fn choices_filter_by_prefix() {
        let menu = choice_level("orchestrate", "o");
        assert_eq!(names(&menu, &[]), ["on", "off"]);
        assert_eq!(menu.preferred, Some(0));
        assert!(choice_level("orchestrate", "x").selectable.is_empty());
        assert!(choice_level("fast", "").rows.is_empty());
    }

    #[test]
    fn choice_tokens_follow_the_first_argument_word() {
        let token = choice_token("/orchestrate of", 15).unwrap();
        assert_eq!(token.command, "orchestrate");
        assert_eq!(token.range, 13..15);
        assert_eq!(token.query, "of");
        // Right after the space: an empty query over an empty word.
        let token = choice_token("/goal ", 6).unwrap();
        assert_eq!((token.range, token.query.as_str()), (6..6, ""));
        // Still in the command name, past the first word, a second word, or
        // a line break: not a choice.
        assert!(choice_token("/goal", 5).is_none());
        assert!(choice_token("/goal pause now", 15).is_none());
        assert!(choice_token("/goal edit ship it", 8).is_none());
        assert!(choice_token("/goal\npause", 11).is_none());
        assert!(choice_token("goal pause", 10).is_none());
    }

    #[test]
    fn badges_say_what_is_in_effect() {
        let modes = PiSessionModes {
            fast: true,
            codemode: false,
            orchestrate: false,
            explain: true,
            goal: Some(PiGoal {
                status: "paused".into(),
                text: "Ship the menu".into(),
            }),
        };
        let facts = Facts {
            modes: Some(&modes),
            context: Some(ContextUsage {
                used: 170_000,
                size: 200_000,
            }),
            running_subagents: 2,
            permission: None,
        };
        assert_eq!(command_badge("fast", &facts), Some(badge("On", Tone::On)));
        assert_eq!(
            command_badge("scripts", &facts),
            Some(badge("Off", Tone::Off))
        );
        assert_eq!(
            command_badge("orchestrate", &facts),
            Some(badge("Off", Tone::Off))
        );
        assert_eq!(
            command_badge("goal", &facts),
            Some(badge("Paused", Tone::Neutral))
        );
        assert_eq!(
            command_badge("compact", &facts),
            Some(badge("85% used", Tone::Warning))
        );
        assert_eq!(
            command_badge("subagent-status", &facts),
            Some(badge("2 running", Tone::On))
        );
        assert_eq!(command_badge("subagents", &facts), None);
        // Nothing known yet: no badges rather than guesses.
        let unknown = Facts::default();
        assert_eq!(command_badge("fast", &unknown), None);
        assert_eq!(command_badge("compact", &unknown), None);

        assert_eq!(
            command_badge("explain", &facts),
            Some(badge("On", Tone::On))
        );
        assert!(choice_in_effect("explain", &EXPLAIN[0], &facts));
        assert!(!choice_in_effect("explain", &EXPLAIN[1], &facts));
        assert_eq!(
            choice_summary("explain", &facts).as_deref(),
            Some("The session explainer is on and follows the chat")
        );
        assert!(choice_in_effect("orchestrate", &ORCHESTRATE[1], &facts));
        assert!(!choice_in_effect("orchestrate", &ORCHESTRATE[0], &facts));
        assert_eq!(
            choice_summary("goal", &facts).as_deref(),
            Some("Paused: Ship the menu")
        );
        assert_eq!(
            choice_summary("orchestrate", &facts).as_deref(),
            Some("Adaptive orchestration is off")
        );
    }

    #[test]
    fn permissions_lead_agent_modes_without_any_command_turned_on() {
        let commands = catalog();
        let menu = command_level(&PI_ACTIONS, &commands, |_| false, "");
        assert_eq!(
            names(&menu, &commands),
            [
                "# Message",
                "Attach files",
                "# Conversation",
                "/memory",
                "# Agent modes",
                "/permissions"
            ]
        );
        let menu = command_level(&PI_ACTIONS, &commands, |_| false, "memory");
        assert_eq!(
            menu.rows,
            [
                Row::Header(CommandGroup::Conversation.title()),
                Row::Action(Action::Memory)
            ]
        );
        for query in ["perm", "access", "sandbox"] {
            let menu = command_level(&PI_ACTIONS, &commands, |_| false, query);
            assert_eq!(
                menu.rows,
                [
                    Row::Header(CommandGroup::AgentModes.title()),
                    Row::Action(Action::Permissions)
                ],
                "{query}"
            );
        }
    }

    #[test]
    fn permission_choices_check_the_level_in_effect() {
        let facts = Facts {
            permission: Some(SandboxLevel::WorkspaceWrite),
            ..Facts::default()
        };
        let menu = choice_level(PERMISSIONS, "");
        let titles: Vec<&str> = menu
            .rows
            .iter()
            .map(|row| match row {
                Row::Choice(choice) => choice.title(),
                _ => "",
            })
            .collect();
        assert_eq!(titles, ["Ask before edits", "Edit project", "Full access"]);
        let checked: Vec<bool> = PERMISSION_CHOICES
            .iter()
            .map(|choice| choice_in_effect(PERMISSIONS, choice, &facts))
            .collect();
        assert_eq!(checked, [false, true, false]);
        assert_eq!(
            choice_summary(PERMISSIONS, &facts).as_deref(),
            Some("Now: Edit project")
        );
        // Typed by value or by label.
        assert_eq!(choice_level(PERMISSIONS, "fu").rows.len(), 1);
        assert_eq!(choice_level(PERMISSIONS, "edit").rows.len(), 1);
        assert_eq!(permission_for("full"), Some(SandboxLevel::DangerFullAccess));
        assert_eq!(
            permission_for("Ask before edits"),
            Some(SandboxLevel::ReadOnly)
        );
        assert_eq!(permission_for("everything"), None);
        assert_eq!(
            permission_for("workspace"),
            Some(SandboxLevel::WorkspaceWrite),
            "the old name still works"
        );
    }

    #[test]
    fn the_permissions_badge_is_amber_only_at_full_access() {
        let at = |level| Facts {
            permission: Some(level),
            ..Facts::default()
        };
        assert_eq!(
            action_badge(Action::Permissions, &at(SandboxLevel::WorkspaceWrite)),
            Some(badge("Edit project", Tone::Neutral))
        );
        assert_eq!(
            action_badge(Action::Permissions, &at(SandboxLevel::DangerFullAccess)),
            Some(badge("Full access", Tone::Warning))
        );
        assert_eq!(
            action_badge(Action::Attach, &at(SandboxLevel::ReadOnly)),
            None
        );
    }
}
