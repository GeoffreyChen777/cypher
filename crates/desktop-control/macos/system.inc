// Included only in bridge.m. The non-activating search probe excludes this
// entire driver at compile time. No generic event handle crosses the FFI.
typedef struct {
    uint64_t process, layout, activity, receiver;
    uint32_t front, focused_window;
} SystemEnvironment;

typedef struct {
    uint32_t kind;
    double x, y;
    int32_t dx, dy;
    uint32_t button;      // 0 = Left, 1 = Right, 2 = Middle
    uint32_t click_state; // 1..=3 (0 for cleanup release)
    uint16_t code;
    uint64_t flags;
    const uint16_t *text;
    size_t units;
} SystemEvent;

enum { SysMove, SysDown, SysDrag, SysUp, SysScroll, SysKeyDown, SysKeyUp };
enum { SysActivateFailed = 0, SysActivateUnchanged = 1, SysActivateGeometryChanged = 2 };

static CGMouseButton cg_mouse_button_for(uint32_t button) {
    switch (button) {
        case CYPHER_DC_MOUSE_RIGHT: return kCGMouseButtonRight;
        case CYPHER_DC_MOUSE_MIDDLE: return kCGMouseButtonCenter;
        default: return kCGMouseButtonLeft;
    }
}

static CGEventType cg_mouse_event_type_for(uint32_t kind, uint32_t button) {
    if (kind == SysMove) return kCGEventMouseMoved;
    switch (button) {
        case CYPHER_DC_MOUSE_RIGHT:
            if (kind == SysDown) return kCGEventRightMouseDown;
            if (kind == SysDrag) return kCGEventRightMouseDragged;
            return kCGEventRightMouseUp;
        case CYPHER_DC_MOUSE_MIDDLE:
            if (kind == SysDown) return kCGEventOtherMouseDown;
            if (kind == SysDrag) return kCGEventOtherMouseDragged;
            return kCGEventOtherMouseUp;
        default:
            if (kind == SysDown) return kCGEventLeftMouseDown;
            if (kind == SysDrag) return kCGEventLeftMouseDragged;
            return kCGEventLeftMouseUp;
    }
}

// Separate construction from posting: the offline sink below has no post,
// activation, cursor, screen, AX or permission calls.
static CGEventRef new_system_event(SystemEvent e) {
    // Mouse down/drag/up must share the login session's button table
    // (CGEventSource.h); a private source per event would discard held button
    // state on release. Keyboard events prefer a private source so synthetic
    // modifier flags (e.g. Cmd+F) stay isolated from HID modifier state; fall
    // back to CombinedSessionState in headless/sandboxed test environments
    // where WindowServer cannot allocate a private source ID.
    CGEventSourceRef source = (e.kind >= SysKeyDown)
        ? CGEventSourceCreate(kCGEventSourceStatePrivate)
        : NULL;
    if (!source) {
        source = CGEventSourceCreate(kCGEventSourceStateCombinedSessionState);
    }
    if (!source) return NULL;
    CGEventSourceSetLocalEventsSuppressionInterval(source, 0);
    CGEventSourceSetLocalEventsFilterDuringSuppressionState(
        source, kCGEventFilterMaskPermitAllEvents, kCGEventSuppressionStateSuppressionInterval);
    CGEventSourceSetLocalEventsFilterDuringSuppressionState(
        source, kCGEventFilterMaskPermitAllEvents, kCGEventSuppressionStateRemoteMouseDrag);
    CGPoint pt = CGPointMake(e.x, e.y);
    CGEventRef ev = NULL;
    if (e.kind <= SysUp) {
        CGMouseButton btn = cg_mouse_button_for(e.button);
        CGEventType type = cg_mouse_event_type_for(e.kind, e.button);
        ev = CGEventCreateMouseEvent(source, type, pt, btn);
        if (ev && e.kind != SysMove) {
            int64_t clicks = (int64_t)(e.click_state > 3 ? 3 : e.click_state);
            CGEventSetIntegerValueField(ev, kCGMouseEventClickState, clicks);
            CGEventSetIntegerValueField(ev, kCGMouseEventButtonNumber, (int64_t)e.button);
            CGEventSetDoubleValueField(ev, kCGMouseEventPressure, e.kind == SysUp ? 0.0 : 1.0);
        }
    } else if (e.kind == SysScroll) {
        ev = CGEventCreateScrollWheelEvent(source, kCGScrollEventUnitPixel, 2, e.dy, e.dx);
        if (ev) CGEventSetLocation(ev, pt);
    } else if ((e.kind == SysKeyDown || e.kind == SysKeyUp) && e.units <= 20) {
        ev = CGEventCreateKeyboardEvent(source, e.code, e.kind == SysKeyDown);
        if (ev && e.units) CGEventKeyboardSetUnicodeString(ev, e.units, e.text);
    }
    CFRelease(source);
    if (ev) {
        CGEventSetFlags(ev, e.flags);
        CGEventSetIntegerValueField(ev, kCGEventSourceUserData, CYPHER_DC_SYNTHETIC_EVENT_TAG);
    }
    return ev;
}

