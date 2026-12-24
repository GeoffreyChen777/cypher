//! Layer 1 session memory pool: tiered idle limits, RAM-sized warm-pool LRU
//! cap, and OS memory-pressure eviction watcher.
//!
//! Pure classification, RAM sizing, env parsing, and Linux PSI/meminfo helpers
//! live here so they are exhaustively unit-tested without touching process
//! environment or waiting on real OS pressure events.

use std::sync::Arc;
use std::time::{Duration, Instant};

use cypher_proto::{BotThread, Chat};

/// One gibibyte in bytes.
pub const GIB: u64 = 1024 * 1024 * 1024;

/// Default idle grace for background / ephemeral runs: routines, routine
/// sessions, plan work threads, peer threads, memory/topic passes, and ALL
/// runtime subagent child chats (Pi, Antigravity, Native Claude).
pub const DEFAULT_IDLE_BACKGROUND: Duration = Duration::from_secs(20);

/// Default idle grace for unfocused ordinary chats & non-focused open
/// workspace topics.
pub const DEFAULT_IDLE_UNFOCUSED: Duration = Duration::from_secs(3 * 60);

/// Default idle grace for the active / focused user-facing chat.
pub const DEFAULT_IDLE_FOCUSED: Duration = Duration::from_secs(12 * 60);

/// Minimum spacing between OS-triggered memory-pressure eviction passes.
pub const MEMORY_PRESSURE_DEBOUNCE: Duration = Duration::from_secs(5);

/// Linux PSI `some avg10` threshold (%) treated as elevated memory pressure.
pub const LINUX_PSI_SOME_AVG10_THRESHOLD: f64 = 25.0;

/// Linux PSI `full avg10` threshold (%) treated as elevated memory pressure.
pub const LINUX_PSI_FULL_AVG10_THRESHOLD: f64 = 5.0;

/// Linux `/proc/meminfo` `MemAvailable / MemTotal` threshold treated as
/// elevated memory pressure when PSI is unavailable.
pub const LINUX_MEMINFO_AVAIL_RATIO_THRESHOLD: f64 = 0.10;

/// Optional engine-level background activity hook (`chat_id -> active`).
/// Returning `true` exempts the chat's parked run from idle, LRU, and
/// memory-pressure eviction.
pub type BackgroundActivityHook = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Idle timeout tier for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleTier {
    /// Background / ephemeral sessions (20s default).
    Background,
    /// Unfocused ordinary chats & non-focused open workspace topics (3m default).
    Unfocused,
    /// Currently focused user-facing chat (12m default).
    Focused,
}

/// Configured idle limits per tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleLimits {
    pub background: Duration,
    pub unfocused: Duration,
    pub focused: Duration,
}

impl Default for IdleLimits {
    fn default() -> Self {
        Self {
            background: DEFAULT_IDLE_BACKGROUND,
            unfocused: DEFAULT_IDLE_UNFOCUSED,
            focused: DEFAULT_IDLE_FOCUSED,
        }
    }
}

impl IdleLimits {
    /// Read tier limits from `CYPHER_IDLE_BACKGROUND_SECS`,
    /// `CYPHER_IDLE_UNFOCUSED_SECS`, and `CYPHER_IDLE_FOCUSED_SECS`, falling
    /// back to the defaults when unset or unparseable.
    pub fn from_env() -> Self {
        Self::from_env_with(cypher_env::var)
    }

    pub fn from_env_with(get: impl Fn(&str) -> Option<String>) -> Self {
        let secs = |suffix: &str, default: Duration| -> Duration {
            get(suffix)
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(Duration::from_secs)
                .unwrap_or(default)
        };
        Self {
            background: secs("IDLE_BACKGROUND_SECS", DEFAULT_IDLE_BACKGROUND),
            unfocused: secs("IDLE_UNFOCUSED_SECS", DEFAULT_IDLE_UNFOCUSED),
            focused: secs("IDLE_FOCUSED_SECS", DEFAULT_IDLE_FOCUSED),
        }
    }

    /// The idle grace duration for `tier`.
    pub const fn for_tier(self, tier: IdleTier) -> Duration {
        match tier {
            IdleTier::Background => self.background,
            IdleTier::Unfocused => self.unfocused,
            IdleTier::Focused => self.focused,
        }
    }
}

