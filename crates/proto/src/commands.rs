//! Custom commands (docs/design/commands.md §5): the owner's own `/name`
//! prompt templates, Cypher's rather than a runtime's, so they work in every
//! chat on every runtime and on every device.
//!
//! Each command is one registry row of kind [`KIND_CUSTOM_COMMANDS`],
//! synced to every device of the account like the bot records. Its id is
//! its scope and name ([`CustomCommand::row_id`]), so one name has one row
//! per scope however many devices write it; renaming deletes the old row.
//! The host that runs a chat expands the body (crates/engine/src/commands/
//! templates.rs); every runtime sees plain text. Older clients never read the
//! kind. Times are epoch milliseconds.

use serde::{Deserialize, Serialize};

/// Registry row kind of [`CustomCommand`].
pub const KIND_CUSTOM_COMMANDS: &str = "customCommands";

/// The longest body, in UTF-8 bytes (the registry refuses a row over 14 Ki).
pub const CUSTOM_COMMAND_BODY_MAX: usize = 8 * 1024;
/// The longest description and argument hint, in characters.
pub const CUSTOM_COMMAND_DESCRIPTION_MAX: usize = 200;
pub const CUSTOM_COMMAND_HINT_MAX: usize = 100;
/// The longest name (after the leading letter, `^[a-z][a-z0-9-]{0,31}$`).
pub const CUSTOM_COMMAND_NAME_MAX: usize = 32;

/// Where a custom command is offered.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandScope {
    /// Every chat (`"you"`).
    You,
    /// One project's chats (`{"project": "<spaceId>"}`); shadows a `you`
    /// command of the same name there.
    Project(String),
}

impl CommandScope {
    /// The project it belongs to, if any.
    pub fn space_id(&self) -> Option<&str> {
        match self {
            Self::You => None,
            Self::Project(space) => Some(space),
        }
    }

    /// Whether a chat in `space_id` (none: a project-less chat) is offered it.
    pub fn covers(&self, space_id: Option<&str>) -> bool {
        match self {
            Self::You => true,
            Self::Project(space) => space_id == Some(space.as_str()),
        }
    }
}

/// One custom command (a `customCommands` row).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomCommand {
    /// [`CustomCommand::row_id`] of its scope and name.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    /// The prompt template: Pi's placeholders (`$1`, `$@`, `${1:-x}`, …).
    pub body: String,
    pub scope: CommandScope,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

impl CustomCommand {
    /// The row id of `name` in `scope`: `you:<name>`, `project:<spaceId>:<name>`.
    pub fn row_id(scope: &CommandScope, name: &str) -> String {
        match scope {
            CommandScope::You => format!("you:{name}"),
            CommandScope::Project(space) => format!("project:{space}:{name}"),
        }
    }

    /// Why this command can't be saved as it is (`None`: it can). Reserved
    /// names (the command table's) are the engine's check.
    pub fn problem(&self) -> Option<String> {
        if !valid_command_name(&self.name) {
            return Some(format!(
                "\"{}\" can't be a command name: use a lowercase letter, then up to {} lowercase letters, digits or dashes.",
                self.name,
                CUSTOM_COMMAND_NAME_MAX - 1
            ));
        }
        if self.body.trim().is_empty() {
            return Some(format!("/{} needs a prompt.", self.name));
        }
        if self.body.len() > CUSTOM_COMMAND_BODY_MAX {
            return Some(format!(
                "/{}'s prompt is {} bytes; a command holds at most {} (8 KiB).",
                self.name,
                self.body.len(),
                CUSTOM_COMMAND_BODY_MAX
            ));
        }
        if self.description.chars().count() > CUSTOM_COMMAND_DESCRIPTION_MAX {
            return Some(format!(
                "The description is longer than {CUSTOM_COMMAND_DESCRIPTION_MAX} characters."
            ));
        }
        if self
            .argument_hint
            .as_ref()
            .is_some_and(|hint| hint.chars().count() > CUSTOM_COMMAND_HINT_MAX)
        {
            return Some(format!(
                "The argument hint is longer than {CUSTOM_COMMAND_HINT_MAX} characters."
            ));
        }
        if let CommandScope::Project(space) = &self.scope
            && space.trim().is_empty()
        {
            return Some("A project command needs its project.".into());
        }
        None
    }
}

