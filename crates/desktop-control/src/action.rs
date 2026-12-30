//! Desktop actions, hotkey parsing, UTF-16 Unicode chunking, and cancellable batch execution.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::backend::DesktopBackend;
use crate::error::{DesktopError, DesktopResult};
use crate::policy::AccessPolicy;
use crate::types::{DeliveryRoute, HitTestResult};

/// Maximum duration allowed for a single `Wait` or `Drag` action (5 seconds).
pub const MAX_WAIT_MS: u64 = 5_000;
/// Maximum number of actions permitted in a single `desktop_act` batch.
pub const MAX_BATCH_ACTIONS: usize = 8;
/// Maximum UTF-16 code units sent per `CGEventKeyboardSetUnicodeString` call (macOS limit = 20).
pub const UNICODE_CHUNK_UTF16_UNITS: usize = 20;
/// Maximum menu path depth accepted by `ax_menu`.
pub const MAX_AX_MENU_DEPTH: usize = 8;
/// Magic `kCGEventSourceUserData` tag stamped on every synthetic `CGEvent` so the
/// physical `Esc` `CGEventTap` ignores agent-synthesized keystrokes (`"CYPHERCU"` in ASCII).
pub const SYNTHETIC_EVENT_TAG: i64 = 0x4359_5048_4552_4355;

/// Mouse buttons supported by pointer actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

/// Keyboard modifier keys supported by [`HotkeySpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyModifier {
    Command,
    Control,
    Option,
    Shift,
    Fn,
}

impl KeyModifier {
    /// Canonical lowercase modifier name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Command => "cmd",
            Self::Control => "ctrl",
            Self::Option => "opt",
            Self::Shift => "shift",
            Self::Fn => "fn",
        }
    }

    /// Corresponding macOS `CGEventFlags` bitmask.
    pub const fn cg_event_flag(self) -> u64 {
        match self {
            Self::Shift => 0x0002_0000,   // kCGEventFlagMaskShift
            Self::Control => 0x0004_0000, // kCGEventFlagMaskControl
            Self::Option => 0x0008_0000,  // kCGEventFlagMaskAlternate
            Self::Command => 0x0010_0000, // kCGEventFlagMaskCommand
            Self::Fn => 0x0080_0000,      // kCGEventFlagMaskSecondaryFn
        }
    }

    fn parse(token: &str) -> Option<Self> {
        match token.to_ascii_lowercase().as_str() {
            "cmd" | "command" | "meta" | "super" | "⌘" => Some(Self::Command),
            "ctrl" | "control" | "ctl" | "⌃" => Some(Self::Control),
            "opt" | "option" | "alt" | "⌥" => Some(Self::Option),
            "shift" | "⇧" => Some(Self::Shift),
            "fn" | "function" => Some(Self::Fn),
            _ => None,
        }
    }
}

/// Parsed, normalized keyboard shortcut (`modifiers + key`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HotkeySpec {
    pub key: String,
    #[serde(default)]
    pub modifiers: Vec<KeyModifier>,
}