/// Whether `chat` belongs to the background/ephemeral tier (20s default) and
/// must NEVER steal user focus:
/// - ALL subagent child chats (`chat.is_child()`, across Pi, Antigravity, and
///   Native Claude).
/// - Memory consolidation passes and topic summary close passes
///   (`chat.is_memory_pass()` or `is_pass`).
/// - Hidden / non-owner workspace threads: `BotThread::Routine`,
///   `BotThread::RoutineSession`, `BotThread::Work`, `BotThread::Peer`,
///   `BotThread::Segment`, `BotThread::Unknown`, or any non-owner `BotThread::Main`.
pub fn is_background_chat(chat: &Chat, is_pass: bool) -> bool {
    if is_pass || chat.is_child() || chat.is_memory_pass() {
        return true;
    }
    let Some(marker) = chat.bot.as_ref() else {
        return false;
    };
    match &marker.thread {
        BotThread::Main => !marker.is_owner_chat(),
        BotThread::Routine { .. }
        | BotThread::RoutineSession { .. }
        | BotThread::Work { .. }
        | BotThread::Peer { .. }
        | BotThread::Segment
        | BotThread::Unknown => true,
    }
}

/// Classify a chat into its [`IdleTier`].
pub fn classify_chat(chat: Option<&Chat>, is_pass: bool, is_focused: bool) -> IdleTier {
    if is_pass || chat.is_some_and(|c| is_background_chat(c, false)) {
        IdleTier::Background
    } else if is_focused {
        IdleTier::Focused
    } else {
        IdleTier::Unfocused
    }
}

/// Pure RAM-to-warm-pool cap mapping:
/// - `<= 8 GiB` -> 2 parked sessions
/// - `<= 16 GiB` -> 4 parked sessions
/// - `> 16 GiB` -> 6 parked sessions
pub const fn max_parked_for_ram_bytes(total_bytes: u64) -> usize {
    if total_bytes <= 8 * GIB {
        2
    } else if total_bytes <= 16 * GIB {
        4
    } else {
        6
    }
}

/// Parse `MemTotal:` from Linux `/proc/meminfo` text into bytes.
pub fn parse_proc_meminfo_total_bytes(text: &str) -> Option<u64> {
    parse_proc_meminfo_field_bytes(text, "MemTotal:")
}

fn parse_proc_meminfo_field_bytes(text: &str, prefix: &str) -> Option<u64> {
    for line in text.lines() {
        let Some(rest) = line.strip_prefix(prefix) else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let value: u64 = parts.next()?.parse().ok()?;
        let unit = parts.next().unwrap_or("kB");
        let mult: u64 = match unit {
            "B" | "b" => 1,
            "kB" | "KB" | "KiB" => 1024,
            "mB" | "MB" | "MiB" => 1024 * 1024,
            "gB" | "GB" | "GiB" => 1024 * 1024 * 1024,
            _ => 1024,
        };
        return value.checked_mul(mult);
    }
    None
}

/// Total physical RAM of this machine in bytes, or `None` if unavailable.
#[cfg(target_os = "macos")]
pub fn system_ram_bytes() -> Option<u64> {
    let name = c"hw.memsize";
    let mut size: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: `sysctlbyname` writes at most `len` bytes into `size` for `hw.memsize`.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut size as *mut u64).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && len == std::mem::size_of::<u64>() && size > 0).then_some(size)
}

#[cfg(target_os = "linux")]
pub fn system_ram_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    parse_proc_meminfo_total_bytes(&text).filter(|&b| b > 0)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn system_ram_bytes() -> Option<u64> {
    None
}

/// Auto-sized default parked-session cap from this machine's physical RAM
/// (falls back conservatively to 2 if physical RAM cannot be read).
pub fn default_max_parked_sessions() -> usize {
    system_ram_bytes().map_or(2, max_parked_for_ram_bytes)
}

/// Effective parked-session warm-pool cap: `CYPHER_MAX_PARKED_SESSIONS` when
/// set and valid (including `0` to reap immediately on park), else the
/// RAM-sized default.
pub fn max_parked_sessions_from_env() -> usize {
    max_parked_sessions_from_env_with(cypher_env::var, system_ram_bytes())
}

