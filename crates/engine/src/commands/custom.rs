//! Custom commands (docs/design/commands.md §5): the owner's `/name` prompt
//! templates, rows of the synced registry kind `customCommands`
//! ([`cypher_proto::CustomCommand`]). The host that runs a chat expands one
//! ([`route`]) before the turn starts, so every runtime gets plain text; the
//! command table lists them under "Your commands" ([`wire_row`]); Settings →
//! Commands shows a device's command files read-only for import
//! ([`command_files`]).

use std::path::{Path, PathBuf};

use cypher_proto::{
    CUSTOM_COMMAND_BODY_MAX, CommandFile, CommandKind, CommandScope, CustomCommand, SlashCommand,
    custom_commands_for, valid_command_name,
};

use super::{table, templates};

/// The `group` of custom rows in the table reply.
pub const GROUP: &str = "yours";
/// Their glyph key.
pub const ICON: &str = "command";

/// Why `name` can't be a custom command because Cypher's table has it.
pub fn reserved(name: &str) -> Option<String> {
    table::find(name).map(|def| format!("/{} is a Cypher command", def.name))
}

/// The custom command `prompt` runs in a chat of `space_id` (§5.2), and the
/// prompt the runtime gets. A table command (`/goal`) is never a custom one;
/// a runtime's private name (`/perm`) is, when the owner made one.
pub fn route<'a>(
    commands: &'a [CustomCommand],
    space_id: Option<&str>,
    prompt: &str,
) -> Option<(&'a CustomCommand, String)> {
    let text = prompt.trim_start();
    let rest = text.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..end];
    if !valid_command_name(name) || table::find(name).is_some() {
        return None;
    }
    let command = custom_commands_for(commands, space_id)
        .into_iter()
        .find(|command| command.name == name)?;
    Some((
        command,
        templates::expand(&command.body, rest[end..].trim_start()),
    ))
}

/// The effective prompt for a custom command whose expansion is `expanded`:
/// a wrapped agent prompt (comments) keeps its wrapping with the command's
/// text replaced; a prompt already expanded (a steer's re-dispatch) stays.
pub fn with_expansion(agent_prompt: Option<String>, visible: &str, expanded: String) -> String {
    match agent_prompt {
        Some(prompt) if prompt == expanded => prompt,
        Some(prompt) if prompt.contains(visible) => prompt.replacen(visible, &expanded, 1),
        _ => expanded,
    }
}

/// A custom command as a row of the `ListCommands {table: 1}` reply.
pub fn wire_row(command: &CustomCommand) -> SlashCommand {
    SlashCommand {
        name: command.name.clone(),
        description: command.description.clone(),
        input_hint: command.argument_hint.clone(),
        kind: Some(CommandKind::Custom),
        group: Some(GROUP.into()),
        icon: Some(ICON.into()),
        shown_by_default: true,
        run: Some("engine".into()),
        space_id: command.scope.space_id().map(str::to_owned),
        ..SlashCommand::default()
    }
}

// ── command files (§5.5) ────────────────────────────────────────────────────

/// Frontmatter keys an import keeps; every other one is named in `dropped`.
const KEPT_KEYS: [&str; 2] = ["description", "argument-hint"];

/// A file's frontmatter (`---` … `---` at the top, `key: value` lines) and
/// body. Values lose surrounding quotes; anything else is kept as text.
fn frontmatter(text: &str) -> (Vec<(String, String)>, &str) {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let Some(after) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (Vec::new(), text);
    };
    let mut fields = Vec::new();
    let mut offset = 0;
    for line in after.split_inclusive('\n') {
        offset += line.len();
        let trimmed = line.trim_end_matches(['\n', '\r']);
        if trimmed == "---" {
            return (fields, &after[offset..]);
        }
        if let Some((key, value)) = trimmed.split_once(':')
            && !key.starts_with([' ', '\t'])
        {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(value);
            fields.push((key.trim().to_owned(), value.to_owned()));
        }
    }
    // No closing line: not frontmatter.
    (Vec::new(), text)
}

/// One command file as Settings shows it: what an import keeps and leaves out.
pub fn command_file(
    source: &str,
    place: &str,
    path: &Path,
    name: String,
    text: &str,
) -> CommandFile {
    let (fields, body) = frontmatter(text);
    let mut dropped: Vec<String> = fields
        .iter()
        .filter(|(key, _)| !KEPT_KEYS.contains(&key.as_str()))
        .map(|(key, _)| key.clone())
        .collect();
    let field = |key: &str| {
        fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };
    // Claude Code runs `!`-lines as shell and inlines `@file`s; Cypher runs neither.
    let mut kept = Vec::new();
    for line in body.lines() {
        let start = line.trim_start();
        if start.starts_with('!') {
            dropped.push(format!(
                "the shell line `{}`",
                start.chars().take(60).collect::<String>()
            ));
        } else if start.starts_with('@') {
            dropped.push(format!(
                "the file line `{}`",
                start.chars().take(60).collect::<String>()
            ));
        } else {
            kept.push(line);
        }
    }
    let body = kept.join("\n").trim().to_owned();
    let problem = if !valid_command_name(&name) {
        Some(format!(
            "\"{name}\" isn't a command name Cypher takes: pick another when importing."
        ))
    } else if let Some(reserved) = reserved(&name) {
        Some(format!("{reserved}: pick another name when importing."))
    } else if body.len() > CUSTOM_COMMAND_BODY_MAX {
        Some("Longer than a custom command holds (8 KiB).".into())
    } else if body.is_empty() {
        Some("Nothing to import: the file has no prompt.".into())
    } else {
        None
    };
    CommandFile {
        source: source.into(),
        place: place.into(),
        path: path.display().to_string(),
        name,
        description: field("description").unwrap_or_default(),
        argument_hint: field("argument-hint"),
        body,
        dropped,
        problem,
    }
}

