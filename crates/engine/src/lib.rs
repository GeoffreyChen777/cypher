//! cypher-engine — the headless backend: sessions engine, doc host + command executor,
//! run journal + crash recovery, and the IPC RPC server.
//!
//! Spec: docs/architecture.md §5. Also hosts terminals, repos/diffs, uploads, auth, and
//! the device-room relay.
//!
//! The root re-exports are what an app needs to assemble, lock, authenticate
//! and serve an engine; everything else is addressed by module path
//! (`pi::packages`, `session::forks`, `host::local_import`, …).

mod auth;
pub mod bots;
pub mod commands;
pub mod computer_use;
mod core;
mod device_identity;
pub mod device_trust;
pub mod e2e;
mod error;
pub mod git;
pub mod goal;
mod headless;
pub mod host;
mod instance_lock;
pub mod mcp;
pub mod memory;
pub mod pi;
mod profile;
pub mod registry;
pub mod rpc;
mod runtime;
pub mod session;
mod terminals;
mod uploads;
mod util;

pub use cypher_proto::{EngineInfo, HarnessId, WorkspaceScope};

pub use auth::{Auth, AuthConfig, AuthState, AuthUser, OrgMembership};
pub use computer_use::{
    ComputerUseSettingsStore, DEFAULT_DESKTOP_IDLE_TIMEOUT, DesktopController, DesktopGuard,
    DesktopHostConfig, DesktopToolError, ReleaseReason, SessionScreenshotSpace,
};
pub use core::EngineCore;
pub use error::EngineError;
pub use git::diff_sync::{
    CheckoutDiffSync, capture_commit_diff, capture_diff, capture_diff_against, capture_tree_diff,
    capture_turn_diff, merge_base, read_diff_file_text, snapshot_tree, working_diff_base,
};
pub use git::repos::{Repos, worktree_branch_from_title};
pub use host::doc_host::{ChatDocHandle, CommandTrust, DocHost, DocHostConfig, EdgeConfig};
pub use host::spaces::SpacesSync;
/// Which fields of a bot record a write carries (tests seed records with it).
pub use host::workspace_host::Fields as RecordFields;
pub use host::workspace_host::{ChildChatOutcome, DEFAULT_ORG_ID, DEFAULT_USER_ID, WorkspaceHost};
pub use instance_lock::InstanceLock;
pub use profile::EngineProfile;
pub use registry::{
    HarnessDescriptor, HarnessRegistry, default_registry, default_registry_with_bridge,
};
pub use runtime::{Engine, EngineConfig, EngineRuntime, serve_ipc, shutdown_signal};
pub use session::context_recovery::{ContextRecoveryService, ContextRecoverySettingsStore};
pub use session::engine::{
    FinishHook, FinishPoint, JournaledEvent, QuiesceWindows, Recycle, SessionsEngine, SteerOutcome,
    TurnEvent,
};
pub use session::memory_pool::{BackgroundActivityHook, IdleLimits, IdleTier};
/// Log filter directives the long-running engine adds to its `info` default:
/// the agy driver's stderr at debug for as long as a chat runs.
pub const LOG_DIRECTIVES: &[&str] = &[cypher_harness::agy::probe::STDERR_LOG_DIRECTIVE];
pub use session::forks::SessionForks;
pub use session::journal::RunJournal;
pub use session::side_chats::bounded_transcript_context;
pub use terminals::Terminals;
pub use uploads::Uploads;

/// Measurement seam (`examples/progress_reading_bench.rs`): one progress
/// reading exactly as a run's narration clock asks for it.
#[doc(hidden)]
pub mod bench {
    pub use crate::session::progress::ask as progress_reading;
}