impl HotkeySpec {
    /// Parse a human-readable hotkey string such as `"cmd+shift+p"`, `"ctrl+c"`, `"esc"`, or `"cmd++"`.
    pub fn parse(input: &str) -> DesktopResult<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(DesktopError::InvalidArgument {
                detail: "hotkey spec must not be empty".to_string(),
            });
        }

        // Split on `+` while preserving a literal `+` key (e.g. `"+"` or `"cmd++"`).
        let tokens = split_hotkey_tokens(trimmed)?;
        let mut modifiers = Vec::new();
        let mut key: Option<String> = None;

        for token in tokens {
            if let Some(modifier) = KeyModifier::parse(&token) {
                if !modifiers.contains(&modifier) {
                    modifiers.push(modifier);
                }
                continue;
            }
            if key.is_some() {
                return Err(DesktopError::InvalidArgument {
                    detail: "hotkey contains multiple non-modifier keys".into(),
                });
            }
            let canonical =
                normalize_key_name(&token).ok_or_else(|| DesktopError::InvalidArgument {
                    detail: "unknown hotkey key".into(),
                })?;
            key = Some(canonical.to_string());
        }

        let Some(key) = key else {
            return Err(DesktopError::InvalidArgument {
                detail: "hotkey must specify a non-modifier key".into(),
            });
        };

        modifiers.sort();
        Ok(Self { key, modifiers })
    }

    /// Construct directly from a key name and modifiers (validated on creation).
    pub fn new(
        key: impl AsRef<str>,
        modifiers: impl IntoIterator<Item = KeyModifier>,
    ) -> DesktopResult<Self> {
        let canonical = normalize_key_name(key.as_ref().trim()).ok_or_else(|| {
            DesktopError::InvalidArgument {
                detail: "unknown hotkey key".into(),
            }
        })?;
        let mut mods = Vec::new();
        for m in modifiers {
            if !mods.contains(&m) {
                mods.push(m);
            }
        }
        mods.sort();
        Ok(Self {
            key: canonical.to_string(),
            modifiers: mods,
        })
    }

    /// Validate a deserialized `HotkeySpec`.
    pub fn validate(&self) -> DesktopResult<()> {
        if self.virtual_key_code().is_none() {
            return Err(DesktopError::InvalidArgument {
                detail: "unknown hotkey key".into(),
            });
        }
        Ok(())
    }

    /// macOS virtual keycode (`kVK_*`) for this hotkey's primary key.
    pub fn virtual_key_code(&self) -> Option<u16> {
        let canonical = normalize_key_name(&self.key)?;
        virtual_key_code_for_canonical(canonical)
    }

    /// Combined macOS `CGEventFlags` bitmask for all modifiers (including implicit Shift for `plus`).
    pub fn modifier_flags(&self) -> u64 {
        let mut flags = 0u64;
        for m in &self.modifiers {
            flags |= m.cg_event_flag();
        }
        if self.key == "plus" {
            flags |= KeyModifier::Shift.cg_event_flag();
        }
        flags
    }

    /// Canonical string representation (e.g. `"cmd+shift+p"`).
    pub fn canonical_string(&self) -> String {
        let mut mods = self.modifiers.clone();
        mods.sort();
        mods.dedup();
        let mut parts: Vec<&str> = mods.iter().map(|m| m.as_str()).collect();
        parts.push(&self.key);
        parts.join("+")
    }
}

fn split_hotkey_tokens(trimmed: &str) -> DesktopResult<Vec<String>> {
    if trimmed == "+" {
        return Ok(vec!["+".to_string()]);
    }
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '+' {
            let tok = current.trim();
            if tok.is_empty() {
                // `cmd++` leaves an empty segment right before end-of-string -> literal `+` key.
                if chars.peek().is_none() {
                    tokens.push("+".to_string());
                    current.clear();
                    break;
                }
                return Err(DesktopError::InvalidArgument {
                    detail: "invalid '+' placement in hotkey".into(),
                });
            }
            tokens.push(tok.to_string());
            current.clear();
            if chars.peek().is_none() {
                return Err(DesktopError::InvalidArgument {
                    detail: "trailing '+' in hotkey".into(),
                });
            }
        } else {
            current.push(ch);
        }
    }
    let tail = current.trim();
    if !tail.is_empty() {
        tokens.push(tail.to_string());
    }
    Ok(tokens)
}

