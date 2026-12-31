//! Visual / foreground system mouse & keyboard driver.
//!
//! Performs structural & security verification (PID, process epoch, bundle ID,
//! on-screen consistent geometry, frontmost focus, non-occlusion, non-secure
//! target, self-PID / sensitive-app floors) without fragile byte-for-byte
//! screenshot equality or permanent session poisoning on idle mouse movement.

use std::time::{Duration, Instant};

use crate::action::{TextInputSegment, split_text_for_cgevent};
use crate::{
    AccessPolicy, CancellationToken, DesktopAction, DesktopBackend, DesktopError, DesktopResult,
    HotkeySpec, KeyModifier, MouseButton, Point, Rect, ScreenshotOutput, ScreenshotRequest,
    ScreenshotTarget, WindowInfo, validate_action,
};

/// Maximum time to wait for active user HID input to pause before returning
/// [`SystemResult::UserActive`] (recoverable, non-poisoning).
pub const PRE_DISPATCH_IDLE_WAIT_MS: u64 = 1_500;
const IDLE_POLL_SLICE_MS: u64 = 25;
const MULTI_CLICK_GAP_MS: u64 = 15;
const MAX_SYSTEM_TEXT_BYTES: usize = 8_192;
const GEOMETRY_TOLERANCE_PT: f64 = 1.0;

const KVK_RETURN: u16 = 0x24;
const KVK_TAB: u16 = 0x30;

/// No titles, pointer trail or typed keys. Activity is a monotonic counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(C)]
pub struct Environment {
    pub process: u64,
    pub layout: u64,
    pub activity: u64,
    pub receiver: u64,
    pub front: u32,
    pub focused_window: u32,
}

pub struct VisualFrame {
    pub generation: u64,
    pub observed: Instant,
    pub environment: Environment,
    pub request: ScreenshotRequest,
    pub image: ScreenshotOutput,
}

pub struct SystemInput<'a> {
    pub window: &'a WindowInfo,
    pub action: &'a DesktopAction,
    pub policy: &'a AccessPolicy,
    pub cancel: &'a CancellationToken,
    pub frame: &'a VisualFrame,
    /// Recheck live engine principal, policy, run, lock and exact app scope.
    pub authorized: &'a dyn Fn() -> bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemResult {
    /// Window geometry or surface changed (for example moved/resized on activation).
    /// No action events were sent; obtain fresh observation before acting.
    Reobserve,
    /// User is actively using mouse/keyboard right now (did not settle within the
    /// bounded pre-dispatch idle wait). Recoverable; do not poison the session.
    UserActive,
    /// Action events dispatched cleanly.
    Dispatched,
    /// Physical `Esc` or mid-dispatch user interference interrupted after >=1 event
    /// passed admission; held mouse buttons and keys were released cleanly. Never replay.
    Interrupted,
}

/// Outcome of activating and raising the bound target window in [`Driver::activate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivateOutcome {
    /// Could not activate/raise the window, cancelled, or user intervened.
    Failed,
    /// Target app activated and bound window raised with unchanged geometry.
    ReadyUnchanged,
    /// Target app activated and bound window raised, but window geometry moved/resized.
    ReadyGeometryChanged,
}

