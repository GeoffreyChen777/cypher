//! One-shot, visual system input. Nothing here is deserializable from a tool.
//! Route selection is complete before entering; there is no fallback *from*
//! this sequence, even if the first event failed.
use crate::{
    AccessPolicy, CancellationToken, DesktopAction, DesktopBackend, DesktopError, DesktopResult,
    KeyModifier, MouseButton, Point, ScreenshotOutput, ScreenshotRequest, ScreenshotTarget,
    UNICODE_CHUNK_UTF16_UNITS, WindowInfo, approved_operation, chunk_utf16_for_cgevent,
    validate_action,
};
use std::time::{Duration, Instant};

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
    /// Activation or a changed frame. No action events; obtain new pixels.
    Reobserve,
    Dispatched,
    /// At least one event passed admission. Never replay.
    Interrupted,
}

pub(crate) fn refused() -> DesktopError {
    DesktopError::InvalidArgument {
        detail: "[system.not-sent] No input sent. Target, focus, permission, idle or safety check failed. Stop; inspect the approved window before any new action.".into(),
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
    pub delta: (i32, i32),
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
            code: 0,
            flags: 0,
            text: &[],
        }
    }

    pub(crate) fn keyboard(&self) -> bool {
        matches!(self.kind, Kind::KeyDown | Kind::KeyUp)
    }
}

/// The test sink and macOS share timing, admission, frame checks, hold
/// lifetime and event construction. Only the native driver can post.
pub(crate) trait Driver: DesktopBackend {
    fn warn(&self) -> bool;
    fn quiet(&self) -> bool;
    fn activate(&self, input: &SystemInput<'_>) -> bool;
    fn check_point(&self, input: &SystemInput<'_>, point: Point) -> bool;
    fn submit(&self, input: &SystemInput<'_>, event: Event<'_>, cleanup: bool) -> bool;
}

struct Sequence<'a, D: Driver> {
    driver: &'a D,
    input: &'a SystemInput<'a>,
    started: Instant,
    sent: bool,
    release: Option<Event<'static>>,
}

impl<D: Driver> Drop for Sequence<'_, D> {
    fn drop(&mut self) {
        if let Some(up) = self.release.take() {
            // Never move to the intended destination on abort.
            self.driver.submit(self.input, up, true);
        }
    }
}