fn normalize_key_name(token: &str) -> Option<&'static str> {
    match token.to_ascii_lowercase().as_str() {
        "a" => Some("a"),
        "b" => Some("b"),
        "c" => Some("c"),
        "d" => Some("d"),
        "e" => Some("e"),
        "f" => Some("f"),
        "g" => Some("g"),
        "h" => Some("h"),
        "i" => Some("i"),
        "j" => Some("j"),
        "k" => Some("k"),
        "l" => Some("l"),
        "m" => Some("m"),
        "n" => Some("n"),
        "o" => Some("o"),
        "p" => Some("p"),
        "q" => Some("q"),
        "r" => Some("r"),
        "s" => Some("s"),
        "t" => Some("t"),
        "u" => Some("u"),
        "v" => Some("v"),
        "w" => Some("w"),
        "x" => Some("x"),
        "y" => Some("y"),
        "z" => Some("z"),
        "0" => Some("0"),
        "1" => Some("1"),
        "2" => Some("2"),
        "3" => Some("3"),
        "4" => Some("4"),
        "5" => Some("5"),
        "6" => Some("6"),
        "7" => Some("7"),
        "8" => Some("8"),
        "9" => Some("9"),
        "return" | "enter" | "cr" => Some("return"),
        "tab" => Some("tab"),
        "space" | "spacebar" => Some("space"),
        "backspace" | "delete" | "del" => Some("backspace"),
        "forwarddelete" | "fwddelete" | "fn+delete" => Some("forwarddelete"),
        "escape" | "esc" => Some("escape"),
        "left" | "leftarrow" | "arrowleft" => Some("left"),
        "right" | "rightarrow" | "arrowright" => Some("right"),
        "up" | "uparrow" | "arrowup" => Some("up"),
        "down" | "downarrow" | "arrowdown" => Some("down"),
        "home" => Some("home"),
        "end" => Some("end"),
        "pageup" | "pgup" => Some("pageup"),
        "pagedown" | "pgdn" => Some("pagedown"),
        "f1" => Some("f1"),
        "f2" => Some("f2"),
        "f3" => Some("f3"),
        "f4" => Some("f4"),
        "f5" => Some("f5"),
        "f6" => Some("f6"),
        "f7" => Some("f7"),
        "f8" => Some("f8"),
        "f9" => Some("f9"),
        "f10" => Some("f10"),
        "f11" => Some("f11"),
        "f12" => Some("f12"),
        "f13" => Some("f13"),
        "f14" => Some("f14"),
        "f15" => Some("f15"),
        "f16" => Some("f16"),
        "f17" => Some("f17"),
        "f18" => Some("f18"),
        "f19" => Some("f19"),
        "f20" => Some("f20"),
        "-" | "minus" | "hyphen" => Some("minus"),
        "=" | "equal" | "equals" => Some("equal"),
        "+" | "plus" => Some("plus"),
        "[" | "leftbracket" => Some("leftbracket"),
        "]" | "rightbracket" => Some("rightbracket"),
        "\\" | "backslash" => Some("backslash"),
        ";" | "semicolon" => Some("semicolon"),
        "'" | "quote" | "apostrophe" => Some("quote"),
        "," | "comma" => Some("comma"),
        "." | "period" | "dot" => Some("period"),
        "/" | "slash" => Some("slash"),
        "`" | "grave" | "backtick" => Some("grave"),
        _ => None,
    }
}

fn virtual_key_code_for_canonical(canonical: &str) -> Option<u16> {
    // Standard macOS HIToolbox ANSI virtual keycodes (Carbon/Events.h).
    match canonical {
        "a" => Some(0x00),
        "s" => Some(0x01),
        "d" => Some(0x02),
        "f" => Some(0x03),
        "h" => Some(0x04),
        "g" => Some(0x05),
        "z" => Some(0x06),
        "x" => Some(0x07),
        "c" => Some(0x08),
        "v" => Some(0x09),
        "b" => Some(0x0B),
        "q" => Some(0x0C),
        "w" => Some(0x0D),
        "e" => Some(0x0E),
        "r" => Some(0x0F),
        "y" => Some(0x10),
        "t" => Some(0x11),
        "1" => Some(0x12),
        "2" => Some(0x13),
        "3" => Some(0x14),
        "4" => Some(0x15),
        "6" => Some(0x16),
        "5" => Some(0x17),
        "equal" | "plus" => Some(0x18),
        "9" => Some(0x19),
        "7" => Some(0x1A),
        "minus" => Some(0x1B),
        "8" => Some(0x1C),
        "0" => Some(0x1D),
        "rightbracket" => Some(0x1E),
        "o" => Some(0x1F),
        "u" => Some(0x20),
        "leftbracket" => Some(0x21),
        "i" => Some(0x22),
        "p" => Some(0x23),
        "return" => Some(0x24),
        "l" => Some(0x25),
        "j" => Some(0x26),
        "quote" => Some(0x27),
        "k" => Some(0x28),
        "semicolon" => Some(0x29),
        "backslash" => Some(0x2A),
        "comma" => Some(0x2B),
        "slash" => Some(0x2C),
        "n" => Some(0x2D),
        "m" => Some(0x2E),
        "period" => Some(0x2F),
        "tab" => Some(0x30),
        "space" => Some(0x31),
        "grave" => Some(0x32),
        "backspace" => Some(0x33),
        "escape" => Some(0x35),
        "f17" => Some(0x40),
        "f18" => Some(0x4F),
        "f19" => Some(0x50),
        "f20" => Some(0x5A),
        "f5" => Some(0x60),
        "f6" => Some(0x61),
        "f7" => Some(0x62),
        "f3" => Some(0x63),
        "f8" => Some(0x64),
        "f9" => Some(0x65),
        "f11" => Some(0x67),
        "f13" => Some(0x69),
        "f16" => Some(0x6A),
        "f14" => Some(0x6B),
        "f10" => Some(0x6D),
        "f12" => Some(0x6F),
        "f15" => Some(0x71),
        "home" => Some(0x73),
        "pageup" => Some(0x74),
        "forwarddelete" => Some(0x75),
        "f4" => Some(0x76),
        "end" => Some(0x77),
        "f2" => Some(0x78),
        "pagedown" => Some(0x79),
        "f1" => Some(0x7A),
        "left" => Some(0x7B),
        "right" => Some(0x7C),
        "down" => Some(0x7D),
        "up" => Some(0x7E),
        _ => None,
    }
}

