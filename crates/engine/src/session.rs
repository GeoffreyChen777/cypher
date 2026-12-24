//! Agent sessions: the sessions engine and its run loop, forks, side chats,
//! context recovery, the run journal, titles and scratch directories.

pub mod context_recovery;
pub(crate) mod engine;
pub mod forks;
pub(crate) mod helper_model;
pub mod journal;
pub mod memory_pool;
pub mod migrations;
pub mod model_service;
pub mod native;
pub(crate) mod progress;
pub(crate) mod scratch;
pub(crate) mod side_chats;
pub(crate) mod title_settings;
pub(crate) mod titles;
