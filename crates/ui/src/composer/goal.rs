//! The goal strip above the composer (docs/design/commands.md §3.8): the
//! selected chat's goal from its host's `WatchChatGoal`, with Pause, Resume,
//! Edit and Clear (`SetChatGoal`), and the typing lease (`NoteComposing`)
//! that holds the goal's next message while the owner types (§3.5). The
//! rule of what the strip shows is `protocol/vectors/goal-strip-v1.json`,
//! run here and by the phone.

use std::time::{Duration, Instant};

use gpui::{
    Context, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, Task, div, px,
};
use serde_json::Value;

use cypher_rpc::methods;

use super::{Composer, ComposerTransport};
use crate::kit::theme::Theme;

/// What the strip shows for one `WatchChatGoal` frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalStrip {
    pub objective: String,
    pub status: String,
    pub detail: Option<String>,
    pub actions: Vec<GoalAction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalAction {
    Resume,
    Pause,
    Edit,
    Clear,
}

impl GoalAction {
    pub fn key(self) -> &'static str {
        match self {
            Self::Resume => "resume",
            Self::Pause => "pause",
            Self::Edit => "edit",
            Self::Clear => "clear",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Resume => "Resume",
            Self::Pause => "Pause",
            Self::Edit => "Edit",
            Self::Clear => "Clear",
        }
    }
}