bool cypher_dc_check_constructed_event(SystemEvent e) {
    @autoreleasepool {
        CGEventRef ev = new_system_event(e);
        if (!ev) return false;
        CGEventType expectedType = (e.kind <= SysUp)
            ? cg_mouse_event_type_for(e.kind, e.button)
            : (e.kind == SysScroll ? kCGEventScrollWheel
               : (e.kind == SysKeyDown ? kCGEventKeyDown : kCGEventKeyUp));
        BOOL valid = e.kind <= SysKeyUp && CGEventGetType(ev) == expectedType &&
            CGEventGetIntegerValueField(ev, kCGEventSourceUserData) == CYPHER_DC_SYNTHETIC_EVENT_TAG &&
            CGEventGetFlags(ev) == e.flags;
        if (e.kind < SysKeyDown) {
            valid &= CGPointEqualToPoint(CGEventGetLocation(ev), CGPointMake(e.x, e.y));
            if (e.kind == SysScroll) {
                valid &= CGEventGetIntegerValueField(ev, kCGScrollWheelEventPointDeltaAxis1) == e.dy &&
                         CGEventGetIntegerValueField(ev, kCGScrollWheelEventPointDeltaAxis2) == e.dx;
            } else if (e.kind != SysMove) {
                int64_t expectedClicks = (int64_t)(e.click_state > 3 ? 3 : e.click_state);
                valid &= CGEventGetIntegerValueField(ev, kCGMouseEventClickState) == expectedClicks &&
                         CGEventGetIntegerValueField(ev, kCGMouseEventButtonNumber) == (int64_t)e.button;
            }
        } else {
            valid &= CGEventGetIntegerValueField(ev, kCGKeyboardEventKeycode) == e.code;
            if (e.units) {
                UniChar text[20];
                UniCharCount n = 0;
                CGEventKeyboardGetUnicodeString(ev, 20, &n, text);
                valid &= n == e.units && !memcmp(text, e.text, n * sizeof(UniChar));
            }
        }
        CFRelease(ev);
        return valid;
    }
}

static BOOL session_ready(void) {
    NSDictionary *session = CFBridgingRelease(CGSessionCopyCurrentDictionary());
    typedef Boolean (*SecureInputFn)(void);
    SecureInputFn secure = (SecureInputFn)dlsym(RTLD_DEFAULT, "IsSecureEventInputEnabled");
    return secure && !secure() && atomic_load(&g_esc_monitors) >= 1 &&
        [session[(__bridge NSString *)kCGSessionOnConsoleKey] boolValue] &&
        [session[(__bridge NSString *)kCGSessionLoginDoneKey] boolValue] &&
        ![session[@"CGSSessionScreenIsLocked"] boolValue] &&
        AXIsProcessTrusted() && CGPreflightScreenCaptureAccess() && CGPreflightPostEventAccess();
}

// Lightweight shallow surface check for system input (no 400-child AX cap).
// Consecutive SysKeyDown events on the same verified (pid, wid, surface stamp) within
// 150ms reuse the surface verification while still enforcing window_matches, verified_front,
// !system_decision_active(), and safe_system_keyboard() on every keystroke.
static os_unfair_lock g_sys_surface_cache_lock = OS_UNFAIR_LOCK_INIT;
static pid_t g_sys_surface_cache_pid = 0;
static CGWindowID g_sys_surface_cache_wid = 0;
static uint64_t g_sys_surface_cache_stamp = 0;
static uint64_t g_sys_surface_cache_time_ns = 0;
static const uint64_t kSysKeyDownSurfaceCacheNs = 150000000ULL;