/// The `*.md` files of `dir` (and, for Claude Code, one level of
/// subfolders: `sub/x.md` is `/sub-x`), sorted.
fn markdown_files(dir: &Path, subfolders: bool) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut entries: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            if subfolders {
                let prefix = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                for (file, name) in markdown_files(&path, false) {
                    out.push((file, format!("{prefix}-{name}")));
                }
            }
        } else if path.extension().is_some_and(|ext| ext == "md")
            && let Some(stem) = path.file_stem()
        {
            out.push((path.clone(), stem.to_string_lossy().into_owned()));
        }
    }
    out
}

/// Pi skills under `dir`: `<name>/SKILL.md`.
fn skill_files(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut entries: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    entries.sort();
    for path in entries {
        let skill = path.join("SKILL.md");
        if skill.is_file()
            && let Some(name) = path.file_name()
        {
            out.push((skill, name.to_string_lossy().into_owned()));
        }
    }
    out
}

/// Files of one source and place: `(path, command name)`.
type Found = Vec<(PathBuf, String)>;

/// The largest file read (a command file is a prompt, not a document).
const FILE_READ_MAX: u64 = 64 * 1024;

/// Every command file on this device (§5.5): Claude Code's user and project
/// commands, Pi's user and project prompt templates, Pi's user skills.
/// `projects` are this device's project folders.
pub fn command_files(home: &Path, agent_dir: &Path, projects: &[PathBuf]) -> Vec<CommandFile> {
    let mut sources: Vec<(&str, &str, Found)> = vec![
        (
            "claude",
            "user",
            markdown_files(&home.join(".claude/commands"), true),
        ),
        (
            "pi",
            "user",
            markdown_files(&agent_dir.join("prompts"), false),
        ),
        ("pi-skill", "user", skill_files(&agent_dir.join("skills"))),
    ];
    for project in projects {
        sources.push((
            "claude",
            "project",
            markdown_files(&project.join(".claude/commands"), true),
        ));
        sources.push((
            "pi",
            "project",
            markdown_files(&project.join(".pi/prompts"), false),
        ));
    }
    let mut out = Vec::new();
    for (source, place, files) in sources {
        for (path, name) in files {
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.len() > FILE_READ_MAX {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let name = name.to_lowercase().replace(['_', ' ', ':', '.'], "-");
            out.push(command_file(source, place, &path, name, &text));
        }
    }
    out
}

/// A command as saved: the scope and name give its row (a rename or a new
/// scope moves it, [`CustomCommand::row_id`]).
pub fn normalized(mut command: CustomCommand, now: i64, created_at: Option<i64>) -> CustomCommand {
    command.name = command.name.trim().to_owned();
    command.description = command.description.trim().to_owned();
    command.argument_hint = command
        .argument_hint
        .map(|hint| hint.trim().to_owned())
        .filter(|hint| !hint.is_empty());
    command.id = CustomCommand::row_id(&command.scope, &command.name);
    command.created_at = created_at.unwrap_or(now);
    command.updated_at = now;
    command
}

/// What [`normalized`] refuses to save, with the table's reserved names.
pub fn problem(command: &CustomCommand) -> Option<String> {
    reserved(&command.name).or_else(|| command.problem())
}

/// Whether a command's scope is one project (Settings groups them).
pub fn project_of(command: &CustomCommand) -> Option<&str> {
    match &command.scope {
        CommandScope::Project(space) => Some(space),
        CommandScope::You => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, body: &str, scope: CommandScope) -> CustomCommand {
        normalized(
            CustomCommand {
                id: String::new(),
                name: name.into(),
                description: format!("{name} things"),
                argument_hint: Some("file".into()),
                body: body.into(),
                scope,
                created_at: 0,
                updated_at: 0,
            },
            5,
            None,
        )
    }

    #[test]
    fn routes_a_custom_command_with_its_arguments() {
        let all = vec![
            command("review", "Review $1 for ${2:-bugs}", CommandScope::You),
            command(
                "review",
                "Project review of $@",
                CommandScope::Project("s1".into()),
            ),
            command("perm", "my perm", CommandScope::You),
            command("goal", "never", CommandScope::You),
        ];
        let expanded =
            |space, prompt| route(&all, space, prompt).map(|(c, text)| (c.id.clone(), text));
        assert_eq!(
            expanded(None, "/review a.ts \"style issues\""),
            Some(("you:review".into(), "Review a.ts for style issues".into()))
        );
        assert_eq!(
            expanded(Some("s1"), "  /review a.ts b.ts"),
            Some((
                "project:s1:review".into(),
                "Project review of a.ts b.ts".into()
            ))
        );
        assert_eq!(
            expanded(None, "/review"),
            Some(("you:review".into(), "Review  for bugs".into()))
        );
        // A runtime's private name may be reused; a table name never.
        assert_eq!(
            expanded(None, "/perm"),
            Some(("you:perm".into(), "my perm".into()))
        );
        assert_eq!(expanded(None, "/goal ship"), None);
        assert_eq!(expanded(None, "/reviews x"), None);
        assert_eq!(expanded(None, "review x"), None);
        assert_eq!(expanded(None, "/tmp/x"), None);
    }

    #[test]
    fn a_wrapped_prompt_keeps_its_wrapping() {
        assert_eq!(with_expansion(None, "/r x", "R x".into()), "R x");
        assert_eq!(
            with_expansion(Some("<c>q</c>\n\n/r x".into()), "/r x", "R x".into()),
            "<c>q</c>\n\nR x"
        );
        assert_eq!(
            with_expansion(Some("R x".into()), "/r x", "R x".into()),
            "R x"
        );
    }

    #[test]
    fn reserved_names_and_rows() {
        assert_eq!(
            reserved("goal").as_deref(),
            Some("/goal is a Cypher command")
        );
        assert_eq!(reserved("perm"), None);
        let c = command("review", "x", CommandScope::You);
        assert!(problem(&c).is_none());
        assert!(
            problem(&command("compact", "x", CommandScope::You))
                .unwrap()
                .contains("Cypher command")
        );
        let row = wire_row(&command("review", "x", CommandScope::Project("s1".into())));
        assert_eq!(row.kind, Some(CommandKind::Custom));
        assert_eq!(row.group.as_deref(), Some("yours"));
        assert_eq!(row.space_id.as_deref(), Some("s1"));
        assert_eq!(row.input_hint.as_deref(), Some("file"));
        assert!(row.shown_by_default);
    }

    #[test]
    fn command_files_are_read_for_import() {
        let home = tempfile::tempdir().unwrap();
        let agent = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let cc = home.path().join(".claude/commands");
        std::fs::create_dir_all(cc.join("git")).unwrap();
        std::fs::write(
            cc.join("Fix_Issue.md"),
            "---\ndescription: \"Fix an issue\"\nargument-hint: [number]\nallowed-tools: Bash(git:*)\nmodel: opus\n---\nFix issue #$ARGUMENTS.\n!`git status`\n@src/lib.rs\nThen test.\n",
        )
        .unwrap();
        std::fs::write(cc.join("git/push.md"), "Push the branch").unwrap();
        std::fs::create_dir_all(agent.path().join("prompts")).unwrap();
        std::fs::write(agent.path().join("prompts/goal.md"), "a goal").unwrap();
        std::fs::create_dir_all(agent.path().join("skills/tidy")).unwrap();
        std::fs::write(
            agent.path().join("skills/tidy/SKILL.md"),
            "---\nname: tidy\ndescription: Tidy up\n---\n# Tidy\nDo it.",
        )
        .unwrap();
        std::fs::create_dir_all(project.path().join(".pi/prompts")).unwrap();
        std::fs::write(project.path().join(".pi/prompts/ship.md"), "Ship $1").unwrap();

        let files = command_files(home.path(), agent.path(), &[project.path().to_path_buf()]);
        let names: Vec<_> = files
            .iter()
            .map(|f| (f.source.as_str(), f.place.as_str(), f.name.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("claude", "user", "fix-issue"),
                ("claude", "user", "git-push"),
                ("pi", "user", "goal"),
                ("pi-skill", "user", "tidy"),
                ("pi", "project", "ship"),
            ]
        );
        let fix = &files[0];
        assert_eq!(fix.description, "Fix an issue");
        assert_eq!(fix.argument_hint.as_deref(), Some("[number]"));
        assert_eq!(fix.body, "Fix issue #$ARGUMENTS.\nThen test.");
        assert_eq!(
            fix.dropped,
            [
                "allowed-tools",
                "model",
                "the shell line `!`git status``",
                "the file line `@src/lib.rs`"
            ]
        );
        assert_eq!(fix.problem, None);
        assert_eq!(
            files[2].problem.as_deref(),
            Some("/goal is a Cypher command: pick another name when importing.")
        );
        assert_eq!(files[3].body, "# Tidy\nDo it.");
        assert_eq!(files[3].description, "Tidy up");
        assert_eq!(files[3].dropped, ["name"]);
    }
}