pub(crate) fn refused() -> DesktopError {
    DesktopError::InvalidArgument {
        detail: "[system.not-sent] No input sent. Target, focus, permission, or safety check failed. Inspect the bound window before any new action.".into(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub(crate) enum Kind {
    Move,
    Down,
    Drag,
    Up,
    Scroll,
    KeyDown,
    KeyUp,
}

// Only these fixed events can reach the platform sink. Never log the payload.
#[derive(Clone, Copy)]
pub(crate) struct Event<'a> {
    pub kind: Kind,
    pub point: Point,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub delta: (i32, i32),
    pub button: MouseButton,
    pub click_state: u32,
    pub code: u16,
    pub flags: u64,
    pub text: &'a [u16],
}

impl Event<'_> {
    fn at(kind: Kind, point: Point) -> Self {
        Self {
            kind,
            point,
            delta: (0, 0),
            button: MouseButton::Left,
            click_state: 1,
            code: 0,
            flags: 0,
            text: &[],
        }
    }

    fn mouse(kind: Kind, point: Point, button: MouseButton, click_state: u32) -> Self {
        Self {
            kind,
            point,
            delta: (0, 0),
            button,
            click_state,
            code: 0,
            flags: 0,
            text: &[],
        }
    }

    pub(crate) fn keyboard(&self) -> bool {
        matches!(self.kind, Kind::KeyDown | Kind::KeyUp)
    }
}

/// The test sink and macOS share timing, admission, structural checks, hold
/// lifetime and event construction. Only the native driver can post.
pub(crate) trait Driver: DesktopBackend {
    fn warn(&self) -> bool;
    fn quiet(&self) -> bool;
    fn activate(&self, input: &SystemInput<'_>, env: Environment) -> ActivateOutcome;
    fn check_point(&self, input: &SystemInput<'_>, point: Point) -> bool;
    fn dispatch_env_matches(&self, window: &WindowInfo, expected: Environment) -> bool {
        self.system_environment(window).is_some_and(|now| {
            now.process == expected.process
                && now.layout == expected.layout
                && now.activity == expected.activity
                && now.front == window.pid
                && now.focused_window == window.window_id
        })
    }
    fn submit(
        &self,
        input: &SystemInput<'_>,
        env: Environment,
        event: Event<'_>,
        cleanup: bool,
    ) -> bool;
}

/// Check whether two window rectangles are geometrically consistent within tolerance.
pub fn bounds_consistent(a: Rect, b: Rect) -> bool {
    a.is_valid()
        && b.is_valid()
        && (a.x - b.x).abs() < GEOMETRY_TOLERANCE_PT
        && (a.y - b.y).abs() < GEOMETRY_TOLERANCE_PT
        && (a.width - b.width).abs() < GEOMETRY_TOLERANCE_PT
        && (a.height - b.height).abs() < GEOMETRY_TOLERANCE_PT
}

struct Sequence<'a, D: Driver> {
    driver: &'a D,
    input: &'a SystemInput<'a>,
    started: Instant,
    sent: bool,
    dispatch_env: Option<Environment>,
    release_mouse: Option<Event<'static>>,
    release_key: Option<Event<'static>>,
}

impl<D: Driver> Drop for Sequence<'_, D> {
    fn drop(&mut self) {
        let Some(env) = self.dispatch_env else {
            return;
        };
        if let Some(up) = self.release_mouse.take() {
            // Never move to the intended destination on abort; release held button at last point.
            self.driver.submit(self.input, env, up, true);
        }
        if let Some(up) = self.release_key.take() {
            // Always release any held key with cleared modifier flags.
            self.driver.submit(self.input, env, up, true);
        }
    }
}

impl<D: Driver> Sequence<'_, D> {
    fn aborted_err(&self, fallback: &str) -> DesktopError {
        DesktopError::Aborted {
            completed_actions: 0,
            reason: self
                .input
                .cancel
                .reason()
                .unwrap_or_else(|| fallback.to_string()),
        }
    }

    /// Structural & authorization verification during active dispatch.
    /// Compares against the dispatch-time environment snapshot (`self.dispatch_env`),
    /// NOT the stale screenshot-time activity counter.
    fn dispatch_valid(&self) -> bool {
        let r = self.input;
        let Some(expected) = self.dispatch_env else {
            return false;
        };
        !r.cancel.is_cancelled()
            && self.started.elapsed() < Duration::from_secs(15)
            && r.frame.observed.elapsed() < Duration::from_secs(120)
            && (r.authorized)()
            && self.driver.dispatch_env_matches(r.window, expected)
    }

    fn send(&mut self, event: Event<'_>) -> DesktopResult<()> {
        let env = self.dispatch_env.ok_or_else(refused)?;
        if self.input.cancel.is_cancelled() {
            return Err(self.aborted_err("cancelled during system dispatch"));
        }
        if !self.dispatch_valid() || !self.driver.submit(self.input, env, event, false) {
            return Err(refused());
        }
        self.sent = true;
        match event.kind {
            Kind::Down | Kind::Drag => {
                self.release_mouse = Some(Event::mouse(Kind::Up, event.point, event.button, 0));
            }
            Kind::Up => {
                self.release_mouse = None;
            }
            Kind::KeyDown => {
                self.release_key = Some(Event {
                    kind: Kind::KeyUp,
                    flags: 0,
                    text: &[],
                    ..event
                });
            }
            Kind::KeyUp => {
                self.release_key = None;
            }
            Kind::Move | Kind::Scroll => {}
        }
        Ok(())
    }

    fn pair(&mut self, down: Event<'_>) -> DesktopResult<()> {
        self.send(down)?;
        let up = if down.keyboard() {
            self.release_key.ok_or_else(refused)?
        } else {
            Event::mouse(Kind::Up, down.point, down.button, down.click_state)
        };
        self.send(up)
    }

    fn wait_for_user_idle(&self) -> DesktopResult<bool> {
        let r = self.input;
        let wait_start = Instant::now();
        let budget = Duration::from_millis(PRE_DISPATCH_IDLE_WAIT_MS);
        loop {
            if r.cancel.is_cancelled() {
                return Err(self.aborted_err("cancelled while waiting for user idle"));
            }
            if !(r.authorized)() {
                return Err(refused());
            }
            if self.driver.quiet() {
                return Ok(true);
            }
            if wait_start.elapsed() >= budget {
                return Ok(false);
            }
            if r.cancel
                .wait_timeout(Duration::from_millis(IDLE_POLL_SLICE_MS))
            {
                return Err(self.aborted_err("cancelled while waiting for user idle"));
            }
        }
    }

    fn check_pointer_coords(&self, x: f64, y: f64) -> bool {
        let r = self.input;
        let win = r.window;
        let space = r.frame.image.coordinate_space;
        let point = Point::new(x, y);
        let image_point = space.screen_to_image(x, y);
        point.is_finite()
            && image_point.is_finite()
            && win.bounds.contains_point(point)
            && (0.0..space.image_width as f64).contains(&image_point.x)
            && (0.0..space.image_height as f64).contains(&image_point.y)
            && self.driver.check_point(r, point)
    }

    fn run(&mut self) -> DesktopResult<SystemResult> {
        let r = self.input;
        let win = r.window;
        let frame_env = r.frame.environment;
        let image = &r.frame.image;
        let space = image.coordinate_space;

        // 1. Policy & cancellation floors (self-PID, blocked sensitive apps, Esc).
        r.policy.check_window(win)?;
        if r.cancel.is_cancelled() {
            return Err(self.aborted_err("cancelled before system input"));
        }

        // 2. Action & frame structural checks (NO byte-for-byte screenshot comparison!).
        if !eligible(r.action)
            || frame_env.process == 0
            || frame_env.layout == 0
            || !win.is_on_screen
            || win.layer < 0
            || win.layer > 10
            || image.window_id != Some(win.window_id)
            || image.display_id != win.display_id
            || space.backing_scale != win.backing_scale
            || image.bytes.is_empty()
            || r.frame.request.target
                != (ScreenshotTarget::Window {
                    window_id: win.window_id,
                })
            || r.frame.request.include_cursor
            || r.frame.observed.elapsed() >= Duration::from_secs(120)
            || !(r.authorized)()
        {
            return Err(refused());
        }

        // 3. Live structural window verification: PID, bundle ID, on-screen, consistent geometry.
        let live_win = self
            .driver
            .resolve_window(win.window_id, r.policy)
            .map_err(|_| refused())?;
        if live_win.pid != win.pid
            || live_win.bundle_id != win.bundle_id
            || !live_win.is_on_screen
            || live_win.layer < 0
            || live_win.layer > 10
        {
            return Err(refused());
        }
        if !bounds_consistent(live_win.bounds, win.bounds) {
            return Ok(SystemResult::Reobserve);
        }

        // Verify pointer coordinates lie inside window & image bounds before warming HUD / activating.
        match r.action {
            DesktopAction::Click { x, y, .. }
            | DesktopAction::MoveMouse { x, y }
            | DesktopAction::Scroll { x, y, .. } => {
                let pt = Point::new(*x, *y);
                let img_pt = space.screen_to_image(*x, *y);
                if !pt.is_finite()
                    || !img_pt.is_finite()
                    || !win.bounds.contains_point(pt)
                    || !(0.0..space.image_width as f64).contains(&img_pt.x)
                    || !(0.0..space.image_height as f64).contains(&img_pt.y)
                {
                    return Err(refused());
                }
            }
            DesktopAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                ..
            } => {
                for (px, py) in [(*from_x, *from_y), (*to_x, *to_y)] {
                    let pt = Point::new(px, py);
                    let img_pt = space.screen_to_image(px, py);
                    if !pt.is_finite()
                        || !img_pt.is_finite()
                        || !win.bounds.contains_point(pt)
                        || !(0.0..space.image_width as f64).contains(&img_pt.x)
                        || !(0.0..space.image_height as f64).contains(&img_pt.y)
                    {
                        return Err(refused());
                    }
                }
            }
            _ => {}
        }

        if !self.driver.warn() {
            return Err(refused());
        }

        // 4. Pre-dispatch short idle wait (recoverable UserActive if user stays active).
        if !self.wait_for_user_idle()? {
            return Ok(SystemResult::UserActive);
        }

        // 5. Snapshot live dispatch-time environment AFTER idle wait (tolerant of earlier
        //    mouse movement while the model was thinking, strict during actual dispatch).
        let mut live_env = self.driver.system_environment(win).ok_or_else(refused)?;
        if live_env.process != frame_env.process || live_env.layout != frame_env.layout {
            return Err(refused());
        }

        // 6. Multi-window activation: if the target app is not frontmost OR a sibling window
        //    of the target app currently has key focus, activate & raise the exact bound window.
        if live_env.front != win.pid || live_env.focused_window != win.window_id {
            match self.driver.activate(r, live_env) {
                ActivateOutcome::Failed => {
                    if r.cancel.is_cancelled() {
                        return Err(self.aborted_err("cancelled during activation"));
                    }
                    if !self.driver.quiet()
                        || self
                            .driver
                            .system_environment(win)
                            .is_some_and(|now| now.activity != live_env.activity)
                    {
                        return Ok(SystemResult::UserActive);
                    }
                    return Err(refused());
                }
                ActivateOutcome::ReadyGeometryChanged => {
                    return Ok(SystemResult::Reobserve);
                }
                ActivateOutcome::ReadyUnchanged => {
                    // Refresh live environment after activation; proceed to execute in this same step!
                    let post_act_win = self
                        .driver
                        .resolve_window(win.window_id, r.policy)
                        .map_err(|_| refused())?;
                    if post_act_win.pid != win.pid
                        || post_act_win.bundle_id != win.bundle_id
                        || !post_act_win.is_on_screen
                    {
                        return Err(refused());
                    }
                    if !bounds_consistent(post_act_win.bounds, win.bounds) {
                        return Ok(SystemResult::Reobserve);
                    }
                    live_env = self.driver.system_environment(win).ok_or_else(refused)?;
                    if live_env.process != frame_env.process
                        || live_env.layout != frame_env.layout
                        || live_env.front != win.pid
                        || live_env.focused_window != win.window_id
                    {
                        return Err(refused());
                    }
                }
            }
        }

        // 7. Re-verify pointer target safety now that the bound window is frontmost
        //    (confirms non-occlusion by foreign/sensitive windows & not AXSecureTextField).
        match r.action {
            DesktopAction::Click { x, y, .. }
            | DesktopAction::MoveMouse { x, y }
            | DesktopAction::Scroll { x, y, .. }
                if !self.check_pointer_coords(*x, *y) =>
            {
                return Err(refused());
            }
            DesktopAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                ..
            } if !self.check_pointer_coords(*from_x, *from_y)
                || !self.check_pointer_coords(*to_x, *to_y) =>
            {
                return Err(refused());
            }
            _ => {}
        }

        self.dispatch_env = Some(live_env);

        // 8. Dispatch events with mid-dispatch Esc & user-interference abort + guaranteed release.
        match r.action {
            DesktopAction::Click {
                x,
                y,
                button,
                clicks,
            } => {
                let pt = Point::new(*x, *y);
                let count = (*clicks).clamp(1, 3);
                for click_state in 1..=count {
                    if click_state > 1
                        && r.cancel
                            .wait_timeout(Duration::from_millis(MULTI_CLICK_GAP_MS))
                    {
                        return Err(self.aborted_err("cancelled during multi-click"));
                    }
                    self.pair(Event::mouse(Kind::Down, pt, *button, click_state))?;
                }
            }
            DesktopAction::MoveMouse { x, y } => {
                self.send(Event::at(Kind::Move, Point::new(*x, *y)))?;
            }
            DesktopAction::Scroll {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                self.send(Event {
                    delta: (*delta_x, *delta_y),
                    ..Event::at(Kind::Scroll, Point::new(*x, *y))
                })?;
            }
            DesktopAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                button,
                duration_ms,
            } => {
                let steps = duration_ms.div_ceil(20).clamp(8, 64);
                self.send(Event::mouse(
                    Kind::Down,
                    Point::new(*from_x, *from_y),
                    *button,
                    1,
                ))?;
                let held = Instant::now();
                for i in 1..=steps {
                    let delay = Duration::from_millis(duration_ms * i / steps)
                        .saturating_sub(held.elapsed());
                    if r.cancel.wait_timeout(delay) {
                        return Err(self.aborted_err("cancelled during drag"));
                    }
                    let t = i as f64 / steps as f64;
                    self.send(Event::mouse(
                        Kind::Drag,
                        Point::new(from_x + (to_x - from_x) * t, from_y + (to_y - from_y) * t),
                        *button,
                        1,
                    ))?;
                }
                self.send(Event::mouse(Kind::Up, Point::new(*to_x, *to_y), *button, 1))?;
            }
            DesktopAction::TypeText { text, .. } => {
                for segment in split_text_for_cgevent(text) {
                    match segment {
                        TextInputSegment::Unicode(chunk) => {
                            self.pair(Event {
                                text: &chunk,
                                ..Event::at(Kind::KeyDown, Point::new(0.0, 0.0))
                            })?;
                        }
                        TextInputSegment::Return => {
                            self.pair(Event {
                                code: KVK_RETURN,
                                ..Event::at(Kind::KeyDown, Point::new(0.0, 0.0))
                            })?;
                        }
                        TextInputSegment::Tab => {
                            self.pair(Event {
                                code: KVK_TAB,
                                ..Event::at(Kind::KeyDown, Point::new(0.0, 0.0))
                            })?;
                        }
                    }
                }
            }
            DesktopAction::Hotkey { spec } => {
                self.pair(Event {
                    code: spec.virtual_key_code().ok_or_else(refused)?,
                    flags: spec.modifier_flags(),
                    ..Event::at(Kind::KeyDown, Point::new(0.0, 0.0))
                })?;
            }
            _ => return Err(refused()),
        }
        Ok(SystemResult::Dispatched)
    }
}

