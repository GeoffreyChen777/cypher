//! New-user 3-step onboarding wizard:
//! 1. Welcome & Mode Selection (`Local` vs `Sign in & enable sync`)
//! 2. Connect Your Models (Claude Code CLI, ChatGPT OAuth, Antigravity, Devin,
//!    and a collapsed-by-default OpenAI-compatible API gateway form)
//! 3. Pick Your First Project & optional Workspace
//!
//! Agent Runtime downloads quietly in the background (auto-started on open when
//! not installed) and surfaces compact progress in the persistent bottom footer.

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, Focusable as _, IntoElement, KeyDownEvent, Render,
    Subscription, Task, Window, div, prelude::*, px,
};

use cypher_engine::pi::packages::PiPackagesSnapshot;
use cypher_engine::pi::providers::PiProvidersSnapshot;
use cypher_engine::pi::runtime::PiRuntimeStatus;
use cypher_proto::{AuthState, Bot, FolderListing, WorkspaceScope};

use crate::kit::popover::Loadable;
use crate::kit::theme::Theme;
use crate::settings::antigravity::AntigravityControl;
use crate::settings::device_target::DeviceTarget;
use crate::state::{AppState, ConnectionStatus};

mod runtime;
mod step_models;
mod step_project;
mod step_welcome;

pub(super) use runtime::runtime_progress_label;

use step_models::{GatewayForm, InlineOauth};
use step_project::SelectedFolder;

/// Shell listens for these events from [`SetupPage`].
#[derive(Debug, Clone)]
pub enum SetupEvent {
    /// Complete/skip onboarding and reveal the workspace.
    Continue,
    /// Open Settings → Providers (`ProviderIntent::List`).
    #[allow(dead_code)]
    ConfigureProviders,
    /// Start the real browser sign-in + sync flow from Step 1 without
    /// dismissing the onboarding wizard.
    StartSyncSignIn,
    /// Step changed inside the wizard so the shell's titlebar label updates.
    StepChanged,
    /// Complete onboarding after creating the first project (and optionally a
    /// Workspace pointing at it).
    Finish {
        space_id: Option<String>,
        bot: Option<Bot>,
    },
}

/// Wizard step (1..=3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupStep {
    Welcome,
    Models,
    Project,
}

impl SetupStep {
    pub const ALL: [Self; 3] = [Self::Welcome, Self::Models, Self::Project];

    pub fn number(self) -> usize {
        match self {
            Self::Welcome => 1,
            Self::Models => 2,
            Self::Project => 3,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Welcome => "Welcome",
            Self::Models => "Models",
            Self::Project => "First Project",
        }
    }

    /// Subtle titlebar label: `Step N of 3 · Welcome / Models / First Project`.
    pub fn header_label(self) -> String {
        format!("Step {} of 3 · {}", self.number(), self.title())
    }
}

/// Step 1 choice: local-first (default) or sign in & enable sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupMode {
    Local,
    Sync,
}

/// Whether the first-run overlay should cover the ready app.
pub fn setup_should_show(completed: bool, debug: bool, dismissed: bool) -> bool {
    !dismissed && (debug || !completed)
}

pub(super) enum Busy {
    Pi,
}

pub struct SetupPage {
    state: Entity<AppState>,
    _state_observer: Subscription,
    _target: Entity<DeviceTarget>,
    antigravity: Entity<AntigravityControl>,
    _agy_observer: Subscription,
    step: SetupStep,
    mode: SetupMode,
    sync_sign_in_requested: bool,
    initial_runtime_checked: bool,
    existing_runtime_detected: bool,
    packages: Loadable<PiPackagesSnapshot>,
    runtime_error: Option<String>,
    busy: Option<Busy>,
    runtime_status: Option<PiRuntimeStatus>,
    load_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    progress_task: Option<Task<()>>,
    // Step 2: Models
    claude_cli_path: Option<String>,
    claude_detect_task: Option<Task<()>>,
    providers: Loadable<PiProvidersSnapshot>,
    providers_task: Option<Task<()>>,
    oauth: Option<InlineOauth>,
    gateway_form: Option<GatewayForm>,
    models_notice: Option<String>,
    // Step 3: Project & Workspace
    folder_listing: Loadable<FolderListing>,
    folder_home: Option<String>,
    folder_initial_done: bool,
    folder_task: Option<Task<()>>,
    selected_folder: Option<SelectedFolder>,
    create_workspace: bool,
    created_space: Option<(String, String)>,
    finish_busy: bool,
    finish_error: Option<String>,
    finish_task: Option<Task<()>>,
    // Focus & scrolling
    page_focus: FocusHandle,
    focus_pending: bool,
    scroll: gpui::ScrollHandle,
    folder_scroll: gpui::ScrollHandle,
}