pub fn max_parked_sessions_from_env_with(
    get: impl Fn(&str) -> Option<String>,
    ram_bytes: Option<u64>,
) -> usize {
    if let Some(parsed) = get("MAX_PARKED_SESSIONS").and_then(|v| v.trim().parse::<usize>().ok()) {
        return parsed;
    }
    ram_bytes.map_or(2, max_parked_for_ram_bytes)
}

/// Parse Linux `/proc/pressure/memory` (PSI) `avg10` percentages as
/// `(some_avg10, full_avg10)`. Returns `None` if neither line yields a valid
/// `avg10=` value.
pub fn parse_proc_pressure_memory_avg10(text: &str) -> Option<(f64, f64)> {
    let mut some: Option<f64> = None;
    let mut full: Option<f64> = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let kind = parts.next();
        let avg10 = parts
            .find_map(|tok| tok.strip_prefix("avg10="))
            .and_then(|val| val.parse::<f64>().ok())
            .filter(|val| val.is_finite() && *val >= 0.0);
        match (kind, avg10) {
            (Some("some"), Some(v)) => some = Some(v),
            (Some("full"), Some(v)) => full = Some(v),
            _ => {}
        }
    }
    if some.is_none() && full.is_none() {
        return None;
    }
    Some((some.unwrap_or(0.0), full.unwrap_or(0.0)))
}

/// Parse Linux `/proc/meminfo` available-memory ratio (`MemAvailable / MemTotal`).
pub fn parse_proc_meminfo_avail_ratio(text: &str) -> Option<f64> {
    let total = parse_proc_meminfo_field_bytes(text, "MemTotal:").filter(|&b| b > 0)?;
    let avail = parse_proc_meminfo_field_bytes(text, "MemAvailable:")?;
    Some((avail as f64) / (total as f64))
}

/// Decide whether Linux memory stats indicate elevated memory pressure:
/// uses `/proc/pressure/memory` (PSI) when present & parseable, falling back
/// to `/proc/meminfo` available-memory ratio when PSI is unavailable.
pub fn is_linux_memory_pressure(psi: Option<&str>, meminfo: Option<&str>) -> bool {
    if let Some((some_avg10, full_avg10)) = psi.and_then(parse_proc_pressure_memory_avg10) {
        return full_avg10 >= LINUX_PSI_FULL_AVG10_THRESHOLD
            || some_avg10 >= LINUX_PSI_SOME_AVG10_THRESHOLD;
    }
    if let Some(ratio) = meminfo.and_then(parse_proc_meminfo_avail_ratio) {
        return ratio <= LINUX_MEMINFO_AVAIL_RATIO_THRESHOLD;
    }
    false
}

/// Debouncer for OS-driven memory-pressure triggers.
#[derive(Debug)]
pub struct PressureDebouncer {
    window: Duration,
    last: Option<Instant>,
}

impl PressureDebouncer {
    pub fn new(window: Duration) -> Self {
        Self { window, last: None }
    }

    /// Returns `true` when enough time has elapsed since the previous trigger,
    /// recording `now` as the latest trigger time.
    pub fn should_trigger(&mut self, now: Instant) -> bool {
        if self
            .last
            .is_some_and(|prev| now.saturating_duration_since(prev) < self.window)
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

impl Default for PressureDebouncer {
    fn default() -> Self {
        Self::new(MEMORY_PRESSURE_DEBOUNCE)
    }
}

// ── OS memory-pressure watcher ──────────────────────────────────────────────

/// Lightweight OS memory-pressure watcher. Cancels and releases OS resources
/// cleanly on [`Self::stop`] or `Drop`, with zero busy-spinning.
pub struct MemoryPressureWatcher {
    #[cfg(target_os = "macos")]
    inner: std::sync::Mutex<Option<macos_pressure::Source>>,
    #[cfg(target_os = "linux")]
    cancel: tokio_util::sync::CancellationToken,
}

impl MemoryPressureWatcher {
    /// Start watching OS memory-pressure notifications and invoke
    /// `on_pressure` when Warning/Critical pressure is observed.
    pub fn start(on_pressure: Arc<dyn Fn() + Send + Sync>) -> Self {
        #[cfg(target_os = "macos")]
        {
            let source = macos_pressure::Source::start(on_pressure);
            if source.is_none() {
                tracing::warn!("failed to create macOS memory-pressure dispatch source");
            }
            Self {
                inner: std::sync::Mutex::new(source),
            }
        }
        #[cfg(target_os = "linux")]
        {
            let cancel = tokio_util::sync::CancellationToken::new();
            linux_pressure::spawn(cancel.clone(), on_pressure);
            Self { cancel }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = on_pressure;
            Self {}
        }
    }

    /// Idempotently stop the watcher and release its OS resources.
    pub fn stop(&self) {
        #[cfg(target_os = "macos")]
        {
            let source = crate::util::lock(&self.inner).take();
            drop(source);
        }
        #[cfg(target_os = "linux")]
        {
            self.cancel.cancel();
        }
    }
}

impl Drop for MemoryPressureWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "macos")]
mod macos_pressure {
    use std::ffi::c_void;
    use std::sync::Arc;