/// Returns `true` if `spec` is an allowed non-destructive hotkey for system keyboard delivery.
///
/// Permits standard navigation, editing, and non-destructive app shortcuts (including `Cmd+D`,
/// `Cmd+B/E/I/J/O/U/Y`, `Cmd+L/F/T/N/W/A/C/V/Z`, digits, punctuation, `Return`, `Tab`, `Space`,
/// `Backspace`, `ForwardDelete`, `Escape`, arrows, `Home`/`End`/`PageUp`/`PageDown`, and safe
/// `Shift`/`Option`/`Control` combinations) while strictly blocking dangerous or OS-level chords
/// (`Cmd+Q`, `Cmd+Shift+Q`, `Cmd+Opt+Esc`, `Ctrl+Cmd+Q`, `Cmd+H`, `Cmd+Opt+H`, `Cmd+M`,
/// `Cmd+Opt+M`, `Cmd+Tab`, `Cmd+Shift+Tab`, `Cmd+Space`, `Cmd+Opt+Space`, `Cmd+Backspace`,
/// `Cmd+ForwardDelete`, `Cmd+Esc`, `Opt+Esc`, `Cmd+Shift+3/4/5/6`, `Ctrl+Arrows`, `Fn+*`).
pub fn is_eligible_system_hotkey(spec: &HotkeySpec) -> bool {
    if spec.validate().is_err() {
        return false;
    }
    let Some(code) = spec.virtual_key_code() else {
        return false;
    };
    let mut mods = spec.modifiers.clone();
    mods.sort();
    mods.dedup();

    // Keycode groups (HIToolbox ANSI):
    // Navigation/editing:
    //   return=0x24(36), tab=0x30(48), space=0x31(49), backspace=0x33(51),
    //   escape=0x35(53), home=0x73(115), pageup=0x74(116), forwarddelete=0x75(117),
    //   end=0x77(119), pagedown=0x79(121), arrows=0x7B..=0x7E(123..=126)
    let is_nav_or_edit = matches!(
        code,
        0x24 | 0x30 | 0x31 | 0x33 | 0x35 | 0x73..=0x75 | 0x77 | 0x79 | 0x7B..=0x7E
    );
    let is_arrows_or_bounds = matches!(code, 0x73 | 0x74 | 0x77 | 0x79 | 0x7B..=0x7E);
    // Standard letters (a-z), digits (0-9), and punctuation (excludes F-keys, Tab, Space, Backspace, ForwardDelete, Esc).
    let is_ascii_letter = matches!(
        code,
        0x00..=0x09 | 0x0B..=0x11 | 0x1F | 0x20 | 0x22 | 0x23 | 0x25 | 0x26 | 0x28 | 0x2D | 0x2E
    );
    let is_digit = matches!(code, 0x12..=0x17 | 0x19 | 0x1A | 0x1C | 0x1D);
    let is_punct = matches!(
        code,
        0x18 | 0x1B | 0x1E | 0x21 | 0x27 | 0x29..=0x2C | 0x2F | 0x32
    );
    let is_cmd_safe_base =
        is_ascii_letter || is_digit || is_punct || code == 0x24 || is_arrows_or_bounds;

    match mods.as_slice() {
        // Unmodified navigation / editing / Esc / Space / Return / Tab / Backspace / Delete
        [] => is_nav_or_edit,
        // Shift + navigation / editing (never Shift+Esc)
        [KeyModifier::Shift] => is_nav_or_edit && code != 0x35,
        // Option (or Option+Shift) + word/line navigation & word deletion (never Option+Esc)
        [KeyModifier::Option] | [KeyModifier::Option, KeyModifier::Shift] => {
            is_arrows_or_bounds || matches!(code, 0x30 | 0x33 | 0x75)
        }
        // Control + standard macOS Emacs editing / tab cycling (NEVER Ctrl+Arrows = Mission Control/Spaces!)
        [KeyModifier::Control] => matches!(
            code,
            0x00 /* a */
                | 0x0E /* e */
                | 0x28 /* k */
                | 0x2D /* n */
                | 0x23 /* p */
                | 0x03 /* f */
                | 0x0B /* b */
                | 0x02 /* d */
                | 0x04 /* h */
                | 0x30 /* tab */
                | 0x73 /* home */
                | 0x74 /* pageup */
                | 0x77 /* end */
                | 0x79 /* pagedown */
        ),
        [KeyModifier::Control, KeyModifier::Shift] => code == 0x30, // Ctrl+Shift+Tab
        // Command + non-destructive app shortcuts (denylist over standard letters/digits/punct/nav/arrows).
        // Strictly blocks: Cmd+Q (Quit), Cmd+H (Hide), Cmd+M (Minimize), plus Tab/Space/Backspace/ForwardDelete/Esc
        // (excluded by `is_cmd_safe_base`).
        [KeyModifier::Command] => {
            is_cmd_safe_base
                && !matches!(
                    code,
                    0x0C /* q */
                        | 0x04 /* h */
                        | 0x2E /* m */
                        | 0x30 /* tab */
                        | 0x31 /* space */
                        | 0x33 /* backspace */
                        | 0x35 /* escape */
                        | 0x75 /* forwarddelete */
                )
        }
        // Command+Shift + non-destructive app shortcuts.
        // Strictly blocks: Cmd+Shift+Q (Log out), Cmd+Shift+3/4/5/6 (macOS Screenshot/Recording),
        // plus Tab/Space/Backspace/ForwardDelete/Esc (App switcher / Spotlight / Empty Trash).
        [KeyModifier::Command, KeyModifier::Shift] => {
            is_cmd_safe_base
                && !matches!(
                    code,
                    0x0C /* q */
                        | 0x14 /* 3 */
                        | 0x15 /* 4 */
                        | 0x16 /* 6 */
                        | 0x17 /* 5 */
                        | 0x30 /* tab */
                        | 0x31 /* space */
                        | 0x33 /* backspace */
                        | 0x35 /* escape */
                        | 0x75 /* forwarddelete */
                )
        }
        // Command+Option + safe search/navigation
        // Strictly excludes Cmd+Opt+Esc (Force Quit), Cmd+Opt+H (Hide others), Cmd+Opt+M (Minimize all),
        // Cmd+Opt+Space (Spotlight).
        [KeyModifier::Command, KeyModifier::Option] => {
            matches!(
                code,
                0x03 /* f */ | 0x25 /* l */ | 0x7B /* left */ | 0x7C /* right */
            )
        }
        // All other combinations (including Ctrl+Cmd+Q Lock Screen and Fn+*) remain strictly blocked.
        _ => false,
    }
}