/// Split UTF-8 `text` into UTF-16 slices of at most `max_units` code units without
/// ever splitting a UTF-16 surrogate pair.
pub fn chunk_utf16_for_cgevent(text: &str, max_units: usize) -> Vec<Vec<u16>> {
    if text.is_empty() {
        return Vec::new();
    }
    // Surrogate pairs take 2 UTF-16 code units, so ensure a chunk can always hold at least one char.
    let limit = max_units.max(2);
    let mut chunks: Vec<Vec<u16>> = Vec::new();
    let mut current: Vec<u16> = Vec::with_capacity(limit);
    let mut buf = [0u16; 2];

    for ch in text.chars() {
        let encoded = ch.encode_utf16(&mut buf);
        if current.len() + encoded.len() > limit {
            chunks.push(std::mem::take(&mut current));
            current.reserve(limit);
        }
        current.extend_from_slice(encoded);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// One segment produced by [`split_text_for_cgevent`] for lossless Unicode + multiline
/// keyboard input without touching the user's clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextInputSegment {
    /// A chunk of up to [`UNICODE_CHUNK_UTF16_UNITS`] UTF-16 code units (never splitting surrogate pairs).
    Unicode(Vec<u16>),
    /// Explicit Return key (`kVK_Return = 0x24`) for `\n`, `\r\n`, or `\r`.
    Return,
    /// Explicit Tab key (`kVK_Tab = 0x30`) for `\t`.
    Tab,
}

/// Split UTF-8 `text` into [`TextInputSegment`] items: Unicode UTF-16 chunks (`<= 20` units,
/// preserving surrogate pairs) interleaved with explicit `Return` (`\r\n` collapsed to one)
/// and `Tab` key events so multiline text works reliably across macOS apps without touching
/// the clipboard.
pub fn split_text_for_cgevent(text: &str) -> Vec<TextInputSegment> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut segments = Vec::new();
    let mut run = String::new();
    let mut chars = text.chars().peekable();
    let flush_run = |run: &mut String, segments: &mut Vec<TextInputSegment>| {
        if !run.is_empty() {
            for chunk in chunk_utf16_for_cgevent(run, UNICODE_CHUNK_UTF16_UNITS) {
                segments.push(TextInputSegment::Unicode(chunk));
            }
            run.clear();
        }
    };
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                flush_run(&mut run, &mut segments);
                segments.push(TextInputSegment::Return);
            }
            '\n' => {
                flush_run(&mut run, &mut segments);
                segments.push(TextInputSegment::Return);
            }
            '\t' => {
                flush_run(&mut run, &mut segments);
                segments.push(TextInputSegment::Tab);
            }
            _ => run.push(ch),
        }
    }
    flush_run(&mut run, &mut segments);
    segments
}

