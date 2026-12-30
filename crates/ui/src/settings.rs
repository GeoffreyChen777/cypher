//! The Settings pages, one module per page plus the shared page widgets.
//! What they edit lives in [`crate::prefs`] (client-local files) or behind
//! engine RPCs.

pub mod antigravity;
pub mod appearance;
pub mod archived;
pub mod behavior;
pub mod commands;
pub mod computer_use;
pub mod context_recovery;
pub mod custom_commands;
pub mod device_pairing;
pub mod device_target;
pub mod devices;
pub mod encryption;
pub mod github;
pub mod goals;
pub mod integrations;
pub mod mcp;
pub mod memory;
pub mod nav_model;
pub mod notifications;
pub mod permissions;
pub mod providers;
pub mod setup;
pub mod shortcuts;
pub mod subagents;
pub mod system_prompt;
pub mod titles;
pub mod translation;
pub mod widgets;
pub mod workflows;
