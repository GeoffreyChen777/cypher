//! The table commands the engine answers itself (docs/design/commands.md
//! §2.6): class 1 engine-run rows and class 3 rows, for every runtime. The
//! user entry shows the command as typed; the reply is an assistant entry
//! when no turn runs (as a Pi command's notify reads), a notice on the
//! session row while one does. Nothing reaches the harness.

use cypher_doc::{MessageComment, MessageStatus, SegmentWriter, fold_event_into_parts};
use cypher_proto::{AgentEvent, HarnessId, NoticeLevel, SessionStatus};

use super::SessionsEngine;
use crate::EngineError;
use crate::commands::{EngineCommand, Route, Runtime, table};
use crate::util::{lock, new_id, now_ms};

impl SessionsEngine {
    /// The engine's own answer to `prompt` on `harness_id`'s runtime, if it
    /// is one the engine answers (class 1 engine-run, class 3); `None`: the
    /// prompt goes to the harness.
    pub(super) fn engine_route(&self, harness_id: HarnessId, prompt: &str) -> Option<Route> {
        let runtime = Runtime::of(harness_id)?;
        match crate::commands::route(runtime, prompt) {
            Route::Runtime => None,
            // An older Runtime has no goal tools (§3.9): pi-goal keeps `/goal`
            // on Pi; a Claude chat is told why.
            Route::Engine(EngineCommand::Goal(_)) if !self.goals_available() => match runtime {
                Runtime::Pi => None,
                Runtime::Claude | Runtime::Agy => Some(Route::Unavailable(format!(
                    "/goal: {}",
                    crate::commands::table::GOAL_NEEDS_RUNTIME
                ))),
            },
            route => Some(route),
        }
    }

    /// The expansion of the custom command `prompt` runs in `chat_id`
    /// (docs/design/commands.md §5.2), if it names one the chat is offered:
    /// the owner's, or its project's (which shadows the owner's).
    pub(super) fn custom_expansion(&self, chat_id: &str, prompt: &str) -> Option<String> {
        if !prompt.trim_start().starts_with('/') {
            return None;
        }
        let ws = self.inner.workspace()?;
        let commands =
            ws.records::<cypher_proto::CustomCommand>(cypher_proto::KIND_CUSTOM_COMMANDS);
        if commands.is_empty() {
            return None;
        }
        let space = ws
            .chat(chat_id)
            .ok()
            .flatten()
            .and_then(|chat| chat.space_id);
        crate::commands::custom::route(&commands, space.as_deref(), prompt)
            .map(|(_, expanded)| expanded)
    }

    /// Answer `route` for `prompt` in `chat_id`: the user entry as typed,
    /// then the reply. Returns the user entry's id.
    pub(super) fn answer_command(
        &self,
        chat_id: &str,
        prompt: &str,
        agent_prompt: Option<&str>,
        message_id: Option<String>,
        route: Route,
    ) -> Result<String, EngineError> {
        // A `/topic` that asked for a new topic: registered once its message
        // and reply are in this chat (below), so the topic it closes holds them.
        let mut topic_request: Option<String> = None;
        let (text, level) = match route {
            Route::Runtime => {
                return Err(EngineError::Other(
                    "not an engine command (routing bug)".into(),
                ));
            }
            Route::Unavailable(reason) => (reason, NoticeLevel::Info),
            Route::Engine(EngineCommand::Permissions(arg)) => {
                self.permissions_command(chat_id, arg)
            }
            Route::Engine(EngineCommand::Goal(args)) => self.goal_command(chat_id, &args),
            Route::Engine(EngineCommand::Topic(args)) => {
                let running = lock(&self.inner.statuses)
                    .get(chat_id)
                    .is_some_and(|session| session.status == SessionStatus::Working);
                match self.topics() {
                    Some(topics) => {
                        let (text, level, requested) = topics.topic_command(chat_id, running);
                        if requested {
                            topic_request = Some(args);
                        }
                        (text, level)
                    }
                    None => (
                        format!("/topic: {}", table::TOPIC_OUTSIDE_WORKSPACE),
                        NoticeLevel::Info,
                    ),
                }
            }
        };
        let comments = MessageComment::from_agent_prompt(agent_prompt.unwrap_or(""));
        let handle = self.doc_handle(chat_id)?;
        let user_id = message_id.unwrap_or_else(new_id);
        handle.write_user_prompt(&user_id, prompt, &comments, now_ms())?;
        let turn_running = lock(&self.inner.statuses)
            .get(chat_id)
            .is_some_and(|session| session.status == SessionStatus::Working);
        if turn_running {
            self.inner.set_notice(chat_id, level, &text);
        } else {
            let mut parts = Vec::new();
            fold_event_into_parts(&mut parts, &AgentEvent::TextDelta { text: text.clone() });
            let writer =
                SegmentWriter::begin(handle.doc(), &new_id(), &self.inner.device_id, now_ms())?;
            writer.finish(&parts, MessageStatus::Complete)?;
        }
        self.inner.note_message(chat_id, prompt);
        if let (Some(args), Some(topics)) = (topic_request, self.topics()) {
            topics.topic_requested(chat_id, &args, Some(&user_id));
        }
        Ok(user_id)
    }

    /// `/permissions [level]`: the chat's level, or set it as the composer's
    /// picker does (the row's config, and its signed launch record), which
    /// a live run picks up through [`Self::apply_live_levels`].
    fn permissions_command(
        &self,
        chat_id: &str,
        arg: Result<Option<cypher_proto::SandboxLevel>, String>,
    ) -> (String, NoticeLevel) {
        let warn = |text: &str| (text.to_owned(), NoticeLevel::Warning);
        let Some(ws) = self.inner.workspace() else {
            return warn("Permissions can't be changed here.");
        };
        let chat = ws.chat(chat_id).ok().flatten();
        let Some(chat) = chat.filter(|_| !self.is_ephemeral(chat_id)) else {
            return warn("A side chat runs at its parent chat's level.");
        };
        if crate::bots::profile::run_sandbox(&ws, &chat).is_some() {
            return warn("This workspace thread runs at its bot's level.");
        }
        // A child's prompts are its parent agent's words, never the owner's:
        // a model must not raise a level by writing the command.
        if chat.is_child() {
            return warn("A subagent's level is set from its parent chat.");
        }
        let current = self.run_level(chat_id);
        let level = match arg {
            Ok(Some(level)) => level,
            Ok(None) => {
                let name = current.map_or("the default", table::permission_label);
                return (format!("Permissions: {name}."), NoticeLevel::Info);
            }
            Err(word) => {
                return warn(&format!(
                    "\"{word}\" isn't a permission level. Choose ask, project or full."
                ));
            }
        };
        let Some(mut config) = chat.config.clone().or_else(|| ws.launch_config(chat_id)) else {
            return warn("This chat has no settings to change yet.");
        };
        config.sandbox = level;
        if let Err(err) = ws.set_chat_config(chat_id, &config) {
            tracing::warn!(chat = %chat_id, error = %err, "/permissions write failed");
            return warn("Permissions couldn't be changed.");
        }
        if let Some(host) = self.inner.doc_host() {
            host.record_chat_launch(chat_id, false, true, false);
        }
        (
            format!("Permissions set to {}.", table::permission_label(level)),
            NoticeLevel::Info,
        )
    }
}