/// One desktop action executed by `desktop_act`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DesktopAction {
    /// Invoke `AXPress` on an element identified by an active ref (`e1..e150`).
    AxPress { ref_id: String },
    /// Invoke `AXSetAttributeValue(kAXValueAttribute)` on an active ref (`e1..e150`).
    AxSetValue { ref_id: String, value: String },
    /// Invoke a native macOS menu bar command by title path (e.g. `["Format", "Bulleted List"]`).
    AxMenu { path: Vec<String> },
    /// Mouse click (1..=3 clicks) at global logical screen coordinates.
    Click {
        x: f64,
        y: f64,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "default_clicks")]
        clicks: u32,
    },
    /// Move pointer to global logical screen coordinates.
    MoveMouse { x: f64, y: f64 },
    /// Drag from `(from_x, from_y)` to `(to_x, to_y)` over `duration_ms` (`<= MAX_WAIT_MS`).
    Drag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "default_drag_ms")]
        duration_ms: u64,
    },
    /// Scroll wheel at global logical screen coordinates `(x, y)`.
    Scroll {
        x: f64,
        y: f64,
        delta_x: i32,
        delta_y: i32,
    },
    /// Type Unicode via tagged, chunked events. `paste: true` is unsupported.
    TypeText {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        paste: Option<bool>,
    },
    /// Press a modifier + key chord using tagged `CGEvent` keyboard events.
    Hotkey { spec: HotkeySpec },
    /// Wait up to `MAX_WAIT_MS` (5 seconds), cancelling immediately on physical `Esc`.
    Wait { duration_ms: u64 },
}

const fn default_clicks() -> u32 {
    1
}

const fn default_drag_ms() -> u64 {
    250
}

impl DesktopAction {
    /// Short human-readable kind name for logging and outcomes.
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::AxPress { .. } => "ax_press",
            Self::AxSetValue { .. } => "ax_set_value",
            Self::AxMenu { .. } => "ax_menu",
            Self::Click { .. } => "click",
            Self::MoveMouse { .. } => "move_mouse",
            Self::Drag { .. } => "drag",
            Self::Scroll { .. } => "scroll",
            Self::TypeText { .. } => "type_text",
            Self::Hotkey { .. } => "hotkey",
            Self::Wait { .. } => "wait",
        }
    }
}

/// Outcome of one executed action within a batch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionOutcome {
    pub index: usize,
    pub action_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit_test: Option<HitTestResult>,
    /// End-point hit-test for multi-point actions such as `drag`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_hit_test: Option<HitTestResult>,
    /// Transport route used to deliver this action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_route: Option<DeliveryRoute>,
    /// No subsequent input may depend on this step until the same window
    /// is observed. In particular a posted click need not have moved focus.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_observation: bool,
    /// Honest focus confirmation status after a pointer click (`Some(true)` when focus
    /// landed on the clicked control/window, `Some(false)` when delivered in background
    /// without focus confirmation so the controller can escalate without unbinding).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_confirmed: Option<bool>,
}

/// Outcome of a completed action batch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchOutcome {
    pub completed: Vec<ActionOutcome>,
}

/// Thread-safe cancellation token shared between `EscMonitorGuard`, action batches, and waits.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    inner: Arc<CancelInner>,
}

#[derive(Debug, Default)]
struct CancelInner {
    cancelled: AtomicBool,
    parent: Option<Arc<CancelInner>>,
    mu: Mutex<Option<String>>,
    cv: Condvar,
}