    #[repr(C)]
    struct DispatchSourceTypeS {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct DispatchSourceS {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct DispatchQueueS {
        _private: [u8; 0],
    }

    type DispatchSourceTypeT = *const DispatchSourceTypeS;
    type DispatchSourceT = *mut DispatchSourceS;
    type DispatchQueueT = *mut DispatchQueueS;
    type DispatchFunctionT = unsafe extern "C" fn(*mut c_void);

    const DISPATCH_MEMORYPRESSURE_WARN: libc::c_ulong = 0x02;
    const DISPATCH_MEMORYPRESSURE_CRITICAL: libc::c_ulong = 0x04;

    unsafe extern "C" {
        static _dispatch_source_type_memorypressure: DispatchSourceTypeS;
        fn dispatch_queue_create(label: *const libc::c_char, attr: *const c_void)
        -> DispatchQueueT;
        fn dispatch_source_create(
            source_type: DispatchSourceTypeT,
            handle: usize,
            mask: libc::c_ulong,
            queue: DispatchQueueT,
        ) -> DispatchSourceT;
        fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
        fn dispatch_source_set_event_handler_f(
            source: DispatchSourceT,
            handler: Option<DispatchFunctionT>,
        );
        fn dispatch_source_set_cancel_handler_f(
            source: DispatchSourceT,
            handler: Option<DispatchFunctionT>,
        );
        fn dispatch_resume(object: *mut c_void);
        fn dispatch_source_cancel(source: DispatchSourceT);
        fn dispatch_release(object: *mut c_void);
    }

    struct Context {
        on_pressure: Arc<dyn Fn() + Send + Sync>,
    }

