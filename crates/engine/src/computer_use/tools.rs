//! Argument parsing, approval card builders, and formatting for Computer Use v1 tools.

use cypher_desktop_control::{
    AxInspectOptions, DEFAULT_AX_MAX_DEPTH, DEFAULT_AX_MAX_NODES, DEFAULT_JPEG_QUALITY,
    DesktopAction, DesktopError, FocusMode, HotkeySpec, ImageFormat, MAX_AX_REFS,
    MAX_SCREENSHOT_DIMENSION, MouseButton, Rect, ScreenshotRequest, ScreenshotTarget,
};
use cypher_proto::{
    CardDetails, CardLasting, CardSegment, CardTarget, CardText, CardTexts, PermissionCard,
    PermissionPrompt, PermissionPromptKind, UserInputQuestion,
};
use serde::Deserialize;
use serde_json::Value;

/// Primary approval button label for per-session Computer Use app/display approval.
pub const COMPUTER_USE_APPROVE_OPTION: &str = cypher_proto::CU_ALLOW_SESSION_OPTION;
/// Secondary approval button label allowing all non-sensitive apps for the current session.
pub const COMPUTER_USE_APPROVE_ALL_APPS_OPTION: &str = cypher_proto::CU_ALLOW_ALL_OPTION;
/// Legacy v2 label kept recognized (non-system targeted only, never upgraded) for backward compatibility.
pub(crate) const LEGACY_APPROVE_ALL_APPS_OPTION: &str = "All non-sensitive apps (targeted)";
const SYSTEM_WARNING: &str = "Background-first: automatically activates this app and uses system mouse & keyboard when needed (may move the cursor; press Esc anytime to stop). Choose Background only to strictly never activate windows or move the cursor. Allow all non-sensitive apps applies the same background-first access to other non-sensitive apps for this session. 默认后台优先，必要时自动置前并使用系统鼠标键盘（按 Esc 随时中止）。";
/// Denial button label for per-session Computer Use approval.
pub const COMPUTER_USE_DENY_OPTION: &str = cypher_proto::CU_DENY_OPTION;

/// Default max settle window (ms) for adaptive Smart Settle when `SCStream` is active.
pub(crate) const DEFAULT_SMART_SETTLE_MAX_MS: u64 = 1_200;
/// Default fallback settle sleep (ms) when `SCStream` frame signatures are unavailable.
pub(crate) const DEFAULT_FALLBACK_SETTLE_MS: u64 = 200;
/// Cap (ms) on unconditional fallback settle sleep when `SCStream` frame signatures are
/// unavailable, so passing a larger `maxSettleMs` (intended as an adaptive upper bound)
/// never degrades into a multi-second blind sleep.
pub(crate) const DEFAULT_FALLBACK_SETTLE_CAP_MS: u64 = 350;
/// Soft timeout (ms) on `desktop_act`'s parallel post-action AX refresh (measured from after
/// settle). If the screenshot finishes and post-action AX exceeds this budget, the AX fields
/// are gracefully omitted for that step instead of stalling `desktop_act`.
pub(crate) const POST_ACTION_AX_SOFT_TIMEOUT_MS: u64 = 800;
/// Default bounded settle sleep (ms) for occluded/background windows where full-display
/// `SCStream` sees the user's foreground window rather than pixel changes inside the background app.
pub(crate) const DEFAULT_BACKGROUND_SETTLE_MS: u64 = 180;
/// Cap (ms) on background-window settle sleep so callers passing a large `maxSettleMs`
/// never stall staring at a static foreground occluder.
pub(crate) const DEFAULT_BACKGROUND_SETTLE_CAP_MS: u64 = 300;
/// Maximum allowed settle bound (ms) before a post-action screenshot (`settleMs` / `maxSettleMs`).
pub(crate) const MAX_POST_ACTION_SETTLE_MS: u64 = 5_000;
/// Minimum initial wait (ms) before Smart Settle polls for UI frame changes.
pub(crate) const SMART_SETTLE_INITIAL_WAIT_MS: u64 = 100;
/// Poll interval (ms) during Smart Settle frame-diff observation.
pub(crate) const SMART_SETTLE_POLL_INTERVAL_MS: u64 = 50;
/// Required consecutive visual stability window (ms) after detecting a UI change.
pub(crate) const SMART_SETTLE_STABLE_WINDOW_MS: u64 = 160;
/// Default bounded wait (ms) after `open_app` for the launched app's window to appear.
pub(crate) const DEFAULT_OPEN_APP_WINDOW_WAIT_MS: u64 = 3_000;
/// Poll interval (ms) while waiting for an opened app's visible window.
pub(crate) const OPEN_APP_POLL_INTERVAL_MS: u64 = 100;
/// Default JPEG quality for automatic post-action screenshots in `desktop_act`.
pub(crate) const POST_ACTION_JPEG_QUALITY: f32 = 0.75;
/// Default maximum desktop tool steps for a delegated `desktop_run` sub-run.
pub(crate) const DEFAULT_DESKTOP_RUN_MAX_STEPS: u32 = 25;
/// Upper bound on `desktop_run` `maxSteps`.
pub(crate) const MAX_DESKTOP_RUN_MAX_STEPS: u32 = 40;