impl CancelInner {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self.parent.as_ref().is_some_and(|p| p.is_cancelled())
    }

    fn reason(&self) -> Option<String> {
        self.mu
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .or_else(|| self.parent.as_ref().and_then(|p| p.reason()))
    }
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a scoped child token that observes cancellation of `self`, while
    /// cancelling the child never cancels `self`.
    pub fn child(&self) -> Self {
        Self {
            inner: Arc::new(CancelInner {
                cancelled: AtomicBool::new(false),
                parent: Some(Arc::clone(&self.inner)),
                mu: Mutex::new(None),
                cv: Condvar::new(),
            }),
        }
    }

    /// Trip cancellation and wake every thread blocked in [`Self::wait_timeout`].
    pub fn cancel(&self, reason: impl Into<String>) {
        // Close admission immediately, then wait for an already admitted OS post.
        // No post may begin after cancel() returns.
        self.inner.cancelled.store(true, Ordering::Release);
        let mut guard = self.inner.mu.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(reason.into());
        }
        self.inner.cv.notify_all();
    }

    /// Only the final synchronous post belongs here, never a focus/animation
    /// wait, IPC completion, or an arbitrary backend hook.
    pub fn deliver(&self, send: impl FnOnce()) -> bool {
        let _admission = self.inner.mu.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() {
            return false;
        }
        send();
        true
    }

    /// True once [`Self::cancel`] (or any ancestor's `cancel`) has been called.
    pub fn is_cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }

    /// Reason recorded when cancelled, if any.
    pub fn reason(&self) -> Option<String> {
        self.inner.reason()
    }

    /// Block for at most `duration`, waking immediately if cancelled.
    ///
    /// Returns `true` if cancelled before `duration` elapsed, `false` otherwise.
    pub fn wait_timeout(&self, duration: Duration) -> bool {
        if self.is_cancelled() {
            return true;
        }
        if duration.is_zero() {
            return self.is_cancelled();
        }
        let deadline = Instant::now() + duration;
        let mut guard = self.inner.mu.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if guard.is_some() || self.is_cancelled() {
                return true;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return self.is_cancelled();
            };
            let (next_guard, result) = self
                .inner
                .cv
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
            if guard.is_some() || self.is_cancelled() {
                return true;
            }
            if result.timed_out() {
                return false;
            }
        }
    }
}

/// Validate a single [`DesktopAction`] against V1 bounds and invariants.
pub fn validate_action(action: &DesktopAction) -> DesktopResult<()> {
    match action {
        DesktopAction::AxPress { ref_id } | DesktopAction::AxSetValue { ref_id, .. } => {
            if !ref_id
                .strip_prefix('e')
                .and_then(|n| n.parse::<usize>().ok())
                .is_some_and(|id| (1..=crate::MAX_AX_REFS).contains(&id))
            {
                return Err(DesktopError::InvalidArgument {
                    detail: "Expected an AX ref from the current inspection (e1..e150)".into(),
                });
            }
        }
        DesktopAction::AxMenu { path } => {
            if path.is_empty() {
                return Err(DesktopError::InvalidArgument {
                    detail: "ax_menu path must contain at least one menu item title".to_string(),
                });
            }
            if path.len() > MAX_AX_MENU_DEPTH {
                return Err(DesktopError::InvalidArgument {
                    detail: format!(
                        "ax_menu path has {} components, exceeding maximum {MAX_AX_MENU_DEPTH}",
                        path.len()
                    ),
                });
            }
            for component in path {
                if component.trim().is_empty() {
                    return Err(DesktopError::InvalidArgument {
                        detail: "ax_menu path components must not be empty".to_string(),
                    });
                }
            }
        }
        DesktopAction::Click {
            x,
            y,
            clicks,
            button: _,
        } => {
            if !x.is_finite() || !y.is_finite() {
                return Err(DesktopError::InvalidArgument {
                    detail: format!("click coordinates must be finite: ({x}, {y})"),
                });
            }
            if !(1..=3).contains(clicks) {
                return Err(DesktopError::InvalidArgument {
                    detail: format!("click count must be 1..=3, got {clicks}"),
                });
            }
        }
        DesktopAction::MoveMouse { x, y } | DesktopAction::Scroll { x, y, .. } => {
            if !x.is_finite() || !y.is_finite() {
                return Err(DesktopError::InvalidArgument {
                    detail: format!("pointer coordinates must be finite: ({x}, {y})"),
                });
            }
        }
        DesktopAction::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            duration_ms,
            button: _,
        } => {
            if !from_x.is_finite() || !from_y.is_finite() || !to_x.is_finite() || !to_y.is_finite()
            {
                return Err(DesktopError::InvalidArgument {
                    detail: "drag coordinates must be finite".to_string(),
                });
            }
            if *duration_ms > MAX_WAIT_MS {
                return Err(DesktopError::InvalidArgument {
                    detail: format!(
                        "drag duration_ms {duration_ms} exceeds maximum {MAX_WAIT_MS}ms"
                    ),
                });
            }
        }
        DesktopAction::TypeText {
            paste: Some(true), ..
        } => {
            return Err(DesktopError::InvalidArgument {
                detail: "paste:true is unsupported; omit paste for targeted Unicode input without changing the clipboard".into(),
            });
        }
        DesktopAction::TypeText { .. } => {}
        DesktopAction::Hotkey { spec } => {
            spec.validate()?;
        }
        DesktopAction::Wait { duration_ms } => {
            if *duration_ms > MAX_WAIT_MS {
                return Err(DesktopError::InvalidArgument {
                    detail: format!(
                        "wait duration_ms {duration_ms} exceeds maximum {MAX_WAIT_MS}ms"
                    ),
                });
            }
        }
    }
    Ok(())
}