    unsafe extern "C" fn on_event(ctx: *mut c_void) {
        if ctx.is_null() {
            return;
        }
        // SAFETY: `ctx` was installed via `Box::into_raw` on this serial queue
        // and is only freed in `on_cancel`, which libdispatch guarantees runs
        // strictly after all event handler invocations complete.
        let context = unsafe { &*(ctx.cast::<Context>()) };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (context.on_pressure)();
        }));
    }

    unsafe extern "C" fn on_cancel(ctx: *mut c_void) {
        if ctx.is_null() {
            return;
        }
        // SAFETY: `on_cancel` runs at most once after the source is cancelled
        // and no event handler can run again; reclaiming the Box frees it once.
        let _ = unsafe { Box::from_raw(ctx.cast::<Context>()) };
    }

    pub(super) struct Source {
        source: DispatchSourceT,
        queue: DispatchQueueT,
    }

    // SAFETY: libdispatch queue/source handles are thread-safe to cancel and
    // release from any thread; `Source` is held behind a `Mutex` in the
    // watcher so `drop` runs at most once.
    unsafe impl Send for Source {}

    impl Source {
        pub(super) fn start(on_pressure: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
            // SAFETY: libSystem dispatch C API calls with validated non-null
            // checks before dereferencing or registering context.
            unsafe {
                let queue =
                    dispatch_queue_create(c"ai.cypher.memory-pressure".as_ptr(), std::ptr::null());
                if queue.is_null() {
                    return None;
                }
                let mask = DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL;
                let source = dispatch_source_create(
                    std::ptr::addr_of!(_dispatch_source_type_memorypressure),
                    0,
                    mask,
                    queue,
                );
                if source.is_null() {
                    dispatch_release(queue.cast());
                    return None;
                }
                let ctx = Box::into_raw(Box::new(Context { on_pressure })).cast::<c_void>();
                dispatch_set_context(source.cast(), ctx);
                dispatch_source_set_event_handler_f(source, Some(on_event));
                dispatch_source_set_cancel_handler_f(source, Some(on_cancel));
                // Resumed before returning so Drop's cancel+release never hits
                // an inactive/suspended source.
                dispatch_resume(source.cast());
                Some(Self { source, queue })
            }
        }
    }

    impl Drop for Source {
        fn drop(&mut self) {
            // SAFETY: `source` was resumed at creation and is cancelled once
            // before release; `on_cancel` owns freeing `Context`, and
            // libdispatch retains both objects until `on_cancel` finishes.
            unsafe {
                dispatch_source_cancel(self.source);
                dispatch_release(self.source.cast());
                dispatch_release(self.queue.cast());
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_pressure {
    use std::sync::Arc;
    use std::time::Duration;

    use tokio_util::sync::CancellationToken;

    use super::is_linux_memory_pressure;

    const POLL_INTERVAL: Duration = Duration::from_secs(5);

    pub(super) fn spawn(cancel: CancellationToken, on_pressure: Arc<dyn Fn() + Send + Sync>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            let mut interval = tokio::time::interval(POLL_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip the immediate boot tick.
            interval.tick().await;
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = interval.tick() => {}
                }
                let psi = std::fs::read_to_string("/proc/pressure/memory").ok();
                let meminfo = if psi.is_none() {
                    std::fs::read_to_string("/proc/meminfo").ok()
                } else {
                    None
                };
                if is_linux_memory_pressure(psi.as_deref(), meminfo.as_deref()) {
                    on_pressure();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cypher_proto::{
        BotChat, BotOrigin, ChildAgentProfile, ChildChat, MemoryChat, MemoryScope, SubagentRunMode,
    };

    fn blank_chat(id: &str) -> Chat {
        let now = chrono::Utc::now();
        Chat {
            id: id.into(),
            device_id: "dev-1".into(),
            title: None,
            archived: false,
            pinned: false,
            cwd: Some("/tmp".into()),
            branch: None,
            checkout_id: None,
            config: None,
            last_message_preview: None,
            last_message_at: None,
            created_at: now,
            harness_session_id: None,
            harness_session_cwd: None,
            space_id: None,
            last_seen_at: None,
            room_gen: Some(2),
            child: None,
            bot: None,
            memory: None,
            runtime: None,
            started_by: None,
            encryption: None,
        }
    }

    #[test]
    fn classify_all_chat_variants() {
        // Ordinary chat: unfocused vs focused.
        let ordinary = blank_chat("c-ord");
        assert!(!is_background_chat(&ordinary, false));
        assert_eq!(
            classify_chat(Some(&ordinary), false, false),
            IdleTier::Unfocused
        );
        assert_eq!(
            classify_chat(Some(&ordinary), false, true),
            IdleTier::Focused
        );

        // Open workspace topic / main owner chat: unfocused vs focused.
        let mut ws_main = blank_chat("c-ws-main");
        ws_main.bot = Some(BotChat::owner("bot-1"));
        assert!(!is_background_chat(&ws_main, false));
        assert_eq!(
            classify_chat(Some(&ws_main), false, false),
            IdleTier::Unfocused
        );
        assert_eq!(
            classify_chat(Some(&ws_main), false, true),
            IdleTier::Focused
        );

        // Non-owner Main thread: background.
        let mut odd_main = blank_chat("c-odd-main");
        odd_main.bot = Some(BotChat::thread("bot-1", BotOrigin::Peer, BotThread::Main));
        assert!(is_background_chat(&odd_main, false));
        assert_eq!(
            classify_chat(Some(&odd_main), false, true),
            IdleTier::Background
        );

        // Every hidden BotThread variant: always Background even if focused=true.
        for thread in [
            BotThread::Routine {
                routine_id: "r1".into(),
            },
            BotThread::RoutineSession {
                routine_id: "r2".into(),
            },
            BotThread::Work {
                work_id: "w1".into(),
            },
            BotThread::Peer {
                connection_id: "p1".into(),
            },
            BotThread::Segment,
            BotThread::Unknown,
        ] {
            let mut chat = blank_chat("c-bot");
            chat.bot = Some(BotChat::thread("bot-1", BotOrigin::Owner, thread.clone()));
            assert!(is_background_chat(&chat, false), "{thread:?}");
            assert_eq!(
                classify_chat(Some(&chat), false, true),
                IdleTier::Background,
                "{thread:?}"
            );
        }

        // Memory consolidation pass.
        let mut mem_pass = blank_chat("c-mem");
        mem_pass.memory = Some(MemoryChat {
            store_id: "s1".into(),
            scope: MemoryScope::You,
            pass_id: "p1".into(),
            topic: None,
        });
        assert!(is_background_chat(&mem_pass, false));
        assert_eq!(
            classify_chat(Some(&mem_pass), false, true),
            IdleTier::Background
        );

        // Topic summary pass (`Chat.memory` with `topic: Some(...)`).
        let mut topic_pass = blank_chat("c-topic-pass");
        topic_pass.memory = Some(MemoryChat {
            store_id: "s1".into(),
            scope: MemoryScope::Workspace {
                bot_id: "bot-1".into(),
            },
            pass_id: "p2".into(),
            topic: Some("seg-1".into()),
        });
        assert!(is_background_chat(&topic_pass, false));
        assert_eq!(
            classify_chat(Some(&topic_pass), false, true),
            IdleTier::Background
        );

        // Subagent child chat (independent of runtime).
        let mut child = blank_chat("c-child");
        child.child = Some(ChildChat {
            parent_chat_id: "c-parent".into(),
            parent_run_id: "run-1".into(),
            agent: "reviewer".into(),
            task: "review".into(),
            mode: SubagentRunMode::Async,
            tool_call_id: None,
            profile: ChildAgentProfile {
                read_only: true,
                system_prompt: String::new(),
                tools: Vec::new(),
                model: None,
                thinking: None,
            },
        });
        assert!(is_background_chat(&child, false));
        assert_eq!(
            classify_chat(Some(&child), false, true),
            IdleTier::Background
        );

        // Explicit `is_pass = true` override (even without row).
        assert_eq!(classify_chat(None, true, true), IdleTier::Background);
        // Temporary / missing-row chat (e.g. Side Chat): follows focus.
        assert_eq!(classify_chat(None, false, false), IdleTier::Unfocused);
        assert_eq!(classify_chat(None, false, true), IdleTier::Focused);
    }

    #[test]
    fn idle_limits_defaults_and_env_overrides() {
        let defaults = IdleLimits::from_env_with(|_| None);
        assert_eq!(defaults.background, Duration::from_secs(20));
        assert_eq!(defaults.unfocused, Duration::from_secs(180));
        assert_eq!(defaults.focused, Duration::from_secs(720));

        let custom = IdleLimits::from_env_with(|k| match k {
            "IDLE_BACKGROUND_SECS" => Some("5".into()),
            "IDLE_UNFOCUSED_SECS" => Some("45".into()),
            "IDLE_FOCUSED_SECS" => Some("300".into()),
            _ => None,
        });
        assert_eq!(
            custom.for_tier(IdleTier::Background),
            Duration::from_secs(5)
        );
        assert_eq!(
            custom.for_tier(IdleTier::Unfocused),
            Duration::from_secs(45)
        );
        assert_eq!(custom.for_tier(IdleTier::Focused), Duration::from_secs(300));

        // Invalid values fall back to defaults cleanly.
        let invalid = IdleLimits::from_env_with(|_| Some("not-a-number".into()));
        assert_eq!(invalid, IdleLimits::default());
    }

    #[test]
    fn ram_to_cap_tiers_and_env_override() {
        assert_eq!(max_parked_for_ram_bytes(0), 2);
        assert_eq!(max_parked_for_ram_bytes(4 * GIB), 2);
        assert_eq!(max_parked_for_ram_bytes(8 * GIB), 2);
        assert_eq!(max_parked_for_ram_bytes(8 * GIB + 1), 4);
        assert_eq!(max_parked_for_ram_bytes(12 * GIB), 4);
        assert_eq!(max_parked_for_ram_bytes(16 * GIB), 4);
        assert_eq!(max_parked_for_ram_bytes(16 * GIB + 1), 6);
        assert_eq!(max_parked_for_ram_bytes(32 * GIB), 6);
        assert_eq!(max_parked_for_ram_bytes(128 * GIB), 6);

        // Env override takes precedence, including 0 (reap immediately on park).
        assert_eq!(
            max_parked_sessions_from_env_with(
                |k| (k == "MAX_PARKED_SESSIONS").then(|| "0".into()),
                Some(64 * GIB)
            ),
            0
        );
        assert_eq!(
            max_parked_sessions_from_env_with(
                |k| (k == "MAX_PARKED_SESSIONS").then(|| "9".into()),
                Some(8 * GIB)
            ),
            9
        );
        // Unset or invalid uses RAM tier (or conservative 2 if RAM unknown).
        assert_eq!(
            max_parked_sessions_from_env_with(|_| None, Some(16 * GIB)),
            4
        );
        assert_eq!(
            max_parked_sessions_from_env_with(|_| Some("bad".into()), Some(32 * GIB)),
            6
        );
        assert_eq!(max_parked_sessions_from_env_with(|_| None, None), 2);
    }

    #[test]
    fn system_ram_and_linux_parsers() {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert!(
            system_ram_bytes().is_some_and(|bytes| bytes >= GIB),
            "system_ram_bytes should detect physical memory"
        );

        let meminfo_16g = "MemTotal:       16777216 kB\nMemFree:         2000000 kB\nMemAvailable:    8388608 kB\n";
        assert_eq!(parse_proc_meminfo_total_bytes(meminfo_16g), Some(16 * GIB));
        let ratio = parse_proc_meminfo_avail_ratio(meminfo_16g).unwrap();
        assert!((ratio - 0.5).abs() < 1e-6);

        let psi_calm = "some avg10=1.25 avg60=0.50 avg300=0.10 total=100\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(
            parse_proc_pressure_memory_avg10(psi_calm),
            Some((1.25, 0.0))
        );
        assert!(!is_linux_memory_pressure(Some(psi_calm), Some(meminfo_16g)));

        let psi_full_high = "some avg10=10.00 avg60=2.00 avg300=0.50 total=100\nfull avg10=5.50 avg60=1.00 avg300=0.10 total=20\n";
        assert!(is_linux_memory_pressure(
            Some(psi_full_high),
            Some(meminfo_16g)
        ));

        let psi_some_high = "some avg10=30.00 avg60=5.00 avg300=1.00 total=100\nfull avg10=1.00 avg60=0.00 avg300=0.00 total=5\n";
        assert!(is_linux_memory_pressure(
            Some(psi_some_high),
            Some(meminfo_16g)
        ));

        // PSI unavailable -> fallback to /proc/meminfo available-memory ratio.
        let meminfo_low = "MemTotal:       8388608 kB\nMemAvailable:    600000 kB\n";
        assert!(is_linux_memory_pressure(None, Some(meminfo_low)));
        assert!(!is_linux_memory_pressure(None, Some(meminfo_16g)));
        assert!(!is_linux_memory_pressure(None, None));
    }

    #[test]
    fn pressure_debouncer_enforces_window() {
        let mut debouncer = PressureDebouncer::new(Duration::from_secs(5));
        let t0 = Instant::now();
        assert!(debouncer.should_trigger(t0));
        assert!(!debouncer.should_trigger(t0 + Duration::from_secs(1)));
        assert!(!debouncer.should_trigger(t0 + Duration::from_secs(4)));
        assert!(debouncer.should_trigger(t0 + Duration::from_secs(5)));
        assert!(!debouncer.should_trigger(t0 + Duration::from_secs(9)));
        assert!(debouncer.should_trigger(t0 + Duration::from_secs(10)));
    }

    #[test]
    fn memory_pressure_watcher_starts_and_stops_cleanly() {
        for _ in 0..3 {
            let watcher = MemoryPressureWatcher::start(Arc::new(|| {}));
            watcher.stop();
            // Idempotent second stop and drop.
            watcher.stop();
            drop(watcher);
        }
    }
}
