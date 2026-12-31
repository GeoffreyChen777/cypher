//! cypher-proto — wire types shared by engine, UI, and RPC.
//!
//! Ported from zeron's control wire and harness types.
//! Per-turn token accounting is excluded by design; the `Usage` agent event is kept as a
//! harness-level passthrough (rate-limit meters), never persisted into docs. The one
//! usage surface is the live context-window gauge ([`ContextUsage`]), which rides the
//! engine's local session projection and is never written to a synced doc. The
//! working trailer's tok/s ([`Throughput`]) is an estimate on the same local-only
//! path, never persisted anywhere.

#![forbid(unsafe_code)]

mod agent;
pub mod agent_prompt;
pub mod attachment_refs;
mod bot;
mod bot_records;
mod bot_topics;
mod bot_wire;
pub mod chat_tree;
pub mod command_templates;
mod commands;
mod computer_use;
mod context_recovery;
mod encryption;
mod entities;
pub mod git_refs;
mod github;
mod goal;
mod memory;
pub mod motion;
mod notice;
pub mod notifications;
mod parallel_topics;
mod plan_body;
pub mod rooms;
pub mod scratch;
mod session_fork;
mod session_migration;
mod side_chat;
pub mod slash_command;
pub mod view;
mod workspace;

pub use agent::*;
pub use bot::*;
pub use bot_records::*;
pub use bot_topics::*;
pub use bot_wire::*;
pub use commands::*;
pub use computer_use::*;
pub use context_recovery::*;
pub use encryption::*;
pub use entities::*;
pub use git_refs::{
    GitCommitPreview, GitRef, GitRefResolution, GitRefUnavailable, GithubChecksState,
    GithubChecksSummary, GithubIssuePreview, GithubPullPreview, GithubRefState,
};
pub use github::*;
pub use goal::*;
pub use memory::*;
pub use notice::*;
pub use notifications::*;
pub use parallel_topics::*;
pub use plan_body::*;
pub use session_fork::*;
pub use session_migration::*;
pub use side_chat::*;
pub use workspace::*;
