//! Cypher-level commands (docs/design/commands.md §2): one command table
//! for every runtime, the `ListCommands` replies built from it, and the
//! routing of a typed `/name` before a turn starts.
//!
//! The table is [`table::TABLE`]; a runtime's adapter is its column there
//! plus what its harness lists (Pi's `get_commands` with the synthesized
//! built-ins, the Claude host's `NATIVE_COMMANDS`). Everything a runtime
//! lists outside the table is a private row (§2.3).

pub mod custom;
pub mod table;
pub mod templates;

use cypher_proto::{Chat, CustomCommand, SandboxLevel, SlashCommand};

pub use table::{Run, Runtime, TABLE};

/// Why a Pi row the table offers is greyed when this device's Pi doesn't
/// list it (an older Runtime, a package turned off).
pub const NOT_IN_RUNTIME: &str = "Not in this device's Pi Runtime";

/// The `ListCommands {table: 1}` reply for `runtime`: every table row the
/// runtime runs or will run (a class-3 one with its reason; a
/// [`Run::Absent`] one is left out), the owner's custom commands (§5, group
/// `yours`), then the runtime's own commands outside the table as `private`
/// rows (a custom command of the same name wins). `listed` is what the
/// chat's harness lists; `chat`, when known, refuses what its chat refuses
/// (a workspace thread) and keeps the custom commands its project is
/// offered; without one every custom row comes, a project's with its
/// `spaceId`, for the client to pick per chat.
pub fn table_listing(
    runtime: Runtime,
    listed: &[SlashCommand],
    chat: Option<&Chat>,
    customs: &[CustomCommand],
) -> Vec<SlashCommand> {
    let mut rows: Vec<SlashCommand> = TABLE
        .iter()
        .filter(|def| !matches!(def.run_on(runtime), Run::Absent(_)))
        .map(|def| {
            let mut row = def.wire(runtime);
            let from_runtime = matches!(def.run_on(runtime), Run::Runtime(_) | Run::Shared);
            if runtime == Runtime::Pi && from_runtime && !listed.iter().any(|c| c.name == def.name)
            {
                row.unavailable = Some(NOT_IN_RUNTIME.into());
                row.run = None;
            }
            if row.unavailable.is_none()
                && let Some(reason) = table::workspace_chat_only(def.name)
                && !chat.is_some_and(|chat| chat.bot.as_ref().is_some_and(|m| m.is_owner_chat()))
            {
                row.unavailable = Some(reason.into());
                row.run = None;
            }
            if row.unavailable.is_none()
                && let Some(chat) = chat
                && let Err(err) =
                    crate::bots::refuse_widening_command(chat, &format!("/{}", def.name))
            {
                row.unavailable = Some(err.to_string());
                row.run = None;
            }
            row
        })
        .collect();
    let mut customs: Vec<&CustomCommand> = match chat {
        Some(chat) => cypher_proto::custom_commands_for(customs, chat.space_id.as_deref()),
        None => customs.iter().collect(),
    };
    customs.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    rows.extend(
        customs
            .iter()
            .filter(|command| table::find(&command.name).is_none())
            .map(|command| custom::wire_row(command)),
    );
    rows.extend(
        listed
            .iter()
            .filter(|command| table::find(&command.name).is_none())
            .filter(|command| !customs.iter().any(|custom| custom.name == command.name))
            .map(table::private_row),
    );
    rows
}

/// What a sent message is, as the engine routes it (§2.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Not a table command (ordinary text, a private or unknown `/name`), or
    /// one the runtime runs (class 1 shared, class 2): the text goes to the
    /// harness unchanged.
    Runtime,
    /// Class 1, run by the engine.
    Engine(EngineCommand),
    /// Class 3, or a client page's text where the runtime has no such
    /// command: the reply, nothing sent.
    Unavailable(String),
}

/// A class 1 command the engine runs itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineCommand {
    /// `/permissions [level]`: `Ok(None)` asks, `Ok(Some)` sets, `Err` is
    /// the word that names no level.
    Permissions(Result<Option<SandboxLevel>, String>),
    /// `/goal …` (docs/design/commands.md §3.2): its arguments.
    Goal(String),
    /// `/topic [first message]` (docs/design/workspace-segments.md §3.2).
    Topic(String),
}

/// The table row a prompt's first token names: `/name` exactly, after
/// leading whitespace.
pub fn command_of(prompt: &str) -> Option<(&'static table::CommandDef, &str)> {
    let text = prompt.trim_start();
    let rest = text.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let def = table::find(&rest[..end])?;
    Some((def, rest[end..].trim()))
}