/// The strip for `frame` (the vector's rule); `None`: no goal.
pub fn goal_strip(frame: &Value) -> Option<GoalStrip> {
    let goal = frame.get("goal").filter(|g| g.is_object())?;
    let text = |key: &str| goal.get(key).and_then(Value::as_str).map(str::to_owned);
    let status = text("status").unwrap_or_default();
    let waiting = goal
        .get("waiting")
        .and_then(|w| w.get("reason"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let objective = text("objective")
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    use GoalAction::*;
    let (detail, actions) = match status.as_str() {
        "complete" => (text("summary"), vec![Clear]),
        "active" if waiting.is_some() => (waiting, vec![Resume, Pause, Edit, Clear]),
        "active" => (None, vec![Pause, Edit, Clear]),
        _ => (text("stoppedReason"), vec![Resume, Edit, Clear]),
    };
    Some(GoalStrip {
        objective,
        status: frame
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or(status),
        detail,
        actions,
    })
}

/// How often the composer renews the typing lease (the engine holds an
/// intent while the last one is under 8 s old).
pub const COMPOSING_EVERY: Duration = Duration::from_secs(3);

/// The goal strip's state in one composer.
#[derive(Default)]
pub(super) struct GoalState {
    /// The chat the watch is for, and its latest strip.
    chat: Option<String>,
    pub(super) strip: Option<GoalStrip>,
    task: Option<Task<()>>,
    last_composing: Option<Instant>,
}

impl Composer {
    /// Keep the strip's watch on the selected chat (called each render; a
    /// no-op while the chat is unchanged).
    pub(super) fn sync_goal_watch(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.transport, ComposerTransport::Main) {
            return;
        }
        let chat = self.state.read(cx).selected_chat.clone();
        if self.goal.chat == chat {
            return;
        }
        self.goal.chat = chat.clone();
        self.goal.strip = None;
        self.goal.task = None;
        let (Some(chat), Some(engine)) = (chat, self.state.read(cx).engine().cloned()) else {
            return;
        };
        let target = self.command_target(cx);
        self.goal.task = Some(cx.spawn(async move |this, cx| {
            let mut params = serde_json::json!({ "chatId": chat });
            if let Some(target) = target {
                params["targetDeviceId"] = target.into();
            }
            // A host too old to know the method answers with an error: no strip.
            let Ok(mut rx) = engine
                .client()
                .subscribe(methods::WATCH_CHAT_GOAL, params)
                .await
            else {
                return;
            };
            while let Some(frame) = rx.recv().await {
                let alive = this.update(cx, |composer, cx| {
                    if composer.goal.chat.as_deref() == Some(chat.as_str()) {
                        composer.goal.strip = goal_strip(&frame);
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        }));
    }

    /// The owner typed: renew the chat's typing lease, at most every
    /// [`COMPOSING_EVERY`], while the draft is not empty.
    pub(super) fn note_composing(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.transport, ComposerTransport::Main) {
            return;
        }
        if self.input.read(cx).text().trim().is_empty() {
            return;
        }
        if self
            .goal
            .last_composing
            .is_some_and(|at| at.elapsed() < COMPOSING_EVERY)
        {
            return;
        }
        let (Some(chat), Some(engine)) = (
            self.state.read(cx).selected_chat.clone(),
            self.state.read(cx).engine().cloned(),
        ) else {
            return;
        };
        self.goal.last_composing = Some(Instant::now());
        let target = self.command_target(cx);
        cx.spawn(async move |_, _| {
            let mut params = serde_json::json!({ "chatId": chat });
            if let Some(target) = target {
                params["targetDeviceId"] = target.into();
            }
            if let Err(err) = engine.client().call(methods::NOTE_COMPOSING, params).await {
                tracing::debug!(%err, "NoteComposing unavailable");
            }
        })
        .detach();
    }

    fn goal_action(&mut self, action: GoalAction, cx: &mut Context<Self>) {
        if action == GoalAction::Edit {
            let objective = self
                .goal
                .strip
                .as_ref()
                .map(|strip| strip.objective.clone())
                .unwrap_or_default();
            self.input.update(cx, |input, cx| {
                input.set_text(format!("/goal edit {objective}"), cx)
            });
            return;
        }
        let (Some(chat), Some(engine)) = (
            self.state.read(cx).selected_chat.clone(),
            self.state.read(cx).engine().cloned(),
        ) else {
            return;
        };
        let target = self.command_target(cx);
        cx.spawn(async move |this, cx| {
            let mut params = serde_json::json!({ "chatId": chat, "action": action.key() });
            if let Some(target) = target {
                params["targetDeviceId"] = target.into();
            }
            let result = engine.client().call(methods::SET_CHAT_GOAL, params).await;
            this.update(cx, |composer, cx| {
                composer.failure = match result {
                    Ok(reply) if reply["warning"] == true => {
                        reply["reply"].as_str().map(|s| s.to_owned().into())
                    }
                    Ok(_) => None,
                    Err(err) => Some(format!("The goal couldn't be changed: {err}").into()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The strip, when the chat has a goal.
    pub(super) fn render_goal_strip(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let strip = self.goal.strip.clone()?;
        let line = match &strip.detail {
            Some(detail) => format!("{} · {detail}", strip.status),
            None => strip.status.clone(),
        };
        let mut row = div()
            .id("composer-goal-strip")
            .mx(px(4.0))
            .mt(px(6.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface_raised)
            .px(px(12.0))
            .py(px(7.0))
            .text_size(px(12.0))
            .text_color(theme.text)
            .child(
                crate::kit::icons::icon(crate::kit::icons::FLAG)
                    .size(px(14.0))
                    .text_color(theme.text_muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(div().truncate().child(strip.objective.clone()))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child(line),
                    ),
            );
        for action in strip.actions {
            row = row.child(
                div()
                    .id(gpui::SharedString::from(format!(
                        "composer-goal-{}",
                        action.key()
                    )))
                    .flex_none()
                    .rounded(px(7.0))
                    .px(px(9.0))
                    .py(px(5.0))
                    .text_color(theme.text_muted)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.element_hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.goal_action(action, cx)))
                    .child(action.label()),
            );
        }
        Some(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// protocol/vectors/goal-strip-v1.json: the desktop's rule.
    #[test]
    fn goal_strip_vectors() {
        let vector: Value = serde_json::from_str(include_str!(
            "../../../../protocol/vectors/goal-strip-v1.json"
        ))
        .unwrap();
        for case in vector["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let got = goal_strip(&case["frame"]).map(|strip| {
                serde_json::json!({
                    "objective": strip.objective,
                    "status": strip.status,
                    "detail": strip.detail,
                    "actions": strip.actions.iter().map(|a| a.key()).collect::<Vec<_>>(),
                })
            });
            assert_eq!(got.unwrap_or(Value::Null), case["expect"], "{name}");
        }
    }
}