impl EventEmitter<SetupEvent> for SetupPage {}

impl SetupPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let initial_mode = if state.read(cx).workspace_scope == Some(WorkspaceScope::Synced) {
            SetupMode::Sync
        } else {
            SetupMode::Local
        };
        let target = cx.new(|cx| DeviceTarget::new(state.clone(), cx));
        let antigravity = cx.new(|cx| AntigravityControl::new(state.clone(), target.clone(), cx));
        let agy_observer = cx.observe(&antigravity, |_, _, cx| cx.notify());
        let state_observer = cx.observe(&state, |page: &mut Self, state, cx| {
            page.on_state_changed(&state, cx);
        });
        let mut page = Self {
            state,
            _state_observer: state_observer,
            _target: target,
            antigravity,
            _agy_observer: agy_observer,
            step: SetupStep::Welcome,
            mode: initial_mode,
            sync_sign_in_requested: false,
            initial_runtime_checked: false,
            existing_runtime_detected: false,
            packages: Loadable::Idle,
            runtime_error: None,
            busy: None,
            runtime_status: None,
            load_task: None,
            action_task: None,
            progress_task: None,
            claude_cli_path: None,
            claude_detect_task: None,
            providers: Loadable::Idle,
            providers_task: None,
            oauth: None,
            gateway_form: None,
            models_notice: None,
            folder_listing: Loadable::Idle,
            folder_home: None,
            folder_initial_done: false,
            folder_task: None,
            selected_folder: None,
            create_workspace: true,
            created_space: None,
            finish_busy: false,
            finish_error: None,
            finish_task: None,
            page_focus: cx.focus_handle(),
            focus_pending: true,
            scroll: gpui::ScrollHandle::new(),
            folder_scroll: gpui::ScrollHandle::new(),
        };
        page.load_runtime(cx);
        page.detect_claude_cli(cx);
        page.load_folders(None, cx);
        page
    }

    pub fn step(&self) -> SetupStep {
        self.step
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.page_focus.clone()
    }

    fn set_step(&mut self, step: SetupStep, cx: &mut Context<Self>) {
        if self.step == step {
            return;
        }
        self.step = step;
        self.focus_pending = true;
        self.scroll.set_offset(gpui::Point::default());
        if step == SetupStep::Models
            && self.runtime_installed()
            && matches!(self.providers, Loadable::Idle | Loadable::Error(_))
        {
            self.load_providers(cx);
        }
        if step == SetupStep::Project
            && matches!(self.folder_listing, Loadable::Idle | Loadable::Error(_))
        {
            self.load_folders(None, cx);
        }
        cx.emit(SetupEvent::StepChanged);
        cx.notify();
    }

    pub(super) fn go_back(&mut self, cx: &mut Context<Self>) {
        match self.step {
            SetupStep::Welcome => {}
            SetupStep::Models => {
                self.cancel_inline_oauth(cx);
                self.close_gateway_form(cx);
                self.set_step(SetupStep::Welcome, cx);
            }
            SetupStep::Project => {
                self.finish_error = None;
                self.set_step(SetupStep::Models, cx);
            }
        }
    }

    fn on_state_changed(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        let (ready, has_engine, scope, signed_in) = {
            let s = state.read(cx);
            (
                matches!(s.connection, ConnectionStatus::Ready),
                s.engine().is_some(),
                s.workspace_scope,
                matches!(s.auth.as_ref(), Some(AuthState::SignedIn { .. })),
            )
        };
        if ready && has_engine {
            if matches!(self.packages, Loadable::Idle) {
                self.load_runtime(cx);
            }
            if matches!(self.folder_listing, Loadable::Idle) {
                self.load_folders(None, cx);
            }
        }
        // Once the user finishes signing in and switches to the synced runtime
        // from Step 1, continue cleanly to Step 2.
        if self.sync_sign_in_requested
            && signed_in
            && scope == Some(WorkspaceScope::Synced)
            && self.step == SetupStep::Welcome
        {
            self.sync_sign_in_requested = false;
            self.set_step(SetupStep::Models, cx);
            return;
        }
        cx.notify();
    }

    fn any_input_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        if let Some(form) = &self.gateway_form
            && (form.name.focus_handle(cx).is_focused(window)
                || form.url.focus_handle(cx).is_focused(window)
                || form.key.focus_handle(cx).is_focused(window))
        {
            return true;
        }
        if let Some(oauth) = &self.oauth
            && oauth.callback.focus_handle(cx).is_focused(window)
        {
            return true;
        }
        false
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => {
                if self.gateway_form.is_some() {
                    self.close_gateway_form(cx);
                    cx.stop_propagation();
                } else if self.oauth.is_some() {
                    self.cancel_inline_oauth(cx);
                    cx.stop_propagation();
                } else if !self.finish_busy {
                    cx.stop_propagation();
                    cx.emit(SetupEvent::Continue);
                }
            }
            "enter" => {
                if self.any_input_focused(window, cx) {
                    return;
                }
                cx.stop_propagation();
                match self.step {
                    SetupStep::Welcome => self.advance_from_welcome(cx),
                    SetupStep::Models => self.advance_from_models(cx),
                    SetupStep::Project => self.finish_setup(cx),
                }
            }
            _ => {}
        }
    }
}