static void clear_verified_keydown_surface_cache(void) {
    os_unfair_lock_lock(&g_sys_surface_cache_lock);
    g_sys_surface_cache_pid = 0;
    g_sys_surface_cache_wid = 0;
    g_sys_surface_cache_stamp = 0;
    g_sys_surface_cache_time_ns = 0;
    os_unfair_lock_unlock(&g_sys_surface_cache_lock);
}

static void record_verified_keydown_surface_cache(pid_t pid, CGWindowID wid, uint64_t stamp) {
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    os_unfair_lock_lock(&g_sys_surface_cache_lock);
    g_sys_surface_cache_pid = pid;
    g_sys_surface_cache_wid = wid;
    g_sys_surface_cache_stamp = stamp;
    g_sys_surface_cache_time_ns = now;
    os_unfair_lock_unlock(&g_sys_surface_cache_lock);
}

static BOOL verified_keydown_surface_cache_valid(pid_t pid, CGWindowID wid, uint64_t stamp) {
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    os_unfair_lock_lock(&g_sys_surface_cache_lock);
    BOOL hit = (pid > 0 && wid != 0 &&
                g_sys_surface_cache_pid == pid &&
                g_sys_surface_cache_wid == wid &&
                g_sys_surface_cache_stamp == stamp &&
                g_sys_surface_cache_time_ns > 0 &&
                now >= g_sys_surface_cache_time_ns &&
                (now - g_sys_surface_cache_time_ns) < kSysKeyDownSurfaceCacheNs);
    os_unfair_lock_unlock(&g_sys_surface_cache_lock);
    return hit;
}

static BOOL verified_input_window(void) {
    NSDictionary *surface = resolve_surface(op.target.pid, op.target.window_id);
    return surface_matches(surface);
}

static uint64_t screen_layout(void) {
    CGDirectDisplayID displays[32];
    uint32_t n = 0;
    if (CGGetActiveDisplayList(32, displays, &n) || !n || n >= 32) return 0;
    uint64_t layout = 1;
    for (uint32_t i = 0; i < n; ++i) {
        CGRect r = CGDisplayBounds(displays[i]);
        double row[] = { displays[i], r.origin.x, r.origin.y, r.size.width, r.size.height,
                         display_backing_scale(displays[i]), CGDisplayRotation(displays[i]) };
        for (size_t j = 0; j < sizeof(row); ++j)
            layout = (layout ^ ((const uint8_t *)row)[j]) * 1099511628211ULL;
    }
    return layout;
}

static CGWindowID live_key(pid_t pid) {
    if (pid != getpid()) return focused_window_id_for_pid(pid);
    __block NSInteger key = 0;
    if (bounded_main_hit(^BOOL{
        key = NSApp.keyWindow.windowNumber;
        return key > 0;
    })) {
        return (CGWindowID)key;
    }
    return focused_window_id_for_pid(pid);
}

// Timestamp (CLOCK_UPTIME_RAW ns) of our most recent tagged synthetic CGEvent post.
// Used with the active listen-only event tap (`g_esc_monitors >= 1` + `g_input_time`)
// so consecutive actions in a Tier 3 batch do not stall for 300ms waiting on their own
// tagged HID event to age out of kCGEventSourceStateHIDSystemState, while ANY real
// physical user input still interrupts immediately via `g_input_time` / `g_input_activity`.
static _Atomic uint64_t g_last_synthetic_hid_time = 0;

void cypher_dc_clear_receiver(void) {
    clear_verified_keydown_surface_cache();
}

