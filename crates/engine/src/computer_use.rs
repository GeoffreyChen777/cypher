//! Computer Use v1 engine controller, device settings store, lock guard,
//! per-session approval bridge, and local-only scratch screenshot store.
//!
//! Design contract: `docs/design/computer-use.md`.

mod controller;
pub mod preview;
mod runner;
mod settings;
mod tools;

pub use controller::{
    ApprovalBridge, DEFAULT_DESKTOP_IDLE_TIMEOUT, DesktopController, DesktopGuard,
    DesktopHostConfig, DesktopToolError, ReleaseReason, SessionScreenshotSpace,
};
pub use settings::ComputerUseSettingsStore;
pub use tools::{
    COMPUTER_USE_APPROVE_ALL_APPS_OPTION, COMPUTER_USE_APPROVE_OPTION, COMPUTER_USE_DENY_OPTION,
};