impl Render for SetupPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        if std::mem::take(&mut self.focus_pending) && !self.any_input_focused(window, cx) {
            self.page_focus.focus(window, cx);
        }

        let step_body = match self.step {
            SetupStep::Welcome => self.render_step_welcome(&theme, cx),
            SetupStep::Models => self.render_step_models(window, &theme, cx),
            SetupStep::Project => self.render_step_project(&theme, cx),
        };
        let footer = self.render_footer(&theme, cx);

        div()
            .id("setup-page")
            .key_context("SetupPage")
            .track_focus(&self.page_focus)
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .id("setup-page-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        div()
                            .w_full()
                            .min_h_full()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(620.0))
                                    .mx_auto()
                                    .px(px(28.0))
                                    .py(px(24.0))
                                    .child(step_body),
                            ),
                    ),
            )
            .child(footer)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use cypher_proto::FolderEntry;
    use cypher_rpc::methods;
    use gpui::{AppContext, TestAppContext};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    #[derive(Default)]
    pub struct RuntimeFixture {
        pub installs: AtomicUsize,
        pub polls: AtomicUsize,
        pub provider_lists: AtomicUsize,
        pub finish: tokio::sync::Notify,
        pub requests: std::sync::Mutex<Vec<(String, serde_json::Value)>>,
    }

    #[async_trait::async_trait]
    impl cypher_rpc::RpcService for RuntimeFixture {
        async fn handle(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> Result<cypher_rpc::RpcReply, cypher_rpc::RpcError> {
            self.requests.lock().unwrap().push((method.into(), params));
            let value = match method {
                methods::ENGINE_INFO => serde_json::json!({
                    "deviceId": "setup-test", "workspaceScope": "local"
                }),
                methods::ENGINE_READY => serde_json::json!({}),
                methods::LIST_PI_PACKAGES => serde_json::json!({
                    "piInstalled": false, "npmAvailable": false, "packages": []
                }),
                methods::LIST_PI_PROVIDERS => {
                    self.provider_lists.fetch_add(1, Ordering::SeqCst);
                    serde_json::json!({ "providers": [] })
                }
                methods::LIST_FOLDERS => serde_json::json!({
                    "path": "/Users/test",
                    "entries": [
                        { "name": "Developer", "isDir": true, "isRepo": false }
                    ]
                }),
                methods::INSTALL_PI => {
                    let attempt = self.installs.fetch_add(1, Ordering::SeqCst);
                    self.finish.notified().await;
                    if attempt == 0 {
                        return Err(cypher_rpc::RpcError::Failed(
                            "fixture download failed".into(),
                        ));
                    }
                    serde_json::json!({
                        "piInstalled": true, "npmAvailable": true, "packages": []
                    })
                }
                methods::PI_RUNTIME_STATUS => {
                    self.polls.fetch_add(1, Ordering::SeqCst);
                    serde_json::json!({
                        "installed": false, "installing": true,
                        "downloadedBytes": 50, "totalBytes": 100
                    })
                }
                other => return Err(cypher_rpc::RpcError::UnknownMethod(other.into())),
            };
            Ok(cypher_rpc::RpcReply::Value(value))
        }
    }

    pub fn pump_until(cx: &TestAppContext, predicate: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if predicate() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "UI fixture timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // Deliberately NOT a tokio::test: install_runtime runs on GPUI's foreground
    // executor, where Tokio timers panic even if the engine has a runtime.
    #[gpui::test]
    fn installation_progress_works_without_a_foreground_tokio_runtime(cx: &mut TestAppContext) {
        // The loopback RPC server wakes the UI from a real Tokio worker.
        cx.background_executor.allow_parking();
        let data = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let fixture = Arc::new(RuntimeFixture::default());
        let engine_dir = data.path().to_path_buf();
        std::fs::create_dir_all(&engine_dir).unwrap();
        std::fs::write(engine_dir.join("device-id"), "setup-test").unwrap();
        let port = cypher_env::ipc_socket(&engine_dir).unwrap();
        let listener = runtime
            .block_on(cypher_rpc::LocalListener::bind(&port))
            .unwrap();
        runtime.spawn(listener.serve(fixture.clone()));
        let state = cx.update(|cx| {
            gpui_tokio::init(cx);
            cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
            let state = cx.new(|_| AppState::new());
            AppState::bootstrap(
                state.clone(),
                data.path().join("preferences"),
                crate::state::EngineBootConfig {
                    data_dir: data.path().into(),
                    ipc_socket: port.clone(),
                    edge_url: "http://127.0.0.1:1".into(),
                    edge_token: None,
                    org_id: None,
                    workos_client_id: None,
                    default_harness: cypher_proto::HarnessId::Mock,
                },
                cx,
            );
            state
        });
        pump_until(cx, || cx.update(|cx| state.read(cx).engine().is_some()));
        let window = cx.open_window(gpui::size(px(960.0), px(800.0)), |_, cx| {
            SetupPage::new(state, cx)
        });
        let page = window.root(cx).unwrap();
        // Auto-starts background Agent Runtime install on open when !pi_installed.
        pump_until(cx, || fixture.installs.load(Ordering::SeqCst) == 1);
        assert!(tokio::runtime::Handle::try_current().is_err());
        cx.background_executor
            .advance_clock(Duration::from_millis(350));
        pump_until(cx, || {
            cx.update(|cx| page.read(cx).runtime_status.is_some())
        });
        assert!(fixture.polls.load(Ordering::SeqCst) > 0);
        fixture.finish.notify_one();
        pump_until(cx, || cx.update(|cx| page.read(cx).busy.is_none()));
        cx.update(|cx| {
            assert_eq!(
                page.read(cx).runtime_error.as_deref(),
                Some("fixture download failed")
            );
            assert!(page.read(cx).runtime_status.is_none());
            assert!(page.read(cx).progress_task.is_none());
        });
        // Retry through the inline footer Retry button, and reject duplicate starts.
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear();
        });
        let button = visual
            .debug_bounds("setup-runtime-retry")
            .expect("Footer Retry button rendered");
        visual.simulate_click(button.center(), Default::default());
        page.update(cx, |page, cx| page.install_runtime(cx));
        pump_until(cx, || fixture.installs.load(Ordering::SeqCst) == 2);
        cx.background_executor
            .advance_clock(Duration::from_millis(350));
        pump_until(cx, || {
            cx.update(|cx| page.read(cx).runtime_status.is_some())
        });
        fixture.finish.notify_one();
        pump_until(cx, || cx.update(|cx| page.read(cx).busy.is_none()));
        cx.update(|cx| {
            assert!(page.read(cx).runtime_error.is_none());
            assert!(page.read(cx).progress_task.is_none());
            assert!(page.read(cx).runtime_installed());
            assert!(!page.read(cx).existing_runtime_detected);
        });
        // Completing the background install automatically triggers Step 2 provider reload.
        pump_until(cx, || fixture.provider_lists.load(Ordering::SeqCst) >= 1);
        let polls = fixture.polls.load(Ordering::SeqCst);
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(fixture.polls.load(Ordering::SeqCst), polls);
    }

    #[test]
    fn runtime_progress_covers_preparing_download_and_activation() {
        assert_eq!(runtime_progress_label(None), "Preparing…");
        assert_eq!(
            runtime::footer_runtime_progress(None),
            ("Preparing Agent Runtime…".into(), None)
        );
        let mut status = PiRuntimeStatus {
            installed: false,
            version: None,
            installing: true,
            downloaded_bytes: 50,
            total_bytes: Some(100),
            error: None,
        };
        assert_eq!(runtime_progress_label(Some(&status)), "Downloading… 50%");
        assert_eq!(
            runtime::footer_runtime_progress(Some(&status)),
            ("Preparing Agent Runtime… 50%".into(), Some(0.5))
        );
        status.downloaded_bytes = 100;
        assert_eq!(runtime_progress_label(Some(&status)), "Installing…");
        assert_eq!(
            runtime::footer_runtime_progress(Some(&status)),
            ("Activating Agent Runtime…".into(), Some(1.0))
        );
        status.downloaded_bytes = 110;
        assert_eq!(runtime_progress_label(Some(&status)), "Installing…");
        status.total_bytes = Some(0);
        status.downloaded_bytes = 2_000_000;
        assert_eq!(runtime_progress_label(Some(&status)), "Downloading… 2.0 MB");
        assert_eq!(
            runtime::footer_runtime_progress(Some(&status)),
            ("Preparing Agent Runtime… 2.0 MB".into(), None)
        );
    }

    #[test]
    fn first_run_shows_until_dismissed() {
        assert!(setup_should_show(false, false, false));
        assert!(!setup_should_show(true, false, false));
        assert!(!setup_should_show(false, false, true));
        assert!(setup_should_show(true, true, false));
        assert!(!setup_should_show(true, true, true));
    }

    #[test]
    fn step_headers_and_project_helpers_match_contract() {
        assert_eq!(SetupStep::Welcome.header_label(), "Step 1 of 3 · Welcome");
        assert_eq!(SetupStep::Models.header_label(), "Step 2 of 3 · Models");
        assert_eq!(
            SetupStep::Project.header_label(),
            "Step 3 of 3 · First Project"
        );

        assert_eq!(
            step_project::project_step_cta_label(true, true, true),
            "Setting up…"
        );
        assert_eq!(
            step_project::project_step_cta_label(false, false, true),
            "Finish"
        );
        assert_eq!(
            step_project::project_step_cta_label(false, true, false),
            "Open anyway"
        );
        assert_eq!(
            step_project::project_step_cta_label(false, true, true),
            "Start coding"
        );

        let home = FolderListing {
            path: "/Users/alice".into(),
            entries: vec![
                FolderEntry {
                    name: "Documents".into(),
                    is_dir: true,
                    is_repo: false,
                },
                FolderEntry {
                    name: "Projects".into(),
                    is_dir: true,
                    is_repo: false,
                },
                FolderEntry {
                    name: "Developer".into(),
                    is_dir: true,
                    is_repo: false,
                },
            ],
            truncated: false,
        };
        assert_eq!(
            step_project::preferred_dev_subfolder(&home).as_deref(),
            Some("/Users/alice/Developer")
        );
        assert_eq!(
            step_project::display_folder_path(
                "/Users/alice/Developer/cypher",
                Some("/Users/alice")
            ),
            "~/Developer/cypher"
        );
        assert_eq!(step_project::workspace_name_for_folder("  "), "Workspace");
        assert_eq!(step_project::workspace_name_for_folder("cypher"), "cypher");
    }

    #[gpui::test]
    fn existing_runtime_sets_shortcut_banner_and_wizard_keys_navigate_steps(
        cx: &mut TestAppContext,
    ) {
        struct InstalledFixture;

        #[async_trait::async_trait]
        impl cypher_rpc::RpcService for InstalledFixture {
            async fn handle(
                &self,
                method: &str,
                _params: serde_json::Value,
            ) -> Result<cypher_rpc::RpcReply, cypher_rpc::RpcError> {
                let value = match method {
                    methods::ENGINE_INFO => serde_json::json!({
                        "deviceId": "dev-local", "workspaceScope": "local"
                    }),
                    methods::ENGINE_READY => serde_json::json!({}),
                    methods::LIST_PI_PACKAGES => serde_json::json!({
                        "piInstalled": true, "npmAvailable": true, "packages": []
                    }),
                    methods::LIST_PI_PROVIDERS => serde_json::json!({ "providers": [] }),
                    methods::LIST_FOLDERS => serde_json::json!({
                        "path": "/Users/test",
                        "entries": [
                            { "name": "cypher", "isDir": true, "isRepo": true }
                        ]
                    }),
                    other => return Err(cypher_rpc::RpcError::UnknownMethod(other.into())),
                };
                Ok(cypher_rpc::RpcReply::Value(value))
            }
        }

        cx.background_executor.allow_parking();
        let data = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let engine_dir = data.path().to_path_buf();
        std::fs::create_dir_all(&engine_dir).unwrap();
        std::fs::write(engine_dir.join("device-id"), "dev-local").unwrap();
        let port = cypher_env::ipc_socket(&engine_dir).unwrap();
        let listener = runtime
            .block_on(cypher_rpc::LocalListener::bind(&port))
            .unwrap();
        runtime.spawn(listener.serve(Arc::new(InstalledFixture)));

        let state = cx.update(|cx| {
            gpui_tokio::init(cx);
            cx.set_global(Theme::for_appearance(crate::kit::theme::Appearance::Dark));
            let state = cx.new(|_| AppState::new());
            AppState::bootstrap(
                state.clone(),
                data.path().join("preferences"),
                crate::state::EngineBootConfig {
                    data_dir: data.path().into(),
                    ipc_socket: port.clone(),
                    edge_url: "http://127.0.0.1:1".into(),
                    edge_token: None,
                    org_id: None,
                    workos_client_id: None,
                    default_harness: cypher_proto::HarnessId::Mock,
                },
                cx,
            );
            state
        });
        pump_until(cx, || cx.update(|cx| state.read(cx).engine().is_some()));

        let emitted: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(vec![]));
        let emitted_sub = emitted.clone();
        let window = cx.open_window(gpui::size(px(1080.0), px(800.0)), |_, cx| {
            SetupPage::new(state, cx)
        });
        let page = window.root(cx).unwrap();
        cx.update(|cx| {
            cx.subscribe(&page, move |_, event: &SetupEvent, _| {
                let tag = match event {
                    SetupEvent::Continue => "continue",
                    SetupEvent::ConfigureProviders => "providers",
                    SetupEvent::StartSyncSignIn => "sync",
                    SetupEvent::StepChanged => "step",
                    SetupEvent::Finish { .. } => "finish",
                };
                emitted_sub.lock().unwrap().push(tag.into());
            })
            .detach();
        });

        pump_until(cx, || cx.update(|cx| page.read(cx).runtime_installed()));
        cx.update(|cx| {
            assert!(page.read(cx).existing_runtime_detected);
            assert!(page.read(cx).busy.is_none());
            assert_eq!(page.read(cx).step(), SetupStep::Welcome);
        });

        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear();
        });
        // Enter on Step 1 advances to Step 2 and notifies the shell titlebar.
        visual.simulate_keystrokes("enter");
        cx.update(|cx| assert_eq!(page.read(cx).step(), SetupStep::Models));
        assert_eq!(emitted.lock().unwrap().as_slice(), &["step"]);

        // Opening inline gateway form, then Escape collapses the form instead of skipping setup.
        page.update(cx, |page, cx| page.toggle_gateway_form(cx));
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear();
        });
        cx.update(|cx| assert!(page.read(cx).gateway_form.is_some()));
        visual.simulate_keystrokes("escape");
        cx.update(|cx| {
            assert!(page.read(cx).gateway_form.is_none());
            assert_eq!(emitted.lock().unwrap().as_slice(), &["step"]);
        });

        // Enter on Step 2 advances to Step 3.
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear();
        });
        visual.simulate_keystrokes("enter");
        cx.update(|cx| assert_eq!(page.read(cx).step(), SetupStep::Project));
        assert_eq!(emitted.lock().unwrap().as_slice(), &["step", "step"]);

        // Escape with no open form skips setup cleanly.
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear();
        });
        visual.simulate_keystrokes("escape");
        assert_eq!(
            emitted.lock().unwrap().as_slice(),
            &["step", "step", "continue"]
        );
    }
}
