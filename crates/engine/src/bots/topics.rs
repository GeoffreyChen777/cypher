//! A workspace chat in topics (docs/design/workspace-segments.md): the host
//! side. Each topic is a chat of its own; the index is `botSegments` rows,
//! the owner's decisions `botDecisions` rows, both written here only.

use serde::{Deserialize, Serialize};

use cypher_proto as p;

use crate::EngineError;
use crate::host::workspace_host::WorkspaceHost;

use super::Bots;

/// `SearchWorkspaceHistory` params.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchParams {
    pub bot_id: String,
    pub query: String,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// One hit of `SearchWorkspaceHistory`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub segment_id: String,
    pub chat_id: String,
    pub seq: u32,
    pub entry_id: String,
    pub at: i64,
    pub role: String,
    pub excerpt: String,
    /// `[start, len]` in UTF-16 units of `excerpt`.
    pub matches: Vec<[usize; 2]>,
    pub score: f64,
}

/// `SearchWorkspaceHistory`'s reply.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchReply {
    pub hits: Vec<SearchHit>,
    /// Topics whose transcripts the index doesn't hold (not stored here).
    pub unstored: usize,
    /// Topics not indexed yet.
    pub not_indexed: usize,
}

/// `GetTopicDigest`'s reply.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DigestReply {
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub built_at: Option<i64>,
}

/// One range of `PreviewTopicCut`'s reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRange {
    pub n: u32,
    pub first_at: i64,
    pub last_at: i64,
    pub entries: u32,
    pub owner_messages: u32,
    pub bytes: u64,
    pub first_owner_message: Option<String>,
}

/// `PreviewTopicCut`'s reply.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewReply {
    pub ranges: Vec<PreviewRange>,
}

const NOT_BUILT: &str = "Topics aren't built in this engine yet.";

/// `Mutate retryBotTopicSummary`: a summarized (or fallback) topic back to
/// `pending`, so its host runs the close pass again.
pub fn retry_summary(
    _workspace: &WorkspaceHost,
    _segment: &p::BotSegment,
) -> Result<(), EngineError> {
    Err(EngineError::Other(NOT_BUILT.into()))
}

impl Bots {
    pub async fn search_workspace_history(
        &self,
        _params: &SearchParams,
    ) -> Result<SearchReply, EngineError> {
        Err(EngineError::Other(NOT_BUILT.into()))
    }

    pub fn topic_digest(&self, _chat_id: &str) -> Result<DigestReply, EngineError> {
        Err(EngineError::Other(NOT_BUILT.into()))
    }

    pub fn preview_topic_cut(&self, _bot_id: &str) -> Result<PreviewReply, EngineError> {
        Err(EngineError::Other(NOT_BUILT.into()))
    }

    pub fn revert_topic_migration(&self, _bot_id: &str) -> Result<(), EngineError> {
        Err(EngineError::Other(NOT_BUILT.into()))
    }
}