/// Parsed arguments for Mode B's delegated `desktop_run` tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DesktopRunArgs {
    pub goal: String,
    pub app: Option<String>,
    pub browser_url: Option<String>,
    pub background_only: bool,
    pub max_steps: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawDesktopRunArgs {
    #[serde(default)]
    goal: Option<String>,
    #[serde(default, alias = "app_name", alias = "appName")]
    app: Option<String>,
    browser_url: Option<String>,
    #[serde(default)]
    background_only: bool,
    #[serde(default, alias = "max_steps")]
    max_steps: Option<u32>,
}

pub(crate) fn parse_run_args(args: Value) -> Result<DesktopRunArgs, DesktopError> {
    let raw: RawDesktopRunArgs =
        serde_json::from_value(args).map_err(|_| DesktopError::InvalidArgument {
            detail: "invalid desktop_run arguments".into(),
        })?;
    let goal = raw
        .goal
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| DesktopError::InvalidArgument {
            detail: "desktop_run requires a non-empty 'goal' string".into(),
        })?;
    let app = raw
        .app
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(url) = &raw.browser_url {
        if app.is_some() || raw.background_only {
            return Err(DesktopError::InvalidArgument {
                detail: "Choose browserUrl or a native app, never both".into(),
            });
        }
        browser_url(url)?;
    }
    let max_steps = match raw.max_steps {
        None => DEFAULT_DESKTOP_RUN_MAX_STEPS,
        Some(0) => {
            return Err(DesktopError::InvalidArgument {
                detail: "desktop_run 'maxSteps' must be at least 1".into(),
            });
        }
        Some(n) if n > MAX_DESKTOP_RUN_MAX_STEPS => {
            return Err(DesktopError::InvalidArgument {
                detail: format!(
                    "desktop_run 'maxSteps' must be at most {MAX_DESKTOP_RUN_MAX_STEPS}"
                ),
            });
        }
        Some(n) => n,
    };
    Ok(DesktopRunArgs {
        goal,
        app,
        browser_url: raw.browser_url,
        background_only: raw.background_only,
        max_steps,
    })
}

/// Keep the entire canonical target legible on the permission card. No
/// credentials, fragments, ambiguous escaping, bearer queries or IP literals.
pub(super) fn browser_url(raw: &str) -> Result<reqwest::Url, DesktopError> {
    let invalid = || DesktopError::InvalidArgument {
        detail: concat!(
            "Isolated Chrome requires a public, non-sensitive canonical ",
            "https://host/path (no credentials, query, port, fragment or escapes)."
        )
        .into(),
    };
    if !raw.starts_with("https://") || raw.len() > 200 {
        return Err(invalid());
    }
    let url = reqwest::Url::parse(raw).map_err(|_| invalid())?;
    let host = url.domain().ok_or_else(invalid)?;
    let lower = raw.to_ascii_lowercase();
    if url.scheme() != "https"
        || url.port().is_some()
        || url.as_str() != raw
        || !host.contains('.')
        || host
            .split('.')
            .any(|s| s.is_empty() || s.starts_with("xn--"))
        || !raw
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b":/._-".contains(&c))
        || raw[8..].contains(':')
        || (host.ends_with(".test") && !(cfg!(test) && host == "fixture.cu22.test"))
        || [
            "local",
            "localhost",
            "internal",
            "lan",
            "home",
            "arpa",
            "onion",
            "invalid",
            "example",
        ]
        .contains(&host.rsplit('.').next().unwrap_or_default())
        || [
            "login",
            "signin",
            "sign-in",
            "password",
            "auth",
            "account",
            "credential",
            "checkout",
            "payment",
            "bank",
            "wallet",
            "secret",
            "token",
            "keychain",
        ]
        .iter()
        .any(|s| lower.contains(s))
    {
        return Err(invalid());
    }
    Ok(url)
}

