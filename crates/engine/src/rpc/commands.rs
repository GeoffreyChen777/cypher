//! Custom commands' RPCs (docs/design/commands.md §5.4, §5.5): the owner's
//! commands as Settings → Commands lists and edits them (registry rows of
//! kind `customCommands`, synced to every device), and this device's command
//! files shown for import.

use serde_json::Value;

use super::*;
use crate::commands::custom;
use cypher_proto::{CommandScope, CustomCommand, KIND_CUSTOM_COMMANDS};

/// A command as the editor sends it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Draft {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    argument_hint: Option<String>,
    body: String,
    scope: CommandScope,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveParams {
    command: Draft,
    /// The row being edited, when its name or scope changes (it moves).
    #[serde(default)]
    previous_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteParams {
    id: String,
}

fn all(rpc: &EngineRpc) -> Vec<CustomCommand> {
    let mut commands = rpc.workspace.records::<CustomCommand>(KIND_CUSTOM_COMMANDS);
    commands.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    commands
}

/// `ListCustomCommands {}` → every custom command, by name.
pub(super) fn list_custom_commands(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    RpcReply::value(&all(rpc))
}

/// `SaveCustomCommand {command, previousId?}` → the saved row. Refused: a
/// name the table has, a bad name, an empty or oversized body, a project
/// that doesn't exist, or a name already taken in the same scope by another
/// row being renamed onto it.
pub(super) fn save_custom_command(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: SaveParams = parse_params(params)?;
    let previous = p.previous_id.as_deref().and_then(|id| {
        rpc.workspace
            .record::<CustomCommand>(KIND_CUSTOM_COMMANDS, id)
    });
    let draft = CustomCommand {
        id: String::new(),
        name: p.command.name,
        description: p.command.description,
        argument_hint: p.command.argument_hint,
        body: p.command.body,
        scope: p.command.scope,
        created_at: 0,
        updated_at: 0,
    };
    let id = CustomCommand::row_id(&draft.scope, draft.name.trim());
    let existing = rpc
        .workspace
        .record::<CustomCommand>(KIND_CUSTOM_COMMANDS, &id);
    let moved = previous.as_ref().is_some_and(|prev| prev.id != id);
    if existing.is_some() && (moved || previous.is_none()) {
        return Err(RpcError::Failed(format!(
            "/{} already exists{}.",
            draft.name.trim(),
            if matches!(draft.scope, CommandScope::Project(_)) {
                " in this project"
            } else {
                ""
            }
        )));
    }
    let created_at = previous
        .as_ref()
        .map(|prev| prev.created_at)
        .or(existing.as_ref().map(|row| row.created_at));
    let command = custom::normalized(draft, crate::util::now_ms(), created_at);
    if let Some(problem) = custom::problem(&command) {
        return Err(RpcError::Failed(problem));
    }
    if let CommandScope::Project(space) = &command.scope
        && rpc.workspace.space(space).map_err(failed)?.is_none()
    {
        return Err(RpcError::Failed("That project no longer exists.".into()));
    }
    rpc.workspace
        .put_record(
            KIND_CUSTOM_COMMANDS,
            &command.id,
            &command,
            crate::host::workspace_host::Fields::All,
        )
        .map_err(failed)?;
    if let Some(prev) = previous.filter(|prev| prev.id != command.id) {
        rpc.workspace
            .delete_records(KIND_CUSTOM_COMMANDS, std::slice::from_ref(&prev.id));
    }
    RpcReply::value(&command)
}

/// `DeleteCustomCommand {id}` → `{deleted}`.
pub(super) fn delete_custom_command(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: DeleteParams = parse_params(params)?;
    let deleted = rpc
        .workspace
        .record::<CustomCommand>(KIND_CUSTOM_COMMANDS, &p.id)
        .is_some();
    if deleted {
        rpc.workspace
            .delete_records(KIND_CUSTOM_COMMANDS, std::slice::from_ref(&p.id));
    }
    RpcReply::value(&serde_json::json!({ "deleted": deleted }))
}

/// `ListCommandFiles {}` → this device's command files (§5.5): Claude
/// Code's and Pi's, user-wide and in each of this device's projects.
pub(super) fn list_command_files(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    let home = cypher_env::home_dir();
    let agent_dir = rpc
        .pi_runtime
        .as_ref()
        .map(|runtime| runtime.paths().agent_dir.clone())
        .unwrap_or_else(|| home.join(".pi/agent"));
    let device = rpc.workspace.device_id().to_owned();
    let mut projects: Vec<std::path::PathBuf> = rpc
        .workspace
        .read_spaces()
        .map_err(failed)?
        .into_iter()
        .filter(|space| space.device_id == device && !space.path.is_empty())
        .map(|space| std::path::PathBuf::from(crate::git::repos::expand_home(&space.path)))
        .filter(|path| path.is_dir() && *path != home)
        .collect();
    projects.sort();
    projects.dedup();
    RpcReply::value(&custom::command_files(&home, &agent_dir, &projects))
}