bool cypher_dc_system_environment(SystemEnvironment *out) {
    @autoreleasepool {
        uint64_t activity = atomic_load(&g_input_activity);
        pid_t pid = op.target.pid;
        if (!out || !session_ready() || !window_matches(pid, op.target.window_id, YES)) return false;
        NSRunningApplication *app = live_frontmost_application();
        pid_t front = app ? app.processIdentifier : 0;
        CGWindowID key = (front > 0) ? live_key(front) : 0;
        *out = (SystemEnvironment){
            cypher_dc_process_epoch(pid),
            screen_layout(),
            activity,
            0,
            (uint32_t)(front > 0 ? front : 0),
            key
        };
        return out->process != 0 && out->layout != 0;
    }
}

// cypher_dc_system_plan is defined in bridge.m so strictly read-only probes
// compiled with -DCYPHER_DC_NO_SYSTEM_INPUT can still exercise the real planner.

static BOOL notice_visible(void) {
    // Allow an already-visible HUD pill to survive ordinary background text refreshes
    // without falsely killing an in-flight Tier 3 dispatch, while still failing closed
    // whenever the HUD is hidden or switched to WAITING (permission/approval pause).
    return atomic_load(&g_system_notice_visible) ||
        (atomic_load(&g_hud_panel_visible) &&
         atomic_load(&g_hud_current_mode) != CYPHER_DC_HUD_MODE_WAITING);
}

bool cypher_dc_system_warn(void) {
    @autoreleasepool {
        // Every new Tier 3 action starts with a fresh keydown surface cache so the first
        // keystroke always runs a full verified_input_window() surface resolution.
        clear_verified_keydown_surface_cache();
        NSString *appName = hud_current_target_app();
        if (appName.length == 0 && op.target.pid > 0) {
            NSRunningApplication *app =
                [NSRunningApplication runningApplicationWithProcessIdentifier:op.target.pid];
            if (app.localizedName.length > 0) {
                appName = app.localizedName;
            }
        }
        if (atomic_load(&g_system_notice_visible) &&
            atomic_load(&g_hud_current_mode) == CYPHER_DC_HUD_MODE_SYSTEM_INPUT &&
            hud_system_app_matches(appName)) {
            return true;
        }
        NSString *actionText = hud_format_system_input_action(appName);
        if (!bounded_main_hit(^BOOL{
            if (!NSApp) return NO;
            hud_show_on_main(CYPHER_DC_HUD_MODE_SYSTEM_INPUT, actionText, appName);
            return g_hud_panel.visible &&
                atomic_load(&g_hud_current_mode) == CYPHER_DC_HUD_MODE_SYSTEM_INPUT;
        })) return false;
        return notice_visible();
    }
}

static BOOL physical_modifiers(void) {
    return (CGEventSourceFlagsState(kCGEventSourceStateHIDSystemState) &
        (kCGEventFlagMaskShift | kCGEventFlagMaskControl | kCGEventFlagMaskCommand |
         kCGEventFlagMaskAlternate | kCGEventFlagMaskSecondaryFn)) != 0;
}

static const uint64_t kSystemUserIdleNs = 300000000ULL;
static const uint64_t kSystemOwnSyntheticHidWindowNs = 400000000ULL;

static BOOL cypher_dc_system_idle_with_clock(
    uint64_t now,
    uint64_t lastInput,
    uint64_t lastSyntheticHid,
    unsigned escMonitors,
    double hidIdleSeconds
) {
    if (lastInput > 0 && now >= lastInput && (now - lastInput) < kSystemUserIdleNs) {
        return NO;
    }
    BOOL recentOwnSyntheticHid =
        escMonitors >= 1 &&
        lastSyntheticHid > 0 &&
        now >= lastSyntheticHid &&
        (now - lastSyntheticHid) < kSystemOwnSyntheticHidWindowNs;
    if (!recentOwnSyntheticHid && hidIdleSeconds < 0.3) {
        return NO;
    }
    return YES;
}