#[cfg(target_os = "macos")]
pub(super) const BROWSER_ALLOW: &str = "Allow this isolated page";

#[cfg(target_os = "macos")]
pub(super) fn browser_question(url: &str, call_id: Option<String>) -> UserInputQuestion {
    let scope = "New headless Chrome, no existing login. Fetch this single public document once. Its scripts can run locally. Share screenshots and accessibility labels with the model and allow page input until close, Esc, Stop or end of turn. Never approve private data, credentials or sensitive pages.";
    let mut question = app_approval_question(
        format!("computer-use-page-{}", uuid::Uuid::new_v4()),
        0,
        "Isolated Chrome",
        None,
        scope,
        "desktop_windows",
        call_id,
    );
    question.question = format!("Allow isolated Chrome for {url}?\n{scope}");
    question.options = vec![BROWSER_ALLOW.into(), COMPUTER_USE_DENY_OPTION.into()];
    let card = question.permission.as_mut().unwrap().card.as_mut().unwrap();
    card.text.en.title = vec![plain("Allow isolated Chrome for "), code(url), plain("?")];
    card.text.en.why = vec![plain(scope)];
    card.text.en.relation = vec![vec![label("Only page: "), code(url)]];
    card.text.en.more.clear();
    card.details.body = vec![code(url), plain(scope)];
    card.targets = vec![CardTarget {
        kind: "url".into(),
        value: url.into(),
        mark: None,
    }];
    card.lasting = None;
    question
}

/// Outcome of the post-action settle phase before capturing a screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettleMode {
    SmartSettled,
    SmartTimeout,
    BackgroundDelay,
    FallbackSleep,
    Skipped,
}

