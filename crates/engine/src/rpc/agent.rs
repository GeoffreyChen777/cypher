//! The agent socket's service: what an agent process may ask of its engine.
//!
//! Agents are spawned with the engine's keyless `agent.sock` (see
//! `cypher_rpc`'s `local` module) rather than the keyed `engine.sock`. Here
//! they reach only the calls the bundled extensions make — subagents,
//! language detection, a workspace run's bot tools, memory, the goal tools
//! (`GoalTool`, the run's own chat), and the owner's
//! own words and the run's level for the permission check — and only on this
//! device: an agent that follows
//! injected instructions cannot open terminals, change settings, or queue
//! work in chats that run elsewhere.

use std::sync::Arc;

use async_trait::async_trait;
use cypher_rpc::{RpcError, RpcReply, RpcService, methods};
use serde_json::Value;

use super::{EngineRpc, failed};

pub struct AgentRpc {
    inner: Arc<EngineRpc>,
}

impl AgentRpc {
    pub fn new(inner: Arc<EngineRpc>) -> Self {
        Self { inner }
    }

    /// `QueueCommand` and `WatchAgentEvents` address a subagent chat hosted on
    /// this device. `StartSubagent` needs no check here: its handler already
    /// refuses a parent hosted elsewhere.
    fn require_local_child(&self, params: &Value) -> Result<(), RpcError> {
        let chat_id = params
            .get("chatId")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::BadParams("chatId required".into()))?;
        match self.inner.workspace.chat(chat_id).map_err(failed)? {
            Some(chat) if chat.is_child() && chat.device_id == self.inner.doc_host.device_id() => {
                Ok(())
            }
            _ => Err(RpcError::Failed(
                "Agents can only reach subagent chats on this device.".into(),
            )),
        }
    }

    /// `MemoryTool` and `OwnerWords` speak for a chat whose run is on this
    /// device (the memory handler resolves which stores the chat sees, peers
    /// none; the owner's words are read from the chat's ledger, never taken
    /// from the caller).
    fn require_local_chat(&self, params: &Value) -> Result<(), RpcError> {
        let chat_id = params
            .get("chatId")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::BadParams("chatId required".into()))?;
        match self.inner.workspace.chat(chat_id).map_err(failed)? {
            Some(chat) if chat.device_id == self.inner.doc_host.device_id() => Ok(()),
            _ => Err(RpcError::Failed(
                "This answers only runs on this device.".into(),
            )),
        }
    }

    /// `DesktopTool` is strictly restricted to a local headed macOS 14+ desktop
    /// host with Computer Use enabled in Settings (never headless or remote).
    fn require_local_desktop(&self) -> Result<(), RpcError> {
        self.inner.desktop()?.ensure_eligible().map_err(failed)
    }

    /// `BotTool` speaks for a workspace's chat hosted on this device, or for
    /// a topic's close pass there (its `record_decision` and `finish_topic`;
    /// docs/design/workspace-segments.md §7.4). The handler resolves the
    /// workspace and enforces its scope; a pass gets its two tools only.
    fn require_local_bot_chat(&self, params: &Value) -> Result<(), RpcError> {
        let chat_id = params
            .get("chatId")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::BadParams("chatId required".into()))?;
        match self.inner.workspace.chat(chat_id).map_err(failed)? {
            Some(chat)
                if (chat.bot.as_ref().is_some_and(|bot| bot.is_bot_thread())
                    || chat.memory.as_ref().is_some_and(|m| m.topic.is_some()))
                    && chat.device_id == self.inner.doc_host.device_id() =>
            {
                Ok(())
            }
            _ => Err(RpcError::Failed(
                "Workspace tools answer only a workspace's own runs on this device.".into(),
            )),
        }
    }
}

#[async_trait]
impl RpcService for AgentRpc {
    async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
        if params.get("targetDeviceId").is_some() {
            return Err(RpcError::Failed(
                "Agents cannot address other devices.".into(),
            ));
        }
        match method {
            methods::DETECT_PI_LANGUAGE | methods::START_SUBAGENT => {}
            methods::QUEUE_COMMAND | methods::WATCH_AGENT_EVENTS => {
                self.require_local_child(&params)?
            }
            methods::BOT_TOOL => self.require_local_bot_chat(&params)?,
            methods::MEMORY_TOOL
            | methods::OWNER_WORDS
            | methods::PERMISSION_LEVEL
            | methods::GOAL_TOOL => self.require_local_chat(&params)?,
            methods::DESKTOP_TOOL => {
                self.require_local_chat(&params)?;
                self.require_local_desktop()?;
            }
            other => return Err(RpcError::UnknownMethod(other.to_string())),
        }
        self.inner.handle(method, params).await
    }
}