bool cypher_dc_system_idle(void) {
    if (physical_modifiers()) return false;
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    uint64_t lastInput = atomic_load(&g_input_time);
    // Recover from a missed keyUp (e.g. key held before tap started) after 2s of silence.
    if (atomic_load(&g_keys_held) > 0) {
        CFTimeInterval sinceKey = CGEventSourceSecondsSinceLastEventType(
            kCGEventSourceStateHIDSystemState, kCGEventKeyDown);
        if (sinceKey >= 2.0 && (now <= lastInput || now - lastInput >= 2000000000ULL)) {
            atomic_store(&g_keys_held, 0);
        } else {
            return false;
        }
    }
    for (int button = 0; button < 5; ++button) {
        if (CGEventSourceButtonState(kCGEventSourceStateHIDSystemState, (CGMouseButton)button)) {
            return false;
        }
    }
    uint64_t lastSyntheticHid = atomic_load(&g_last_synthetic_hid_time);
    unsigned escMonitors = atomic_load(&g_esc_monitors);
    double hidIdleSeconds = CGEventSourceSecondsSinceLastEventType(
        kCGEventSourceStateHIDSystemState, kCGAnyInputEventType);
    return cypher_dc_system_idle_with_clock(
        now, lastInput, lastSyntheticHid, escMonitors, hidIdleSeconds);
}

bool cypher_dc_test_system_idle_contracts(void) {
    uint64_t now = 10000000000ULL;
    // 1. Recent own synthetic HID (< 400ms) with active tap & no physical user input -> idle (no self-cooldown).
    if (!cypher_dc_system_idle_with_clock(now, now - 500000000ULL, now - 50000000ULL, 1, 0.05)) {
        return false;
    }
    // 2. Real physical user input (< 300ms) ALWAYS blocks even if our own synthetic HID was also recent.
    if (cypher_dc_system_idle_with_clock(now, now - 50000000ULL, now - 20000000ULL, 1, 0.05)) {
        return false;
    }
    // 3. Without an active listen-only event tap (escMonitors == 0), never bypass HIDSystemState fallback.
    if (cypher_dc_system_idle_with_clock(now, 0, now - 50000000ULL, 0, 0.05)) {
        return false;
    }
    // 4. Stale own synthetic HID (>= 400ms) requires HIDSystemState >= 0.3s.
    if (cypher_dc_system_idle_with_clock(now, 0, now - 450000000ULL, 1, 0.05)) {
        return false;
    }
    // 5. Normal idle with no recent synthetic HID succeeds when HIDSystemState >= 0.3s.
    if (!cypher_dc_system_idle_with_clock(now, now - 500000000ULL, 0, 1, 0.45)) {
        return false;
    }
    // 6. Non-monotonic synthetic timestamp does not bypass HIDSystemState fallback.
    if (cypher_dc_system_idle_with_clock(now, 0, now + 1000ULL, 1, 0.05)) {
        return false;
    }
    return true;
}

static BOOL same_dispatch_environment(SystemEnvironment env) {
    return !cancelled() && session_ready() && !physical_modifiers() && !atomic_load(&g_keys_held) &&
        env.process && env.process == cypher_dc_process_epoch(op.target.pid) &&
        env.layout && env.layout == screen_layout() && notice_visible() &&
        env.activity == atomic_load(&g_input_activity);
}

bool cypher_dc_system_dispatch_ok(SystemEnvironment env) {
    @autoreleasepool {
        pid_t pid = op.target.pid;
        CGWindowID wid = op.target.window_id;
        if (!same_dispatch_environment(env) || !window_matches(pid, wid, YES)) {
            return false;
        }
        NSRunningApplication *app = live_frontmost_application();
        return app && app.processIdentifier == pid;
    }
}

typedef bool (*SystemCheck)(const void *context);