/// Whether `action` is supported by the system mouse & keyboard driver.
pub fn is_eligible_system_action(action: &DesktopAction) -> bool {
    eligible(action)
}

fn eligible(action: &DesktopAction) -> bool {
    if validate_action(action).is_err() {
        return false;
    }
    match action {
        DesktopAction::Click {
            clicks: 1..=3,
            button: MouseButton::Left | MouseButton::Right | MouseButton::Middle,
            ..
        }
        | DesktopAction::Drag {
            button: MouseButton::Left | MouseButton::Right | MouseButton::Middle,
            ..
        }
        | DesktopAction::Scroll { .. }
        | DesktopAction::MoveMouse { .. } => true,
        DesktopAction::TypeText { text, paste } => {
            *paste != Some(true)
                && !text.is_empty()
                && text.len() <= MAX_SYSTEM_TEXT_BYTES
                && !text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        }
        DesktopAction::Hotkey { spec } => is_eligible_system_hotkey(spec),
        _ => false,
    }
}

pub(crate) fn execute<D: Driver>(
    driver: &D,
    input: &SystemInput<'_>,
) -> DesktopResult<SystemResult> {
    let mut seq = Sequence {
        driver,
        input,
        started: Instant::now(),
        sent: false,
        dispatch_env: None,
        release_mouse: None,
        release_key: None,
    };
    match seq.run() {
        Err(_) if seq.sent => Ok(SystemResult::Interrupted),
        Err(DesktopError::InvalidArgument { .. })
            if !seq.sent
                && !input.cancel.is_cancelled()
                && seq.dispatch_env.is_some_and(|env| {
                    driver
                        .system_environment(input.window)
                        .is_some_and(|now| now.activity != env.activity)
                }) =>
        {
            Ok(SystemResult::UserActive)
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockDesktopBackend;
    use crate::screenshot::{ImageFormat, ScreenshotCoordinateSpace};

    #[test]
    fn activate_failed_with_user_activity_change_returns_user_active_and_accepts_90s_frame() {
        let win = WindowInfo {
            window_id: 501,
            pid: 42,
            app_name: "Weather".into(),
            bundle_id: Some("com.apple.weather".into()),
            title: "London".into(),
            bounds: Rect::new(0.0, 0.0, 800.0, 600.0),
            display_id: 1,
            backing_scale: 2.0,
            is_on_screen: true,
            is_focused: false,
            layer: 3,
            surface: None,
        };
        let other = WindowInfo {
            window_id: 502,
            pid: 100,
            app_name: "Finder".into(),
            bundle_id: Some("com.apple.finder".into()),
            title: "Finder".into(),
            bounds: Rect::new(0.0, 0.0, 800.0, 600.0),
            display_id: 1,
            backing_scale: 2.0,
            is_on_screen: true,
            is_focused: true,
            layer: 0,
            surface: None,
        };
        let mock = MockDesktopBackend::default().with_windows(vec![other, win.clone()]);
        {
            let mut sink = mock.sink.lock().unwrap();
            sink.visual = true;
            sink.activity = 5;
            sink.activate_fails = true;
            sink.activate_bumps_activity = true;
        }
        let policy = AccessPolicy::with_exclude_pid(9_999);
        let cancel = CancellationToken::new();
        let env = mock
            .system_environment(&win)
            .expect("mock system environment");
        let frame = VisualFrame {
            generation: 1,
            // 90s old frame is valid under the 120s window (would have failed under 60s).
            observed: Instant::now() - Duration::from_secs(90),
            environment: env,
            request: ScreenshotRequest {
                target: ScreenshotTarget::Window { window_id: 501 },
                region: None,
                max_dimension: 1536,
                format: ImageFormat::Jpeg { quality: 0.8 },
                include_cursor: false,
                include_child_windows: true,
            },
            image: ScreenshotOutput {
                bytes: vec![1, 2, 3],
                format: ImageFormat::Jpeg { quality: 0.8 },
                coordinate_space: ScreenshotCoordinateSpace::compute(
                    win.bounds,
                    win.backing_scale,
                    1536,
                )
                .unwrap(),
                display_id: 1,
                window_id: Some(501),
                excluded_window_count: 0,
            },
        };
        let action = DesktopAction::Click {
            x: 100.0,
            y: 100.0,
            button: MouseButton::Left,
            clicks: 1,
        };
        let auth = || true;
        let input = SystemInput {
            window: &win,
            action: &action,
            policy: &policy,
            cancel: &cancel,
            frame: &frame,
            authorized: &auth,
        };
        let res =
            execute(&mock, &input).expect("user activity during activate must be recoverable");
        assert_eq!(res, SystemResult::UserActive);
    }
}