impl<D: Driver> Sequence<'_, D> {
    fn valid(&self) -> bool {
        let r = self.input;
        !r.cancel.is_cancelled()
            && self.started.elapsed() < Duration::from_secs(8)
            && r.frame.observed.elapsed() < Duration::from_secs(45)
            && (r.authorized)()
            && self
                .driver
                .system_environment(r.window)
                .is_some_and(|mut now| {
                    // A pointer down can legitimately move the insertion point.
                    // Keyboard delivery, on the other hand, pins the receiver.
                    if !matches!(
                        r.action,
                        DesktopAction::TypeText { .. } | DesktopAction::Hotkey { .. }
                    ) {
                        now.receiver = r.frame.environment.receiver;
                    }
                    now == r.frame.environment
                })
    }

    fn send(&mut self, event: Event<'_>) -> DesktopResult<()> {
        if !self.valid() || !self.driver.submit(self.input, event, false) {
            return Err(refused());
        }
        self.sent = true;
        match event.kind {
            Kind::Down | Kind::Drag => self.release = Some(Event::at(Kind::Up, event.point)),
            Kind::KeyDown => {
                self.release = Some(Event {
                    kind: Kind::KeyUp,
                    flags: 0,
                    text: &[],
                    ..event
                })
            }
            Kind::KeyUp | Kind::Up => self.release = None,
            _ => {}
        }
        Ok(())
    }

    fn pair(&mut self, down: Event<'_>) -> DesktopResult<()> {
        self.send(down)?;
        let up = self.release.ok_or_else(refused)?;
        self.send(up)
    }

    fn run(&mut self) -> DesktopResult<SystemResult> {
        let r = self.input;
        let win = r.window;
        let env = r.frame.environment;
        let image = &r.frame.image;
        let space = image.coordinate_space;
        let key = matches!(
            r.action,
            DesktopAction::TypeText { .. } | DesktopAction::Hotkey { .. }
        );
        let safe = |x, y| {
            let point = Point::new(x, y);
            let image_point = space.screen_to_image(x, y);
            point.is_finite()
                && image_point.is_finite()
                && win.bounds.contains_point(point)
                && (0.0..space.image_width as f64).contains(&image_point.x)
                && (0.0..space.image_height as f64).contains(&image_point.y)
                && self.driver.check_point(r, point)
        };
        if !eligible(r.action)
            || env.process == 0
            || env.layout == 0
            || env.front == 0
            || env.focused_window == 0
            || !win.is_on_screen
            || win.layer != 0
            || image.window_id != Some(win.window_id)
            || image.display_id != win.display_id
            || space.backing_scale != win.backing_scale
            || image.bytes.is_empty()
            || r.frame.request.target
                != (ScreenshotTarget::Window {
                    window_id: win.window_id,
                })
            || r.frame.request.include_cursor
            || !self.valid()
            || !match r.action {
                DesktopAction::Click { x, y, .. }
                | DesktopAction::MoveMouse { x, y }
                | DesktopAction::Scroll { x, y, .. } => safe(*x, *y),
                DesktopAction::Drag {
                    from_x,
                    from_y,
                    to_x,
                    to_y,
                    ..
                } => safe(*from_x, *from_y) && safe(*to_x, *to_y),
                _ => {
                    key && env.front == win.pid
                        && env.focused_window == win.window_id
                        && env.receiver != 0
                }
            }
            || !self.driver.warn()
        {
            return Err(refused());
        }
        let warned = Instant::now();
        loop {
            if !self.valid() || warned.elapsed() > Duration::from_secs(2) {
                return Err(refused());
            }
            if warned.elapsed() >= Duration::from_millis(350) && self.driver.quiet() {
                break;
            }
            if r.cancel.wait_timeout(Duration::from_millis(25)) {
                return Err(refused());
            }
        }
        // Never type into a newly activated or unverified receiver. Do not
        // change key windows within an already active application.
        if env.front != win.pid {
            if key || !self.valid() || !self.driver.activate(r) {
                return Err(refused());
            }
            return Ok(SystemResult::Reobserve);
        }
        if env.focused_window != win.window_id || (key && env.receiver == 0) {
            return Err(refused());
        }
        // Recreate the exact approved crop, scale and encoding, in memory.
        // No display stream or screen-wide capture. A changed image is not
        // proof of effect; ask for localization, never translate old points.
        let fresh = approved_operation(r.cancel, Some(win), None, || {
            self.driver.capture_screenshot(&r.frame.request, r.policy)
        })
        .map_err(|_| refused())?;
        if !self.valid()
            || fresh.window_id != image.window_id
            || fresh.display_id != image.display_id
            || fresh.coordinate_space != space
            || fresh.format != image.format
        {
            return Err(refused());
        }
        if fresh.bytes != image.bytes {
            return Ok(SystemResult::Reobserve);
        }
        match r.action {
            DesktopAction::Click { x, y, .. } => {
                self.pair(Event::at(Kind::Down, Point::new(*x, *y)))?;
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
                duration_ms,
                ..
            } => {
                let steps = duration_ms.div_ceil(20).clamp(8, 64);
                self.send(Event::at(Kind::Down, Point::new(*from_x, *from_y)))?;
                let held = Instant::now();
                for i in 1..=steps {
                    let delay = Duration::from_millis(duration_ms * i / steps)
                        .saturating_sub(held.elapsed());
                    if r.cancel.wait_timeout(delay) {
                        return Err(refused());
                    }
                    let t = i as f64 / steps as f64;
                    self.send(Event::at(
                        Kind::Drag,
                        Point::new(from_x + (to_x - from_x) * t, from_y + (to_y - from_y) * t),
                    ))?;
                }
                self.send(self.release.ok_or_else(refused)?)?;
            }
            DesktopAction::TypeText { text, .. } => {
                for chunk in chunk_utf16_for_cgevent(text, UNICODE_CHUNK_UTF16_UNITS) {
                    self.pair(Event {
                        text: &chunk,
                        ..Event::at(Kind::KeyDown, Point::new(0., 0.))
                    })?;
                }
            }
            DesktopAction::Hotkey { spec } => {
                self.pair(Event {
                    code: spec.virtual_key_code().ok_or_else(refused)?,
                    flags: spec.modifier_flags(),
                    ..Event::at(Kind::KeyDown, Point::new(0., 0.))
                })?;
            }
            _ => return Err(refused()),
        }
        Ok(SystemResult::Dispatched)
    }
}

fn eligible(action: &DesktopAction) -> bool {
    if validate_action(action).is_err() {
        return false;
    }
    match action {
        DesktopAction::Click {
            clicks: 1,
            button: MouseButton::Left,
            ..
        }
        | DesktopAction::Drag {
            button: MouseButton::Left,
            ..
        }
        | DesktopAction::Scroll { .. }
        | DesktopAction::MoveMouse { .. } => true,
        DesktopAction::TypeText { text, .. } => {
            !text.is_empty() && text.len() <= 4096 && !text.chars().any(char::is_control)
        }
        DesktopAction::Hotkey { spec } => matches!(
            (spec.modifiers.as_slice(), spec.virtual_key_code()),
            ([], Some(36 | 48 | 49 | 51 | 123..=126))
                | ([KeyModifier::Shift], Some(48 | 123..=126))
                | ([KeyModifier::Command], Some(0)) // Select all in a verified editor.
        ),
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
        release: None,
    };
    match seq.run() {
        Err(_) if seq.sent => Ok(SystemResult::Interrupted),
        result => result,
    }
}