// Multi-window safe activation: activates the target app and raises the specific
// bound `window_id` via kAXRaiseAction even when the app has 2+ visible windows.
// Returns SysActivateFailed (0), SysActivateUnchanged (1), or SysActivateGeometryChanged (2).
int32_t cypher_dc_system_activate(SystemEnvironment env, SystemCheck check, const void *context) {
    @autoreleasepool {
        pid_t pid = op.target.pid;
        CGWindowID wid = op.target.window_id;
        NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        if (!app || app.terminated || pid <= 0 || pid == getpid() ||
            !approved_bundle(app.bundleIdentifier) ||
            !window_matches(pid, wid, YES) || !verified_input_window() ||
            !same_dispatch_environment(env) || !check || !check(context) ||
            !cypher_dc_system_idle()) {
            return SysActivateFailed;
        }

        // Release any Sky-style WindowOrderingObserver before bringing the app forward
        // so the observer does not immediately push the target window back.
        cypher_dc_release_bg_focus();

        AXUIElementRef axWin = copy_ax_window_for_cg_window(pid, wid, CGRectZero, nil);
        if (!axWin) {
            axWin = copy_ax_window_for_cg_window_unscoped(pid, wid);
        }

        __block BOOL accepted = NO;
        if (!admit_verified(^{
            if (env.activity == atomic_load(&g_input_activity) && !app.terminated) {
                accepted = request_app_and_window_frontmost(app, axWin);
            } else {
                accepted = NO;
            }
        })) {
            if (axWin) CFRelease(axWin);
            return SysActivateFailed;
        }

        if (!accepted) {
            if (axWin) CFRelease(axWin);
            return SysActivateFailed;
        }

        clear_verified_keydown_surface_cache();
        CFTimeInterval end = CACurrentMediaTime() + 1.5;
        BOOL raisedOnce = NO;
        int32_t result = SysActivateFailed;
        do {
            if (!same_dispatch_environment(env)) {
                result = SysActivateFailed;
                break;
            }
            if (verified_front(pid, wid)) {
                BOOL geomOk = input_geometry_matches(pid, wid) && window_matches(pid, wid, YES);
                result = geomOk ? SysActivateUnchanged : SysActivateGeometryChanged;
                break;
            }
            // Once the app is frontmost, issue one follow-up kAXRaiseAction if another
            // sibling window initially took key focus.
            if (!raisedOnce && axWin && verified_front(pid, 0)) {
                raisedOnce = YES;
                __block BOOL reRaised = NO;
                if (!admit_verified(^{
                    if (env.activity == atomic_load(&g_input_activity) && !app.terminated) {
                        raise_ax_window_front(axWin);
                        reRaised = YES;
                    }
                }) || !reRaised) {
                    result = SysActivateFailed;
                    break;
                }
            }
            usleep(10000);
        } while (CACurrentMediaTime() < end);

        if (axWin) CFRelease(axWin);
        return result;
    }
}

static BOOL safe_point(CGPoint point, CGDirectDisplayID display, double scale,
                       uint32_t exclude, NSSet *blocked) {
    pid_t pid = op.target.pid;
    CGWindowID wid = op.target.window_id;
    CGDirectDisplayID ids[2];
    uint32_t n = 0;
    if (!isfinite(point.x) || !isfinite(point.y) ||
        CGGetDisplaysWithPoint(point, 2, ids, &n) || n != 1 || ids[0] != display ||
        display_backing_scale(display) != scale) {
        return NO;
    }
    return verify_target_point_safety(pid, wid, point, exclude, blocked, NULL, NULL, NULL) == CYPHER_DC_OK;
}

bool cypher_dc_system_check_point(double x, double y, uint32_t display, double scale,
                                  const char *const *deny, size_t count) {
    @autoreleasepool {
        return window_matches(op.target.pid, op.target.window_id, YES) &&
            verified_input_window() &&
            safe_point(CGPointMake(x, y), display, scale, (uint32_t)getpid(), build_blocked_set(deny, count));
    }
}

// O(1) keyboard target safety check: caller already verified target policy and shallow
// surface; verifies frontmost bound window and NOT AXSecureTextField / foreign blocked PID.
// Does NOT require an AXTextField to be focused (supports hotkeys and Canvas/WKWebView/MapKit/Electron).
static BOOL safe_system_keyboard(NSSet *blocked, uint32_t exclude) {
    pid_t pid = op.target.pid;
    CGWindowID wid = op.target.window_id;
    if (!verified_front(pid, wid)) return NO;

    AXUIElementRef app = AXUIElementCreateApplication(pid);
    if (app) {
        AXUIElementSetMessagingTimeout(app, 0.1f);
        CFTypeRef focused = NULL;
        AXError status = AXUIElementCopyAttributeValue(app, kAXFocusedUIElementAttribute, &focused);
        CFRelease(app);
        if (status == kAXErrorSuccess && focused) {
            id obj = CFBridgingRelease(focused);
            AXUIElementRef elem = as_ax(obj);
            if (elem) {
                pid_t actualPid = 0;
                const CypherSpiTable *spi = cypher_spi();
                if (spi->AXUIElementGetActualPid &&
                    spi->AXUIElementGetActualPid(elem, &actualPid) == kAXErrorSuccess &&
                    actualPid > 0) {
                    if (actualPid == getpid() || (exclude != 0 && (uint32_t)actualPid == exclude)) {
                        return NO;
                    }
                    if (is_bundle_blocked(bundle_id_for_pid(actualPid), blocked)) {
                        return NO;
                    }
                }
                if (ax_element_is_secure(elem)) {
                    return NO;
                }
            }
        } else if (focused) {
            CFRelease(focused);
        }
    }
    return YES;
}