impl SettleMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SmartSettled => "smart_settled",
            Self::SmartTimeout => "smart_timeout",
            Self::BackgroundDelay => "background_delay",
            Self::FallbackSleep => "fallback_sleep",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WindowsAction {
    List,
    Focus {
        window_id: u32,
        observe: Option<bool>,
    },
    OpenApp {
        app_name: Option<String>,
        bundle_id: Option<String>,
        activate: bool,
        prohibit_activation: bool,
        wait_ms: u64,
        observe: Option<bool>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawWindowsArgs {
    #[serde(default)]
    action: Option<String>,
    #[serde(default, alias = "window_id")]
    window_id: Option<u32>,
    #[serde(default, alias = "app_name", alias = "app", alias = "name")]
    app_name: Option<String>,
    #[serde(default, alias = "bundle_id")]
    bundle_id: Option<String>,
    #[serde(default)]
    activate: Option<bool>,
    #[serde(default, alias = "focus_mode")]
    focus_mode: Option<String>,
    #[serde(default, alias = "wait_ms", alias = "timeoutMs", alias = "timeout_ms")]
    wait_ms: Option<u64>,
    #[serde(default)]
    observe: Option<bool>,
}

fn parse_focus_mode(raw: Option<&str>) -> Result<Option<FocusMode>, DesktopError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match s.to_ascii_lowercase().as_str() {
        "background" | "bg" => Ok(Some(FocusMode::Background)),
        "foreground" | "fg" => Ok(Some(FocusMode::Foreground)),
        _ => Err(DesktopError::InvalidArgument {
            detail: "unsupported focusMode (expected 'background' or 'foreground')".into(),
        }),
    }
}

pub(crate) fn parse_windows_args(args: Value) -> Result<WindowsAction, DesktopError> {
    let raw: RawWindowsArgs =
        serde_json::from_value(args).map_err(|_| DesktopError::InvalidArgument {
            detail: "invalid desktop_windows arguments".into(),
        })?;
    let parsed_focus_mode = parse_focus_mode(raw.focus_mode.as_deref())?;
    let action = raw
        .action
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("list");
    match action.to_ascii_lowercase().as_str() {
        "list" => Ok(WindowsAction::List),
        "focus" => {
            if raw.activate == Some(false) || parsed_focus_mode == Some(FocusMode::Background) {
                return Err(DesktopError::InvalidArgument {
                    detail: "Focus conflicts with background-only operation".into(),
                });
            }
            let window_id = raw.window_id.ok_or_else(|| DesktopError::InvalidArgument {
                detail: "desktop_windows action='focus' requires windowId".into(),
            })?;
            Ok(WindowsAction::Focus {
                window_id,
                observe: raw.observe,
            })
        }
        "open_app" | "open" => {
            let app_name = raw
                .app_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let bundle_id = raw
                .bundle_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if app_name.is_none() && bundle_id.is_none() {
                return Err(DesktopError::InvalidArgument {
                    detail: "desktop_windows action='open_app' requires appName and/or bundleId"
                        .into(),
                });
            }
            let activate = raw
                .activate
                .unwrap_or_else(|| parsed_focus_mode == Some(FocusMode::Foreground));
            if activate && parsed_focus_mode == Some(FocusMode::Background) {
                return Err(DesktopError::InvalidArgument {
                    detail: "Conflicting activation constraints".into(),
                });
            }
            let wait_ms = raw
                .wait_ms
                .unwrap_or(DEFAULT_OPEN_APP_WINDOW_WAIT_MS)
                .min(MAX_POST_ACTION_SETTLE_MS);
            Ok(WindowsAction::OpenApp {
                app_name,
                bundle_id,
                activate,
                prohibit_activation: raw.activate == Some(false)
                    || parsed_focus_mode == Some(FocusMode::Background),
                wait_ms,
                observe: raw.observe,
            })
        }
        _ => Err(DesktopError::InvalidArgument {
            detail: "unsupported desktop_windows action (expected 'list', 'focus', or 'open_app')"
                .into(),
        }),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct InspectUiArgs {
    pub window_id: Option<u32>,
    pub options: AxInspectOptions,
    pub verbose: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawInspectUiArgs {
    #[serde(default, alias = "window_id")]
    window_id: Option<u32>,
    #[serde(default, alias = "max_depth")]
    max_depth: Option<usize>,
    #[serde(default, alias = "max_nodes")]
    max_nodes: Option<usize>,
    #[serde(default, alias = "max_refs")]
    max_refs: Option<usize>,
    #[serde(default, alias = "include_non_interactive")]
    include_non_interactive: Option<bool>,
    #[serde(default)]
    verbose: bool,
}

pub(crate) fn parse_inspect_ui_args(args: Value) -> Result<InspectUiArgs, DesktopError> {
    let raw: RawInspectUiArgs =
        serde_json::from_value(args).map_err(|_| DesktopError::InvalidArgument {
            detail: "invalid desktop_inspect_ui arguments".into(),
        })?;
    let options = AxInspectOptions {
        max_depth: raw.max_depth.unwrap_or(DEFAULT_AX_MAX_DEPTH),
        max_nodes: raw.max_nodes.unwrap_or(DEFAULT_AX_MAX_NODES),
        max_refs: raw.max_refs.unwrap_or(MAX_AX_REFS),
        include_non_interactive: raw.include_non_interactive.unwrap_or(true),
    }
    .clamped();
    Ok(InspectUiArgs {
        window_id: raw.window_id,
        options,
        verbose: raw.verbose,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawScreenshotArgs {
    #[serde(default, alias = "window_id")]
    window_id: Option<u32>,
    #[serde(default, alias = "display_id")]
    display_id: Option<u32>,
    #[serde(default)]
    region: Option<Rect>,
    #[serde(default, alias = "max_dimension")]
    max_dimension: Option<u32>,
    #[serde(default)]
    format: Option<RawImageFormat>,
    #[serde(default, alias = "jpeg_quality")]
    jpeg_quality: Option<f32>,
    #[serde(default, alias = "include_cursor")]
    include_cursor: bool,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawImageFormat {
    String(String),
    Tagged(ImageFormat),
}

pub(crate) fn parse_screenshot_args(args: Value) -> Result<ScreenshotRequest, DesktopError> {
    let raw: RawScreenshotArgs =
        serde_json::from_value(args).map_err(|_| DesktopError::InvalidArgument {
            detail: "invalid desktop_screenshot arguments".into(),
        })?;
    if raw.window_id.is_some() && raw.display_id.is_some() {
        return Err(DesktopError::InvalidArgument {
            detail: "desktop_screenshot accepts either windowId or displayId, not both".into(),
        });
    }
    let target = match raw.window_id {
        Some(window_id) => ScreenshotTarget::Window { window_id },
        None => ScreenshotTarget::Display {
            display_id: raw.display_id,
        },
    };
    let default_format = || {
        if raw.region.is_some() {
            // Preserve crisp lossless PNG by default for zoomed sub-region captures.
            ImageFormat::Png
        } else {
            ImageFormat::Jpeg {
                quality: raw.jpeg_quality.unwrap_or(DEFAULT_JPEG_QUALITY),
            }
        }
    };
    let format = match raw.format {
        None => default_format(),
        Some(RawImageFormat::Tagged(fmt)) => fmt,
        Some(RawImageFormat::String(name)) => match name.trim().to_ascii_lowercase().as_str() {
            "" => default_format(),
            "png" => ImageFormat::Png,
            "jpg" | "jpeg" => ImageFormat::Jpeg {
                quality: raw.jpeg_quality.unwrap_or(DEFAULT_JPEG_QUALITY),
            },
            _ => {
                return Err(DesktopError::InvalidArgument {
                    detail: "unsupported screenshot format (expected 'png' or 'jpeg')".into(),
                });
            }
        },
    };
    let request = ScreenshotRequest {
        target,
        region: raw.region,
        max_dimension: raw.max_dimension.unwrap_or(MAX_SCREENSHOT_DIMENSION),
        format,
        include_cursor: raw.include_cursor,
        include_child_windows: true,
    };
    request.validate()?;
    Ok(request)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CoordinateSpaceMode {
    /// Omitted by caller: use `"image"` when `last_screenshot` is active in the session,
    /// falling back to `"screen"` before any screenshot has been taken.
    #[default]
    Auto,
    Screen,
    Image,
}

#[derive(Debug, Clone)]
pub(crate) struct ActArgs {
    pub actions: Vec<DesktopAction>,
    pub coordinate_space: CoordinateSpaceMode,
    pub focus_mode: FocusMode,
    pub automatic: bool,
    pub expected_generation: Option<u64>,
    pub screenshot_after: Option<bool>,
    pub inspect_after: Option<bool>,
    /// Explicit settle cap in ms (`None` = use Smart Settle 1200ms max or 200ms fallback;
    /// `Some(0)` = skip settle immediately; `Some(ms)` = bounded up to 5000ms).
    pub settle_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawActArgs {
    #[serde(default)]
    actions: Option<Vec<RawDesktopAction>>,
    #[serde(default)]
    action: Option<RawDesktopAction>,
    #[serde(default, alias = "coordinate_space")]
    coordinate_space: Option<String>,
    #[serde(default, alias = "focus_mode")]
    focus_mode: Option<String>,
    #[serde(default, alias = "expected_generation")]
    expected_generation: Option<u64>,
    #[serde(default, alias = "screenshot_after")]
    screenshot_after: Option<bool>,
    #[serde(default, alias = "inspect_after")]
    inspect_after: Option<bool>,
    #[serde(default, alias = "settle_ms")]
    settle_ms: Option<u64>,
    #[serde(default, alias = "max_settle_ms")]
    max_settle_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawHotkeySpec {
    String(String),
    List(Vec<String>),
    Struct(HotkeySpec),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum RawDesktopAction {
    AxPress {
        #[serde(alias = "refId", alias = "ref")]
        ref_id: String,
    },
    AxSetValue {
        #[serde(alias = "refId", alias = "ref")]
        ref_id: String,
        value: String,
    },
    AxMenu {
        #[serde(alias = "menuPath", alias = "menu_path", alias = "menu")]
        path: Vec<String>,
    },
    Click {
        x: f64,
        y: f64,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "default_clicks")]
        clicks: u32,
    },
    DoubleClick {
        x: f64,
        y: f64,
        #[serde(default)]
        button: MouseButton,
    },
    RightClick {
        x: f64,
        y: f64,
    },
    MoveMouse {
        x: f64,
        y: f64,
    },
    Drag {
        #[serde(alias = "fromX")]
        from_x: f64,
        #[serde(alias = "fromY")]
        from_y: f64,
        #[serde(alias = "toX")]
        to_x: f64,
        #[serde(alias = "toY")]
        to_y: f64,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "default_drag_ms", alias = "durationMs", alias = "ms")]
        duration_ms: u64,
    },
    Scroll {
        x: f64,
        y: f64,
        #[serde(default, alias = "deltaX")]
        delta_x: i32,
        #[serde(default, alias = "deltaY")]
        delta_y: i32,
    },
    #[serde(alias = "type")]
    TypeText {
        #[serde(alias = "value")]
        text: String,
        #[serde(default)]
        paste: Option<bool>,
    },
    Hotkey {
        #[serde(alias = "hotkey", alias = "key", alias = "keys")]
        spec: RawHotkeySpec,
        #[serde(default)]
        modifiers: Option<Vec<String>>,
    },
    Wait {
        #[serde(alias = "durationMs", alias = "ms")]
        duration_ms: u64,
    },
}

const fn default_clicks() -> u32 {
    1
}

const fn default_drag_ms() -> u64 {
    250
}

fn parse_hotkey_spec(
    raw: RawHotkeySpec,
    extra_modifiers: Option<Vec<String>>,
) -> Result<HotkeySpec, DesktopError> {
    let mods_prefix: Vec<String> = extra_modifiers
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .collect();

    let joined = match raw {
        RawHotkeySpec::String(s) => {
            let trimmed = s.trim();
            if mods_prefix.is_empty() {
                return HotkeySpec::parse(trimmed);
            }
            if trimmed.is_empty() {
                return Err(DesktopError::InvalidArgument {
                    detail: "hotkey spec must not be empty".into(),
                });
            }
            let mut parts = mods_prefix;
            parts.push(trimmed.to_string());
            parts.join("+")
        }
        RawHotkeySpec::List(items) => {
            let mut parts = mods_prefix;
            for item in items {
                let trimmed = item.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed.to_string());
                }
            }
            if parts.is_empty() {
                return Err(DesktopError::InvalidArgument {
                    detail: "hotkey keys array must not be empty".into(),
                });
            }
            parts.join("+")
        }
        RawHotkeySpec::Struct(spec) => {
            spec.validate()?;
            if mods_prefix.is_empty() {
                return Ok(spec);
            }
            let mut parts = mods_prefix;
            parts.push(spec.canonical_string());
            parts.join("+")
        }
    };
    HotkeySpec::parse(&joined)
}

impl RawDesktopAction {
    fn into_action(self) -> Result<DesktopAction, DesktopError> {
        Ok(match self {
            Self::AxPress { ref_id } => DesktopAction::AxPress { ref_id },
            Self::AxSetValue { ref_id, value } => DesktopAction::AxSetValue { ref_id, value },
            Self::AxMenu { path } => DesktopAction::AxMenu {
                path: path.into_iter().map(|s| s.trim().to_string()).collect(),
            },
            Self::Click {
                x,
                y,
                button,
                clicks,
            } => DesktopAction::Click {
                x,
                y,
                button,
                clicks,
            },
            Self::DoubleClick { x, y, button } => DesktopAction::Click {
                x,
                y,
                button,
                clicks: 2,
            },
            Self::RightClick { x, y } => DesktopAction::Click {
                x,
                y,
                button: MouseButton::Right,
                clicks: 1,
            },
            Self::MoveMouse { x, y } => DesktopAction::MoveMouse { x, y },
            Self::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                button,
                duration_ms,
            } => DesktopAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                button,
                duration_ms,
            },
            Self::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => DesktopAction::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            },
            Self::TypeText { text, paste } => DesktopAction::TypeText { text, paste },
            Self::Hotkey { spec, modifiers } => DesktopAction::Hotkey {
                spec: parse_hotkey_spec(spec, modifiers).map_err(|_| {
                    DesktopError::InvalidArgument {
                        detail: "Invalid hotkey. No key sent; use a supported chord or stop."
                            .into(),
                    }
                })?,
            },
            Self::Wait { duration_ms } => DesktopAction::Wait { duration_ms },
        })
    }
}

/// True when a batch contains at least one pointer, keyboard, or AX action (not purely `wait`).
pub(crate) fn batch_has_mutating_action(actions: &[DesktopAction]) -> bool {
    actions
        .iter()
        .any(|action| !matches!(action, DesktopAction::Wait { .. }))
}

pub(crate) fn parse_act_args(args: Value) -> Result<ActArgs, DesktopError> {
    let raw: RawActArgs =
        serde_json::from_value(args).map_err(|_| DesktopError::InvalidArgument {
            detail: "Invalid desktop_act fields. Use only fields for that action; modifiers are supported for hotkey only. No input sent.".into(),
        })?;
    let raw_actions = match (raw.actions, raw.action) {
        (Some(list), None) => list,
        (None, Some(single)) => vec![single],
        (Some(_), Some(_)) => {
            return Err(DesktopError::InvalidArgument {
                detail: "desktop_act accepts either 'actions' or 'action', not both".into(),
            });
        }
        (None, None) => {
            return Err(DesktopError::InvalidArgument {
                detail: "desktop_act requires 'actions' (1..=8 actions) or 'action'".into(),
            });
        }
    };
    let mut actions = Vec::with_capacity(raw_actions.len());
    for raw_action in raw_actions {
        actions.push(raw_action.into_action()?);
    }
    let coordinate_space = match raw
        .coordinate_space
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None => CoordinateSpaceMode::Auto,
        Some("screen") | Some("logical") => CoordinateSpaceMode::Screen,
        Some("image") | Some("screenshot") => CoordinateSpaceMode::Image,
        _ => {
            return Err(DesktopError::InvalidArgument {
                detail: "unsupported coordinateSpace (expected 'screen' or 'image')".into(),
            });
        }
    };
    let focus_mode = parse_focus_mode(raw.focus_mode.as_deref())?.unwrap_or_default();
    let settle_ms = raw
        .max_settle_ms
        .or(raw.settle_ms)
        .map(|ms| ms.min(MAX_POST_ACTION_SETTLE_MS));
    Ok(ActArgs {
        actions,
        coordinate_space,
        focus_mode,
        automatic: raw.focus_mode.is_none(),
        expected_generation: raw.expected_generation,
        screenshot_after: raw.screenshot_after,
        inspect_after: raw.inspect_after,
        settle_ms,
    })
}

fn plain(text: impl Into<String>) -> CardSegment {
    CardSegment {
        text: text.into(),
        code: false,
        label: false,
        mark: None,
    }
}

fn code(text: impl Into<String>) -> CardSegment {
    CardSegment {
        text: text.into(),
        code: true,
        label: false,
        mark: None,
    }
}

fn label(text: impl Into<String>) -> CardSegment {
    CardSegment {
        text: text.into(),
        code: false,
        label: true,
        mark: None,
    }
}

/// Build the structured `UserInputQuestion` + `PermissionCard` asking the owner
/// to approve Computer Use access to one target application for this session.
pub(crate) fn app_approval_question(
    question_id: String,
    pid: u32,
    app_name: &str,
    bundle_id: Option<&str>,
    capability: &str,
    tool_name: &str,
    tool_call_id: Option<String>,
) -> UserInputQuestion {
    let target_display = match bundle_id {
        Some(bid) => format!("{app_name} ({bid})"),
        None => app_name.to_string(),
    };
    let target_value = bundle_id.unwrap_or(app_name).to_string();

    let mut title = vec![plain(format!("Allow Computer Use access to {app_name}"))];
    if let Some(bid) = bundle_id {
        title.push(plain(" ("));
        title.push(code(bid));
        title.push(plain(")"));
    }

    let mut relation = vec![vec![label("Application: "), plain(app_name)]];
    if let Some(bid) = bundle_id {
        relation.push(vec![label("Bundle ID: "), code(bid)]);
    }
    relation.push(vec![label("Capability: "), plain(capability)]);
    relation.push(vec![label("Tool: "), code(tool_name)]);

    let card = PermissionCard {
        version: 1,
        lang: "en".into(),
        category: "desktop-control".into(),
        floor: None,
        review: None,
        review_cause: None,
        concern: None,
        text: CardTexts {
            en: CardText {
                risk: "Computer Use".into(),
                title,
                why: vec![plain(SYSTEM_WARNING)],
                relation,
                fold: vec![plain("Details")],
                heading: Some("Permission request".into()),
                body_label: Some("Scope".into()),
                more: vec![vec![
                    label("Duration: "),
                    plain(
                        "This session only (not saved after restart). Press Esc at any time to abort.",
                    ),
                ]],
            },
            zh: None,
        },
        targets: vec![CardTarget {
            kind: "app".into(),
            value: target_value.clone(),
            mark: (pid != 0).then(|| format!("pid:{pid}")),
        }],
        details: CardDetails {
            body: vec![plain(format!(
                "{capability} on {target_display} via {tool_name}"
            ))],
            change: None,
        },
        purpose: Some(capability.to_string()),
        owner: None,
        judge_note: None,
        lasting: None,
    };

    UserInputQuestion {
        id: question_id,
        header: "Computer Use".into(),
        question: format!(
            "Allow this session to access {target_display}? {SYSTEM_WARNING}\n\nContext:\nTool: {tool_name}\nNote: Capability: {capability}."
        ),
        options: vec![
            COMPUTER_USE_APPROVE_OPTION.into(),
            cypher_proto::CU_BACKGROUND_OPTION.into(),
            COMPUTER_USE_APPROVE_ALL_APPS_OPTION.into(),
            COMPUTER_USE_DENY_OPTION.into(),
        ],
        multi_select: false,
        permission: Some(PermissionPrompt {
            kind: PermissionPromptKind::Tool,
            tool_call_id,
            card: Some(card),
        }),
        asked_by: None,
    }
}

/// Build the structured `UserInputQuestion` + `PermissionCard` asking the owner
/// to approve display-wide screenshots for this session.
pub(crate) fn display_capture_approval_question(
    question_id: String,
    display_id: Option<u32>,
    tool_call_id: Option<String>,
) -> UserInputQuestion {
    let scope_label = match display_id {
        Some(id) => format!("display #{id}"),
        None => "main display".to_string(),
    };
    let card = PermissionCard {
        version: 1,
        lang: "en".into(),
        category: "desktop-control".into(),
        floor: None,
        review: None,
        review_cause: None,
        concern: None,
        text: CardTexts {
            en: CardText {
                risk: "Computer Use".into(),
                title: vec![plain(format!(
                    "Allow display screenshot capture ({scope_label})"
                ))],
                why: vec![
                    label("Approval required: "),
                    plain(
                        "Display-wide screenshots capture visible windows (excluding Cypher and blocked sensitive apps) and require explicit approval once per session.",
                    ),
                ],
                relation: vec![
                    vec![label("Target: "), plain(&scope_label)],
                    vec![label("Tool: "), code("desktop_screenshot")],
                    vec![
                        label("Storage: "),
                        plain("Local scratch folder only (never synced to ChatRoom or cloud)"),
                    ],
                ],
                fold: vec![plain("Details")],
                heading: Some("Permission request".into()),
                body_label: Some("Scope".into()),
                more: vec![vec![
                    label("Duration: "),
                    plain("This session only (not saved after restart)."),
                ]],
            },
            zh: None,
        },
        targets: vec![CardTarget {
            kind: "display".into(),
            value: scope_label.clone(),
            mark: None,
        }],
        details: CardDetails {
            body: vec![plain(format!(
                "Capture {scope_label} via desktop_screenshot"
            ))],
            change: None,
        },
        purpose: Some(format!("Capture {scope_label} screenshot")),
        owner: None,
        judge_note: None,
        lasting: Some(CardLasting {
            option: COMPUTER_USE_APPROVE_OPTION.into(),
            scope: "session".into(),
            patterns: vec!["display".into()],
        }),
    };

    UserInputQuestion {
        id: question_id,
        header: "Computer Use".into(),
        question: format!(
            "Allow this session to capture {scope_label}?\n\nContext:\nTool: desktop_screenshot\nNote: Cypher windows and blocked sensitive apps are excluded. Screenshots stay in a local scratch folder only."
        ),
        options: vec![
            COMPUTER_USE_APPROVE_OPTION.into(),
            COMPUTER_USE_DENY_OPTION.into(),
        ],
        multi_select: false,
        permission: Some(PermissionPrompt {
            kind: PermissionPromptKind::Tool,
            tool_call_id,
            card: Some(card),
        }),
        asked_by: None,
    }
}

#[cfg(test)]
mod run_args_tests {
    use super::*;

    #[test]
    fn parse_run_args_defaults_and_bounds() {
        let parsed = parse_run_args(serde_json::json!({
            "goal": "  Open Safari and check title  "
        }))
        .expect("valid minimal args");
        assert_eq!(parsed.goal, "Open Safari and check title");
        assert_eq!(parsed.app, None);
        assert_eq!(parsed.max_steps, DEFAULT_DESKTOP_RUN_MAX_STEPS);
        assert_eq!(parsed.max_steps, 25);
        let url = "https://demo.org/draw";
        assert_eq!(
            parse_run_args(serde_json::json!({"goal":"draw","browserUrl":url}))
                .unwrap()
                .browser_url
                .as_deref(),
            Some(url)
        );
        for invalid in [
            serde_json::json!({"goal":"draw","browserUrl":url,"app":"Chrome"}),
            serde_json::json!({"goal":"draw","browserUrl":"file:///x"}),
            serde_json::json!({"goal":"draw","browserUrl":url,"args":["--incognito"]}),
        ] {
            assert!(parse_run_args(invalid).is_err());
        }

        let full = parse_run_args(serde_json::json!({
            "goal": "Create a note",
            "app": "Notes",
            "maxSteps": 40
        }))
        .expect("valid full args");
        assert_eq!(full.app.as_deref(), Some("Notes"));
        assert_eq!(full.max_steps, 40);

        assert!(parse_run_args(serde_json::json!({ "goal": "   " })).is_err());
        assert!(parse_run_args(serde_json::json!({ "goal": "x", "maxSteps": 0 })).is_err());
        assert!(parse_run_args(serde_json::json!({ "goal": "x", "maxSteps": 41 })).is_err());
    }
}