/// `^[a-z][a-z0-9-]{0,31}$` (docs/design/commands.md §5.3).
pub fn valid_command_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name.len() <= CUSTOM_COMMAND_NAME_MAX
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The commands a chat in `space_id` is offered, by name: a project's own
/// shadow the owner's of the same name (§5.3). Sorted by name.
pub fn custom_commands_for<'a>(
    commands: &'a [CustomCommand],
    space_id: Option<&str>,
) -> Vec<&'a CustomCommand> {
    let mut chosen: std::collections::BTreeMap<&str, &CustomCommand> = Default::default();
    for command in commands.iter().filter(|c| c.scope.covers(space_id)) {
        match chosen.get(command.name.as_str()) {
            Some(kept) if matches!(kept.scope, CommandScope::Project(_)) => {}
            _ => {
                chosen.insert(&command.name, command);
            }
        }
    }
    chosen.into_values().collect()
}

/// A command file on one device (`ListCommandFiles`, §5.5): Claude Code's
/// `~/.claude/commands/*.md` and `<project>/.claude/commands/*.md`, Pi's
/// `<agent dir>/prompts/*.md` and `<cwd>/.pi/prompts/*.md`, shown read-only
/// with an Import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandFile {
    /// `claude` or `pi`.
    pub source: String,
    /// `user` (the home/agent dir) or `project` (the project's folder).
    pub place: String,
    pub path: String,
    /// The command name the file gives (its file name, `/` for subfolders as
    /// Claude Code's `a:b`).
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    /// The body an import keeps (frontmatter removed, `!`/`@` lines dropped).
    pub body: String,
    /// What an import leaves out, named (`allowed-tools`, a `!` line, …).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dropped: Vec<String>,
    /// Why it can't be imported as it is (a name custom commands refuse,
    /// a body over the cap); `None`: importable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, scope: CommandScope) -> CustomCommand {
        CustomCommand {
            id: CustomCommand::row_id(&scope, name),
            name: name.into(),
            description: String::new(),
            argument_hint: None,
            body: "do $1".into(),
            scope,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn names_follow_the_rule() {
        for ok in ["a", "review", "fix-bug-2", &format!("a{}", "b".repeat(31))] {
            assert!(valid_command_name(ok), "{ok}");
        }
        for bad in [
            "",
            "A",
            "2a",
            "-a",
            "a_b",
            "a b",
            "ä",
            &format!("a{}", "b".repeat(32)),
        ] {
            assert!(!valid_command_name(bad), "{bad}");
        }
    }

    #[test]
    fn the_row_is_its_scope_and_name() {
        let you = command("review", CommandScope::You);
        assert_eq!(you.id, "you:review");
        let json = serde_json::to_value(&you).unwrap();
        assert_eq!(json["scope"], "you");
        let project = command("review", CommandScope::Project("s1".into()));
        assert_eq!(project.id, "project:s1:review");
        let json = serde_json::to_value(&project).unwrap();
        assert_eq!(json["scope"], serde_json::json!({"project": "s1"}));
        let back: CustomCommand = serde_json::from_value(json).unwrap();
        assert_eq!(back, project);
    }

    #[test]
    fn a_project_command_shadows_yours_in_its_project_only() {
        let all = vec![
            command("review", CommandScope::You),
            command("review", CommandScope::Project("s1".into())),
            command("ship", CommandScope::Project("s2".into())),
            command("alpha", CommandScope::You),
        ];
        let names = |space| {
            custom_commands_for(&all, space)
                .into_iter()
                .map(|c| c.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(None), ["you:alpha", "you:review"]);
        assert_eq!(names(Some("s1")), ["you:alpha", "project:s1:review"]);
        assert_eq!(
            names(Some("s2")),
            ["you:alpha", "you:review", "project:s2:ship"]
        );
    }

    #[test]
    fn problems_are_named() {
        let mut c = command("ok", CommandScope::You);
        assert_eq!(c.problem(), None);
        c.body = "x".repeat(CUSTOM_COMMAND_BODY_MAX + 1);
        assert!(c.problem().unwrap().contains("8 KiB"));
        c.body = "  ".into();
        assert!(c.problem().unwrap().contains("needs a prompt"));
        c.name = "Bad".into();
        assert!(c.problem().unwrap().contains("can't be a command name"));
    }
}