/// Validate a batch of actions (`1..=MAX_BATCH_ACTIONS`, each valid).
pub fn validate_batch(actions: &[DesktopAction]) -> DesktopResult<()> {
    if actions.is_empty() {
        return Err(DesktopError::InvalidArgument {
            detail: "action batch must contain at least 1 action".to_string(),
        });
    }
    if actions.len() > MAX_BATCH_ACTIONS {
        return Err(DesktopError::InvalidArgument {
            detail: format!(
                "action batch has {} actions, exceeding maximum {MAX_BATCH_ACTIONS}",
                actions.len()
            ),
        });
    }
    for action in actions {
        validate_action(action)?;
    }
    Ok(())
}

/// Execute a validated batch of up to [`MAX_BATCH_ACTIONS`] actions, aborting immediately
/// whenever `cancel` is tripped (for example by physical `Esc`).
pub fn execute_action_batch(
    backend: &dyn DesktopBackend,
    actions: &[DesktopAction],
    policy: &AccessPolicy,
    cancel: &CancellationToken,
) -> DesktopResult<BatchOutcome> {
    execute_action_batch_with_wait(backend, actions, policy, cancel, |duration, token| {
        token.wait_timeout(duration)
    })
}

/// Execute an action batch with an injectable wait closure (`true` = cancelled) for
/// deterministic, zero-sleep testing.
pub fn execute_action_batch_with_wait<F>(
    backend: &dyn DesktopBackend,
    actions: &[DesktopAction],
    policy: &AccessPolicy,
    cancel: &CancellationToken,
    mut wait_fn: F,
) -> DesktopResult<BatchOutcome>
where
    F: FnMut(Duration, &CancellationToken) -> bool,
{
    validate_batch(actions)?;
    let mut completed = Vec::with_capacity(actions.len());

    for (index, action) in actions.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(DesktopError::Aborted {
                completed_actions: completed.len(),
                reason: cancel
                    .reason()
                    .unwrap_or_else(|| "cancelled before action".to_string()),
            });
        }

        let outcome = match action {
            DesktopAction::Wait { duration_ms } => {
                let cancelled = wait_fn(Duration::from_millis(*duration_ms), cancel);
                if cancelled || cancel.is_cancelled() {
                    return Err(DesktopError::Aborted {
                        completed_actions: completed.len(),
                        reason: cancel
                            .reason()
                            .unwrap_or_else(|| "cancelled during wait".to_string()),
                    });
                }
                ActionOutcome {
                    index,
                    action_kind: action.kind_name().to_string(),
                    hit_test: None,
                    end_hit_test: None,
                    delivery_route: None,
                    requires_observation: false,
                    focus_confirmed: None,
                }
            }
            _ => {
                let mut outcome = match backend.perform_action(action, policy, cancel) {
                    Ok(out) => out,
                    Err(DesktopError::Aborted { reason, .. }) => {
                        return Err(DesktopError::Aborted {
                            completed_actions: completed.len(),
                            reason,
                        });
                    }
                    Err(other) => return Err(other),
                };
                outcome.index = index;
                outcome
            }
        };

        completed.push(outcome);
    }

    Ok(BatchOutcome { completed })
}