// Cleanup is up-only: releases any held mouse button (left/right/middle) or key
// with cleared modifier flags on every exit path without ever warping the user's cursor.
static BOOL release_only(CGEventRef ev, SystemEvent e, SystemEnvironment env,
                         uint32_t display, double scale, uint32_t exclude, NSSet *blocked) {
    pid_t pid = op.target.pid;
    CGWindowID wid = op.target.window_id;
    if ((e.kind != SysUp && e.kind != SysKeyUp) || !env.process ||
        !AXIsProcessTrusted() || !CGPreflightPostEventAccess()) return NO;
    CGEventSetFlags(ev, 0);
    if (e.kind == SysUp) {
        double x = 0, y = 0;
        CGMouseButton cgBtn = cg_mouse_button_for(e.button);
        CGEventSetIntegerValueField(ev, kCGMouseEventClickState, 0);
        CGEventSetDoubleValueField(ev, kCGMouseEventPressure, 0.0);
        // Posting SysDown to kCGHIDEventTap holds `cgBtn` in both CombinedSessionState
        // and HIDSystemState, and physical Esc also bumps g_input_activity. Whenever our
        // synthetic drag button is held down, post an up-only release to kCGHIDEventTap
        // at the current cursor position (never warping) so WindowServer ends the drag
        // grab and never leaves a mouse button stuck down in the user's session.
        BOOL buttonHeld =
            CGEventSourceButtonState(kCGEventSourceStateCombinedSessionState, cgBtn) ||
            CGEventSourceButtonState(kCGEventSourceStateHIDSystemState, cgBtn);
        if (buttonHeld && cypher_dc_current_cursor_position(&x, &y)) {
            uint64_t postTs = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
            CGEventSetLocation(ev, CGPointMake(x, y));
            CGEventSetTimestamp(ev, postTs);
            atomic_store(&g_last_synthetic_hid_time, postTs);
            CGEventPost(kCGHIDEventTap, ev);
            atomic_store(&g_last_synthetic_hid_time, clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
            return YES;
        }
        if (cypher_dc_process_epoch(pid) != env.process || !approved_bundle(bundle_id_for_pid(pid)))
            return NO;
        NSDictionary *win = window_info(wid);
        if ([win[@"pid"] intValue] != pid) return NO;
        if (env.activity == atomic_load(&g_input_activity) && env.layout == screen_layout() &&
            verified_input_window() && window_matches(pid, wid, YES) &&
            safe_point(CGPointMake(e.x, e.y), display, scale, exclude, blocked) &&
            cypher_dc_current_cursor_position(&x, &y) && fabs(e.x - x) < 1.0 && fabs(e.y - y) < 1.0 &&
            !physical_modifiers() && env.activity == atomic_load(&g_input_activity)) {
            uint64_t postTs = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
            CGEventSetLocation(ev, CGPointMake(x, y));
            CGEventSetTimestamp(ev, postTs);
            atomic_store(&g_last_synthetic_hid_time, postTs);
            CGEventPost(kCGHIDEventTap, ev);
            atomic_store(&g_last_synthetic_hid_time, clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
            return YES;
        }
        if (!cypher_spi()->CGEventSetWindowLocation) return NO;
        CGEventSetIntegerValueField(ev, (CGEventField)91, wid);
        CGEventSetIntegerValueField(ev, (CGEventField)92, wid);
        cypher_spi()->CGEventSetWindowLocation(ev, CGPointMake(e.x - op.target.origin_x, e.y - op.target.origin_y));
    }
    if (cypher_dc_process_epoch(pid) != env.process || !approved_bundle(bundle_id_for_pid(pid)) ||
        [window_info(wid)[@"pid"] intValue] != pid)
        return NO;
    CGEventPostToPid(pid, ev);
    return YES;
}

bool cypher_dc_system_submit(SystemEnvironment env, SystemEvent e, uint32_t display, double scale,
                             uint32_t exclude, const char *const *deny, size_t count, bool cleanup,
                             SystemCheck check, const void *context) {
    @autoreleasepool {
        CGEventRef ev = new_system_event(e);
        if (!ev) return false;
        BOOL sent = NO;
        @try {
            NSSet *blocked = build_blocked_set(deny, count);
            if (cleanup) return release_only(ev, e, env, display, scale, exclude, blocked);
            pid_t pid = op.target.pid;
            CGWindowID wid = op.target.window_id;
            BOOL isReleaseEvent = (e.kind == SysUp || e.kind == SysKeyUp);
            if (!op.foreground || env.front != (uint32_t)pid || env.focused_window != wid ||
                !same_dispatch_environment(env) || validate_bg_target_policy(pid, exclude, blocked, NULL) ||
                !window_matches(pid, wid, YES)) {
                return false;
            }
            if (!isReleaseEvent) {
                if (e.kind >= SysKeyDown) {
                    if (e.kind == SysKeyDown && e.code != 0 &&
                        CGEventSourceKeyState(kCGEventSourceStateHIDSystemState, e.code)) {
                        return false;
                    }
                    BOOL useCachedSurface = (e.kind == SysKeyDown) &&
                        verified_keydown_surface_cache_valid(pid, wid, op.target.surface);
                    if (useCachedSurface) {
                        if (system_decision_active()) {
                            clear_verified_keydown_surface_cache();
                            return false;
                        }
                    } else {
                        if (!verified_input_window()) {
                            clear_verified_keydown_surface_cache();
                            return false;
                        }
                        if (e.kind == SysKeyDown) {
                            record_verified_keydown_surface_cache(pid, wid, op.target.surface);
                        }
                    }
                    if (!safe_system_keyboard(blocked, exclude)) {
                        clear_verified_keydown_surface_cache();
                        return false;
                    }
                } else {
                    clear_verified_keydown_surface_cache();
                    if (!verified_input_window()) {
                        return false;
                    }
                    if (!safe_point(CGPointMake(e.x, e.y), display, scale, exclude, blocked)) return false;
                }
            }
            if (!check || !check(context)) {
                return false;
            }
            CGMouseButton cgBtn = cg_mouse_button_for(e.button);
            if (e.kind == SysDrag &&
                !CGEventSourceButtonState(kCGEventSourceStateCombinedSessionState, cgBtn)) {
                return false;
            }
            if (e.kind == SysDown &&
                CGEventSourceButtonState(kCGEventSourceStateCombinedSessionState, cgBtn)) {
                return false;
            }
            if (!isReleaseEvent && e.kind < SysKeyDown &&
                (!op.hit || !op.policy || !op.hit(op.policy, e.x, e.y, pid, wid))) {
                return false;
            }
            __block BOOL posted = NO;
            sent = admit_verified(^{
                // Last non-blocking fence inside the cancellation gate.
                if (atomic_load(&g_input_activity) == env.activity && !physical_modifiers() &&
                    !atomic_load(&g_keys_held) && atomic_load(&g_esc_monitors) >= 1) {
                    uint64_t postTs = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
                    CGEventSetTimestamp(ev, postTs);
                    atomic_store(&g_last_synthetic_hid_time, postTs);
                    // Post keyboard events to kCGSessionEventTap (with a Private source)
                    // so synthetic modifier flags (e.g. Cmd+F) never mutate HIDSystemState
                    // or leave Cmd/Shift/Option stuck in the user's login session.
                    CGEventPost(e.kind >= SysKeyDown ? kCGSessionEventTap : kCGHIDEventTap, ev);
                    atomic_store(&g_last_synthetic_hid_time, clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
                    posted = YES;
                }
            }) && posted;
        } @finally {
            CFRelease(ev);
        }
        return sent;
    }
}
