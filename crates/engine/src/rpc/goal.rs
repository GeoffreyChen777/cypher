//! `/goal`'s RPCs (docs/design/commands.md §3): the goal strip's buttons and
//! plans (`SetChatGoal`), the composer's typing lease (`NoteComposing`), the
//! goal tools (`GoalTool`, agent socket), the strip's state
//! (`WatchChatGoal`) and the host's limits (`Get/SetGoalSettings`).

use std::sync::Arc;

use serde_json::Value;

use super::*;
use crate::goal::{GoalCommand, GoalSettings, GoalSpec};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetChatGoalParams {
    chat_id: String,
    /// `start`, `edit`, `pause`, `resume`, `clear`, `status`.
    action: String,
    #[serde(default)]
    objective: Option<String>,
    /// Token budget (`100k`, `1.5m`, or a number).
    #[serde(default)]
    tokens: Option<Value>,
    /// Wall-time limit (`2h`, `90m`).
    #[serde(default)]
    time: Option<String>,
    /// Replace an unfinished goal (the clients' confirm sheet).
    #[serde(default)]
    replace: bool,
    /// `answer`: the owner's answer to a blocked goal (§14.5).
    #[serde(default)]
    answer: Option<String>,
}

/// A command from `SetChatGoal`'s fields; `Err`: the reply.
fn command_of(p: &SetChatGoalParams) -> Result<GoalCommand, String> {
    let spec = || -> Result<GoalSpec, String> {
        let objective = p.objective.clone().unwrap_or_default();
        crate::goal::validate_objective(&objective)?;
        let tokens = match &p.tokens {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => Some(
                n.as_u64()
                    .filter(|n| *n > 0)
                    .ok_or("Invalid token budget")?,
            ),
            Some(Value::String(s)) => Some(
                crate::goal::parse_token_budget(s)
                    .ok_or_else(|| format!("Invalid token budget: {s}"))?,
            ),
            Some(other) => return Err(format!("Invalid token budget: {other}")),
        };
        let time_secs = match p.time.as_deref() {
            None | Some("") => None,
            Some(raw) => Some(
                crate::goal::parse_duration(raw)
                    .ok_or_else(|| format!("Invalid time limit: {raw}"))?,
            ),
        };
        Ok(GoalSpec {
            objective: objective.trim().to_owned(),
            tokens,
            time_secs,
        })
    };
    Ok(match p.action.as_str() {
        "start" => GoalCommand::Start {
            spec: spec()?,
            replace: p.replace,
        },
        "edit" => GoalCommand::Edit(spec()?),
        "pause" => GoalCommand::Pause,
        "resume" => GoalCommand::Resume,
        "clear" => GoalCommand::Clear,
        "status" => GoalCommand::Show,
        other => return Err(format!("Unknown goal action: {other}")),
    })
}

/// `SetChatGoal {chatId, action, objective?, tokens?, time?, replace?,
/// answer?}` → `{reply, warning, goal}` (the goal after it, `null` once
/// cleared). `answer` (a blocked goal's Needs you card, §14.5) resumes the
/// goal with the owner's `answer` as its next message.
pub(super) fn set_chat_goal(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: SetChatGoalParams = parse_params(params)?;
    let out = if p.action == "answer" {
        rpc.sessions
            .answer_goal(&p.chat_id, p.answer.as_deref().unwrap_or_default())
            .map_err(failed)?
    } else {
        let command = command_of(&p).map_err(RpcError::BadParams)?;
        rpc.sessions
            .run_goal_command(&p.chat_id, command, cypher_proto::GoalOrigin::Owner)
            .map_err(failed)?
    };
    RpcReply::value(&serde_json::json!({
        "reply": out.reply,
        "warning": out.warning,
        "goal": out.goal,
    }))
}

/// `NoteComposing {chatId}`: the owner is typing in the chat (§3.5).
pub(super) fn note_composing(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: ChatParams = parse_params(params)?;
    rpc.sessions.note_focused_chat(&p.chat_id);
    rpc.sessions.note_composing(&p.chat_id);
    RpcReply::ok()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoalToolParams {
    chat_id: String,
    tool: String,
    #[serde(default)]
    args: Value,
}

/// `GoalTool {chatId, tool, args, toolUseId?}` → `{text, accepted}`: one goal
/// tool call of a run on this device (§3.4).
pub(super) fn goal_tool(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: GoalToolParams = parse_params(params)?;
    let reply = rpc
        .sessions
        .goal_tool(&p.chat_id, &p.tool, &p.args)
        .map_err(failed)?;
    RpcReply::value(&serde_json::json!({ "text": reply.text, "accepted": reply.accepted }))
}

/// `WatchChatGoal {chatId}`: `{goal, status, automaticLimit}` now and on
/// every change of the chat doc's `meta` (the goal strip, §3.8). `status`
/// is pi-goal's one-line state at the frame's time.
pub(super) fn watch_chat_goal(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let p: ChatParams = parse_params(params)?;
    let handle = rpc.doc_host.open(&p.chat_id).map_err(failed)?;
    let sessions = rpc.sessions.clone();
    Ok(RpcReply::Stream(goal_stream(handle.doc_arc(), sessions)))
}

pub(super) fn goal_frame(goal: Option<&cypher_proto::ChatGoal>, settings: &GoalSettings) -> Value {
    serde_json::json!({
        "goal": goal,
        "status": goal.map(|g| crate::goal::format_status(g, settings, crate::util::now_ms())),
        "automaticLimit": settings.automatic_turns,
    })
}

fn goal_stream(
    doc: Arc<cypher_doc::SessionDoc>,
    sessions: crate::session::engine::SessionsEngine,
) -> BoxStream<'static, Value> {
    let (tx, rx) = tokio::sync::watch::channel(0u64);
    let container = loro::ContainerID::new_root("meta", loro::ContainerType::Map);
    let sub = doc.doc().subscribe(
        &container,
        Arc::new(move |_| {
            tx.send_modify(|v| *v = v.wrapping_add(1));
        }),
    );
    let state = (
        doc,
        sessions,
        rx,
        None::<Option<cypher_proto::ChatGoal>>,
        sub,
    );
    futures::stream::unfold(state, |(doc, sessions, mut rx, last, sub)| async move {
        loop {
            if last.is_some() {
                rx.changed().await.ok()?;
            }
            rx.borrow_and_update();
            let goal = doc.goal();
            if last.as_ref() == Some(&goal) {
                continue;
            }
            let frame = goal_frame(goal.as_ref(), &sessions.goal_settings());
            return Some((frame, (doc, sessions, rx, Some(goal), sub)));
        }
    })
    .boxed()
}

pub(super) fn get_goal_settings(rpc: &EngineRpc) -> Result<RpcReply, RpcError> {
    RpcReply::value(&rpc.sessions.goal_settings())
}

pub(super) fn set_goal_settings(rpc: &EngineRpc, params: Value) -> Result<RpcReply, RpcError> {
    let settings: GoalSettings = parse_params(params)?;
    rpc.sessions.set_goal_settings(settings).map_err(failed)?;
    RpcReply::value(&settings)
}