/// The name of the engine-run command `prompt` is, on any runtime (they
/// change the chat, so only a person's message may run one).
pub fn engine_command_name(prompt: &str) -> Option<&'static str> {
    let (def, _) = command_of(prompt)?;
    [Runtime::Pi, Runtime::Claude, Runtime::Agy]
        .into_iter()
        .any(|runtime| def.run_on(runtime) == Run::Engine)
        .then_some(def.name)
}

/// Route `prompt` for a chat on `runtime`.
pub fn route(runtime: Runtime, prompt: &str) -> Route {
    let Some((def, args)) = command_of(prompt) else {
        return Route::Runtime;
    };
    match def.run_on(runtime) {
        Run::Shared | Run::Runtime(_) | Run::Client { pass: true } => Route::Runtime,
        Run::Client { pass: false } => Route::Unavailable(format!(
            "/{}: {}",
            def.name,
            def.client_note.unwrap_or("Opens on the desktop")
        )),
        Run::Unavailable(reason) | Run::Absent(reason) => {
            Route::Unavailable(format!("/{}: {reason}", def.name))
        }
        Run::Engine => match def.name {
            "goal" => Route::Engine(EngineCommand::Goal(args.to_owned())),
            "topic" => Route::Engine(EngineCommand::Topic(args.to_owned())),
            "permissions" => Route::Engine(EngineCommand::Permissions(if args.is_empty() {
                Ok(None)
            } else {
                table::permission_for(args)
                    .map(Some)
                    .ok_or_else(|| args.to_owned())
            })),
            // Every engine row has its handler above; a row added without
            // one reaches its runtime as text rather than vanishing.
            _ => Route::Runtime,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_by_class_and_runtime() {
        assert_eq!(route(Runtime::Pi, "hello"), Route::Runtime);
        assert_eq!(route(Runtime::Pi, "/tmp/x what is this"), Route::Runtime);
        assert_eq!(route(Runtime::Claude, "/compact focus"), Route::Runtime);
        assert_eq!(route(Runtime::Pi, "/explain on"), Route::Runtime);
        // The Claude driver runs `/explain` and `/scripts` (commands.md §1.2).
        assert_eq!(route(Runtime::Claude, "/explain on"), Route::Runtime);
        assert_eq!(route(Runtime::Claude, "/scripts off"), Route::Runtime);
        assert_eq!(route(Runtime::Pi, "/login x"), Route::Runtime);
        assert_eq!(
            route(Runtime::Claude, "/login"),
            Route::Unavailable("/login: Opens Settings on the desktop".into())
        );
        assert_eq!(
            route(Runtime::Pi, "  /permissions Full access"),
            Route::Engine(EngineCommand::Permissions(Ok(Some(
                SandboxLevel::DangerFullAccess
            ))))
        );
        assert_eq!(
            route(Runtime::Claude, "/permissions"),
            Route::Engine(EngineCommand::Permissions(Ok(None)))
        );
        assert_eq!(
            route(Runtime::Claude, "/permissions everything"),
            Route::Engine(EngineCommand::Permissions(Err("everything".into())))
        );
        // A longer name is another command (or text), never this one.
        assert_eq!(
            route(Runtime::Claude, "/goal --tokens 1k ship it"),
            Route::Engine(EngineCommand::Goal("--tokens 1k ship it".into()))
        );
        assert_eq!(
            route(Runtime::Pi, "/goal"),
            Route::Engine(EngineCommand::Goal(String::new()))
        );
        assert_eq!(route(Runtime::Claude, "/permissionsx"), Route::Runtime);
        assert_eq!(route(Runtime::Claude, "/perm"), Route::Runtime);
    }

    #[test]
    fn a_pi_row_its_runtime_does_not_list_is_greyed() {
        let listed = vec![SlashCommand {
            name: "compact".into(),
            ..SlashCommand::default()
        }];
        let rows = table_listing(Runtime::Pi, &listed, None, &[]);
        let row = |name: &str| rows.iter().find(|row| row.name == name).unwrap();
        assert_eq!(row("compact").unavailable, None);
        assert_eq!(row("explain").unavailable.as_deref(), Some(NOT_IN_RUNTIME));
        // Engine and client rows don't depend on the runtime's list.
        assert_eq!(row("goal").unavailable, None);
        assert_eq!(row("permissions").unavailable, None);
        assert_eq!(row("memory").unavailable, None);
    }

    /// docs/design/antigravity.md §Q6: agy's own `/compact` (class 2),
    /// Cypher's engine and shared commands (class 1), and what isn't on
    /// Antigravity yet (class 3). agy's other commands are never listed;
    /// the driver refuses them when typed.
    /// One rule on every runtime (round 8): what a runtime never runs
    /// (`Run::Absent`) is left out of its `/` menu; what is still to come
    /// (`Run::Unavailable`) is listed greyed with its reason. On Claude that
    /// hides `/export-html` and `/subagent-config`.
    #[test]
    fn every_runtime_hides_what_it_never_runs() {
        for runtime in [Runtime::Pi, Runtime::Claude, Runtime::Agy] {
            let rows = table_listing(runtime, &[], None, &[]);
            for def in TABLE {
                let row = rows.iter().find(|row| row.name == def.name);
                match def.run_on(runtime) {
                    Run::Absent(_) => assert!(row.is_none(), "/{} {runtime:?}", def.name),
                    Run::Unavailable(reason) => assert_eq!(
                        row.and_then(|r| r.unavailable.as_deref()),
                        Some(reason),
                        "/{} {runtime:?}",
                        def.name
                    ),
                    _ => assert!(row.is_some(), "/{} {runtime:?}", def.name),
                }
            }
        }
        for name in ["export-html", "subagent-config"] {
            let def = table::find(name).unwrap();
            assert!(
                matches!(def.run_on(Runtime::Claude), Run::Absent(_)),
                "{name}"
            );
            assert!(matches!(
                route(Runtime::Claude, &format!("/{name}")),
                Route::Unavailable(_)
            ));
        }
    }

    #[test]
    fn the_antigravity_column_follows_the_design() {
        use Runtime::Agy;
        assert_eq!(Runtime::of(cypher_proto::HarnessId::Antigravity), Some(Agy));
        let class = |name: &str| table::find(name).unwrap().class_on(Agy);
        assert_eq!(class("compact"), 2);
        assert_eq!(class("usage"), 2);
        for name in [
            "goal",
            "permissions",
            "topic",
            "memory",
            "explain",
            "scripts",
            "orchestrate",
            "subagents",
            "subagent-status",
            "subagent-retry",
            "provider",
            "login",
            "logout",
        ] {
            assert_eq!(class(name), 1, "{name}");
        }
        for name in ["fast", "export-html", "subagent-config"] {
            assert_eq!(class(name), 3, "{name}");
        }
        assert_eq!(route(Agy, "/compact focus"), Route::Runtime);
        assert_eq!(route(Agy, "/usage"), Route::Runtime);
        assert!(matches!(
            route(Runtime::Pi, "/usage"),
            Route::Unavailable(_)
        ));
        assert!(matches!(
            route(Runtime::Claude, "/usage"),
            Route::Unavailable(_)
        ));
        assert_eq!(route(Agy, "/explain status"), Route::Runtime);
        assert_eq!(route(Agy, "/scripts off"), Route::Runtime);
        assert!(matches!(route(Agy, "/fast on"), Route::Unavailable(_)));
        assert!(matches!(
            route(Agy, "/goal ship it"),
            Route::Engine(EngineCommand::Goal(_))
        ));
        // Not a table row: to the driver, which refuses agy's own commands.
        assert_eq!(route(Agy, "/schedule daily"), Route::Runtime);
        let listed: Vec<SlashCommand> = cypher_harness::agy::NATIVE_COMMANDS
            .iter()
            .map(|(name, description, hint)| SlashCommand {
                name: (*name).into(),
                description: (*description).into(),
                input_hint: hint.map(str::to_owned),
                ..Default::default()
            })
            .collect();
        let rows = table_listing(Agy, &listed, None, &[]);
        // No private rows, and the commands agy never runs are left out
        // (A18): /fast, /export-html, /subagent-config.
        for name in ["fast", "export-html", "subagent-config"] {
            assert!(rows.iter().all(|row| row.name != name), "{name}");
            assert!(matches!(
                route(Agy, &format!("/{name}")),
                Route::Unavailable(_)
            ));
        }
        assert_eq!(rows.len(), TABLE.len() - 3);
        let explain = rows.iter().find(|row| row.name == "explain").unwrap();
        assert_eq!(explain.run.as_deref(), Some("agy:explain"));
        assert_eq!(explain.unavailable, None);
        let scripts = rows.iter().find(|row| row.name == "scripts").unwrap();
        assert_eq!(scripts.run.as_deref(), Some("agy:codemode"));
        assert_eq!(scripts.unavailable, None);
        let compact = rows.iter().find(|row| row.name == "compact").unwrap();
        assert_eq!(compact.run.as_deref(), Some("agy:compact"));
        assert_eq!(compact.unavailable, None);
        let usage = rows.iter().find(|row| row.name == "usage").unwrap();
        assert_eq!(usage.run.as_deref(), Some("agy:usage"));
        assert_eq!(usage.unavailable, None);
    }
}
