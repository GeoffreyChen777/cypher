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
    uint16_t code;
    uint64_t flags;
    const uint16_t *text;
    size_t units;
} SystemEvent;

enum { SysMove, SysDown, SysDrag, SysUp, SysScroll, SysKeyDown, SysKeyUp };

// Separate construction from posting: the offline sink below has no post,
// activation, cursor, screen, AX or permission calls.
static CGEventRef new_system_event(SystemEvent e) {
    CGEventSourceRef source = create_tagged_source();
    if (!source) return NULL;
    CGEventSourceSetLocalEventsSuppressionInterval(source,0);
    CGEventSourceSetLocalEventsFilterDuringSuppressionState(source,kCGEventFilterMaskPermitAllEvents,
        kCGEventSuppressionStateSuppressionInterval);
    CGEventSourceSetLocalEventsFilterDuringSuppressionState(source,kCGEventFilterMaskPermitAllEvents,
        kCGEventSuppressionStateRemoteMouseDrag);
    CGPoint pt = CGPointMake(e.x,e.y);
    CGEventRef ev = NULL;
    if (e.kind <= SysUp) {
        const CGEventType types[] = {kCGEventMouseMoved,kCGEventLeftMouseDown,
                                     kCGEventLeftMouseDragged,kCGEventLeftMouseUp};
        ev = CGEventCreateMouseEvent(source,types[e.kind],pt,kCGMouseButtonLeft);
        if (ev && e.kind != SysMove) {
            CGEventSetIntegerValueField(ev,kCGMouseEventClickState,1);
            CGEventSetDoubleValueField(ev,kCGMouseEventPressure,e.kind == SysUp ? 0 : 1);
        }
    } else if (e.kind == SysScroll) {
        ev = CGEventCreateScrollWheelEvent(source,kCGScrollEventUnitPixel,2,e.dy,e.dx);
        if (ev) CGEventSetLocation(ev,pt);
    } else if ((e.kind == SysKeyDown || e.kind == SysKeyUp) && e.units <= 20) {
        ev = CGEventCreateKeyboardEvent(source,e.code,e.kind == SysKeyDown);
        if (ev && e.units) CGEventKeyboardSetUnicodeString(ev,e.units,e.text);
    }
    CFRelease(source);
    if (ev) {
        CGEventSetFlags(ev,e.flags);
        CGEventSetIntegerValueField(ev,kCGEventSourceUserData,CYPHER_DC_SYNTHETIC_EVENT_TAG);
    }
    return ev;
}

bool cypher_dc_check_constructed_event(SystemEvent e) {
    @autoreleasepool {
        CGEventRef ev = new_system_event(e);
        if (!ev) return false;
        const CGEventType types[] = {kCGEventMouseMoved,kCGEventLeftMouseDown,kCGEventLeftMouseDragged,
            kCGEventLeftMouseUp,kCGEventScrollWheel,kCGEventKeyDown,kCGEventKeyUp};
        BOOL valid = e.kind <= SysKeyUp && CGEventGetType(ev) == types[e.kind] &&
            CGEventGetIntegerValueField(ev,kCGEventSourceUserData) == CYPHER_DC_SYNTHETIC_EVENT_TAG &&
            CGEventGetFlags(ev) == e.flags;
        if (e.kind < SysKeyDown) {
            valid &= CGPointEqualToPoint(CGEventGetLocation(ev),CGPointMake(e.x,e.y));
            if (e.kind == SysScroll) {
                valid &= CGEventGetIntegerValueField(ev,kCGScrollWheelEventPointDeltaAxis1) == e.dy &&
                         CGEventGetIntegerValueField(ev,kCGScrollWheelEventPointDeltaAxis2) == e.dx;
            } else if (e.kind != SysMove) {
                valid &= CGEventGetIntegerValueField(ev,kCGMouseEventClickState) == 1;
            }
        } else {
            valid &= CGEventGetIntegerValueField(ev,kCGKeyboardEventKeycode) == e.code;
            if (e.units) {
                UniChar text[20]; UniCharCount n = 0;
                CGEventKeyboardGetUnicodeString(ev,20,&n,text);
                valid &= n == e.units && !memcmp(text,e.text,n*sizeof(UniChar));
            }
        }
        CFRelease(ev);
        return valid;
    }
}

static BOOL session_ready(void) {
    NSDictionary *session = CFBridgingRelease(CGSessionCopyCurrentDictionary());
    typedef Boolean (*SecureInputFn)(void);
    SecureInputFn secure = (SecureInputFn)dlsym(RTLD_DEFAULT,"IsSecureEventInputEnabled");
    return secure && !secure() && atomic_load(&g_esc_monitors) == 1 &&
        [session[(__bridge NSString *)kCGSessionOnConsoleKey] boolValue] &&
        [session[(__bridge NSString *)kCGSessionLoginDoneKey] boolValue] &&
        ![session[@"CGSSessionScreenIsLocked"] boolValue] &&
        AXIsProcessTrusted() && CGPreflightScreenCaptureAccess() && CGPreflightPostEventAccess();
}

// A change detector, not an identity credential. Also check the actual
// display and scale at the point, not just the center of the CG window.
static uint64_t screen_layout(void) {
    CGDirectDisplayID displays[32];
    uint32_t n = 0;
    if (CGGetActiveDisplayList(32,displays,&n) || !n || n >= 32) return 0;
    uint64_t layout = 1;
    for (uint32_t i = 0; i < n; ++i) {
        CGRect r = CGDisplayBounds(displays[i]);
        double row[] = { displays[i],r.origin.x,r.origin.y,r.size.width,r.size.height,
                         display_backing_scale(displays[i]),CGDisplayRotation(displays[i]) };
        for (size_t j = 0; j < sizeof(row); ++j)
            layout = (layout ^ ((const uint8_t *)row)[j]) * 1099511628211ULL;
    }
    return layout;
}

static CGWindowID live_key(pid_t pid) {
    if (pid != getpid()) return focused_window_id_for_pid(pid);
    __block NSInteger key = 0;
    return bounded_main_hit(^BOOL{
        key = NSApp.keyWindow.windowNumber;
        return key > 0;
    }) ? (CGWindowID)key : 0;
}

// Retain at most one AX handle for equality, not title/value/keystrokes.
// The serial desktop lock invalidates it on teardown.
static os_unfair_lock receiver_lock = OS_UNFAIR_LOCK_INIT;
static id receiver_handle;
static uint64_t receiver_serial;

static uint64_t receiver_identity(id receiver) {
    os_unfair_lock_lock(&receiver_lock);
    if (!receiver || ![receiver_handle isEqual:receiver]) {
        receiver_handle = receiver;
        ++receiver_serial;
    }
    uint64_t result = receiver ? receiver_serial : 0;
    os_unfair_lock_unlock(&receiver_lock);
    return result;
}

void cypher_dc_clear_receiver(void) {
    receiver_identity(nil);
}

static id focused_editor(pid_t pid) {
    AXUIElementRef app = AXUIElementCreateApplication(pid);
    if (!app) return nil;
    AXUIElementSetMessagingTimeout(app,0.07f);
    CFTypeRef value = NULL;
    AXError err = AXUIElementCopyAttributeValue(app,kAXFocusedUIElementAttribute,&value);
    CFRelease(app);
    id reported = CFBridgingRelease(value);
    id elem = err == kAXErrorNoValue ? unique_receiver(nil) : (!err ? reported : nil);
    if (!elem || CFGetTypeID((__bridge CFTypeRef)elem) != AXUIElementGetTypeID()) return nil;
    AXUIElementRef ax = (__bridge AXUIElementRef)elem;
    if (!exact_ax_window(ax,pid,op.target.window_id) &&
        !embedded_in_window(ax,pid,op.target.window_id,nil)) return nil;
    NSString *role = copy_ax_string_attr(ax,kAXRoleAttribute);
    return text_role(role) && unprotected_control(ax,role) && copy_ax_bool_attr(ax,kAXEnabledAttribute,NO)
        && copy_ax_bool_attr(ax,kAXFocusedAttribute,NO) ? elem : nil;
}

bool cypher_dc_system_environment(SystemEnvironment *out) {
    @autoreleasepool {
        uint64_t activity = atomic_load(&g_input_activity);
        pid_t pid = op.target.pid;
        if (!out || !session_ready() || !window_matches(pid,op.target.window_id,YES)) return false;
        NSRunningApplication *app = live_frontmost_application();
        pid_t front = app.processIdentifier;
        CGWindowID key = live_key(front);
        // For our own process live_key uses the main queue instead of self AX.
        if (front <= 0 || !key || (front != getpid() && !verified_front(front,key))) return false;
        uint64_t receiver = (front == pid && key == op.target.window_id)
            ? receiver_identity(focused_editor(pid)) : 0;
        *out = (SystemEnvironment){cypher_dc_process_epoch(pid),screen_layout(),activity,
                                   receiver,(uint32_t)front,key};
        return out->process && out->layout && activity == atomic_load(&g_input_activity);
    }
}

// Probe verified subtrees, without trying a click. In particular a successful
// traversal of a custom canvas need not find a semantic control at the point.
int32_t cypher_dc_system_plan(double x, double y, const char *const *deny, size_t count) {
    @autoreleasepool {
        pid_t pid = op.target.pid;
        if (!window_matches(pid,op.target.window_id,YES)) return -1;
        AXUIElementRef root = copy_ax_window_for_cg_window(pid,op.target.window_id,CGRectZero,nil);
        if (!root) return -1;
        CGPoint pt = CGPointMake(x,y);
        NSMutableArray *matches = [NSMutableArray array];
        ReceiverSearch search = {{root,build_blocked_set(deny,count)},
            clock_gettime_nsec_np(CLOCK_UPTIME_RAW)+350000000,400,matches,&pt,NO,YES,NO,NO};
        BOOL complete = scan_receivers(&search,root,NULL,0,0) && !cancelled() &&
            clock_gettime_nsec_np(CLOCK_UPTIME_RAW) < search.deadline && owns_element(root,pid,YES);
        CFRelease(root);
        if (!complete) return -1;
        return search.embedded || search.web || !search.semantic;
    }
}

static NSString *const system_notice = @"System mouse & keyboard · Esc to stop";
static BOOL notice_visible(void) {
    return bounded_main_hit(^BOOL{
        return g_hud_panel.visible && (g_hud_panel.occlusionState & NSWindowOcclusionStateVisible) &&
            [g_hud_label.stringValue hasPrefix:system_notice];
    });
}

bool cypher_dc_system_warn(void) {
    @autoreleasepool {
        if (!bounded_main_hit(^BOOL{
            if (!NSApp) return NO;
            hud_show_on_main(@"",system_notice,nil);
            return g_hud_panel.visible;
        })) return false;
        return notice_visible();
    }
}

static BOOL physical_modifiers(void) {
    return (CGEventSourceFlagsState(kCGEventSourceStateHIDSystemState) &
        (kCGEventFlagMaskShift | kCGEventFlagMaskControl | kCGEventFlagMaskCommand |
         kCGEventFlagMaskAlternate | kCGEventFlagMaskSecondaryFn)) != 0;
}

bool cypher_dc_system_idle(void) {
    if (physical_modifiers() || atomic_load(&g_keys_held) ||
        clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - atomic_load(&g_input_time) < 700000000) return false;
    for (int button = 0; button < 5; ++button)
        if (CGEventSourceButtonState(kCGEventSourceStateHIDSystemState,button)) return false;
    return CGEventSourceSecondsSinceLastEventType(kCGEventSourceStateHIDSystemState,
                                                  kCGAnyInputEventType) >= 0.7;
}

static BOOL same_environment(SystemEnvironment env) {
    return !cancelled() && session_ready() && !physical_modifiers() && !atomic_load(&g_keys_held) &&
        env.process && env.process == cypher_dc_process_epoch(op.target.pid) &&
        env.layout && env.layout == screen_layout() && notice_visible() &&
        env.activity == atomic_load(&g_input_activity);
}

bool cypher_dc_system_activate(SystemEnvironment env) {
    @autoreleasepool {
        pid_t pid = op.target.pid;
        CGWindowID wid = op.target.window_id;
        NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        if (!app || app.terminated || app.hidden || env.front == (uint32_t)pid ||
            !approved_bundle(app.bundleIdentifier) || !input_geometry_matches(pid,wid) ||
            !window_matches(pid,wid,YES) || !same_environment(env)) return false;
        // Activation is app-level. Don't raise or guess among sibling windows.
        NSArray *rows = CFBridgingRelease(CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,0));
        unsigned matches = 0;
        for (NSDictionary *row in rows) {
            if ([row[(__bridge NSString *)kCGWindowOwnerPID] intValue] != pid ||
                [row[(__bridge NSString *)kCGWindowLayer] intValue] != 0) continue;
            if ([row[(__bridge NSString *)kCGWindowNumber] unsignedIntValue] != wid) return false;
            ++matches;
        }
        if (matches != 1 || !cypher_dc_system_idle() || !same_environment(env) ||
            live_frontmost_application().processIdentifier != (pid_t)env.front ||
            live_key(env.front) != env.focused_window || !window_matches(pid,wid,YES)) return false;
        __block BOOL accepted = NO;
        if (!deliver(^{
            if (env.activity == atomic_load(&g_input_activity) && !app.terminated)
                accepted = [app activateWithOptions:0];
        }) || !accepted) return false;
        CFTimeInterval end = CACurrentMediaTime() + 0.5;
        do {
            if (!same_environment(env) || !window_matches(pid,wid,YES)) return false;
            if (verified_front(pid,wid)) return input_geometry_matches(pid,wid);
            pid_t front = live_frontmost_application().processIdentifier;
            if (front != pid && front != (pid_t)env.front) return false;
            usleep(10000);
        } while (CACurrentMediaTime() < end);
        return false;
    }
}

static BOOL safe_point(CGPoint point, CGDirectDisplayID display, double scale, NSSet *blocked) {
    pid_t pid = op.target.pid;
    CGWindowID wid = op.target.window_id;
    CGDirectDisplayID ids[2];
    uint32_t n = 0;
    if (!op.hit || !op.policy || !isfinite(point.x) || !isfinite(point.y) ||
        CGGetDisplaysWithPoint(point,2,ids,&n) || n != 1 || ids[0] != display ||
        display_backing_scale(display) != scale ||
        !CGRectContainsPoint(CGRectMake(op.target.origin_x,op.target.origin_y,
            op.target.width,op.target.height),point)) return NO;
    // Both WindowServer ordering and the real AX hit must agree. A verified
    // AXWindow / AXGroup / web area may itself be the drawing surface.
    if (!op.hit(op.policy,point.x,point.y,pid,wid)) return NO;
    __attribute__((objc_precise_lifetime)) id resolved = resolved_ax_hit(point,pid,wid,blocked);
    if (!resolved) return NO;
    AXUIElementRef hit = (__bridge AXUIElementRef)resolved;
    NSString *role = copy_ax_string_attr(hit,kAXRoleAttribute);
    if (!unprotected_control(hit,role) || !CGRectContainsPoint(ax_rect(copy_ax_bounds(hit)),point)) return NO;
    if ((text_role(role) || [role isEqual:@"AXButton"]) && !copy_ax_bool_attr(hit,kAXEnabledAttribute,NO))
        return NO;
    id editor = nil;
    return scan_window(blocked,&point,&editor,NULL) && op.hit(op.policy,point.x,point.y,pid,wid);
}

static BOOL safe_editor(SystemEnvironment env, NSSet *blocked, uint32_t exclude) {
    pid_t pid = 0;
    if (!env.receiver || resolve_keyboard_target_pid(&op.target,exclude,blocked,KeyboardText,
        NULL,&pid,NULL) || !op.textReceiver || pid != (pid_t)op.target.pid) return NO;
    AXUIElementRef field = op.textReceiver;
    return text_role(copy_ax_string_attr(field,kAXRoleAttribute)) &&
        copy_ax_bool_attr(field,kAXEnabledAttribute,NO) &&
        receiver_identity((__bridge id)field) == env.receiver;
}

// Cleanup is up-only. If control has passed to another app or the user, a
// global event at the old coordinate could click/drop on an unrelated window.
// In that case release only to the still-identical owner, never warp or raise.
static BOOL release_only(CGEventRef ev, SystemEvent e, SystemEnvironment env) {
    pid_t pid = op.target.pid;
    CGWindowID wid = op.target.window_id;
    if ((e.kind != SysUp && e.kind != SysKeyUp) || !env.process ||
        cypher_dc_process_epoch(pid) != env.process || !approved_bundle(bundle_id_for_pid(pid)) ||
        !AXIsProcessTrusted() || !CGPreflightPostEventAccess()) return NO;
    NSDictionary *win = window_info(wid);
    if ([win[@"pid"] intValue] != pid) return NO;
    if (e.kind == SysUp) {
        if (!cypher_spi()->CGEventSetWindowLocation) return NO;
        CGEventSetIntegerValueField(ev,(CGEventField)91,wid);
        CGEventSetIntegerValueField(ev,(CGEventField)92,wid);
        CGEventSetIntegerValueField(ev,kCGMouseEventClickState,0);
        cypher_spi()->CGEventSetWindowLocation(ev,CGPointMake(e.x-op.target.origin_x,e.y-op.target.origin_y));
    }
    CGEventSetFlags(ev,0);
    CGEventPostToPid(pid,ev);
    return YES;
}

bool cypher_dc_system_submit(SystemEnvironment env, SystemEvent e, uint32_t display, double scale,
                             uint32_t exclude, const char *const *deny, size_t count, bool cleanup) {
    @autoreleasepool {
        CGEventRef ev = new_system_event(e);
        if (!ev) return false;
        BOOL sent = NO;
        @try {
            if (cleanup) return release_only(ev,e,env);
            pid_t pid = op.target.pid;
            CGWindowID wid = op.target.window_id;
            NSSet *blocked = build_blocked_set(deny,count);
            if (!op.foreground || env.front != (uint32_t)pid || env.focused_window != wid ||
                !same_environment(env) || validate_bg_target_policy(pid,exclude,blocked,NULL) ||
                !window_matches(pid,wid,YES) || !input_geometry_matches(pid,wid)) return false;
            if (e.kind >= SysKeyDown) {
                if (!safe_editor(env,blocked,exclude)) return false;
            } else if (!safe_point(CGPointMake(e.x,e.y),display,scale,blocked)) return false;
            if (!same_environment(env) || !input_geometry_matches(pid,wid) ||
                !window_matches(pid,wid,YES)) return false;
            __block BOOL posted = NO;
            sent = deliver(^{
                // Last, non-blocking fence inside the cancellation gate.
                if (atomic_load(&g_input_activity) == env.activity && !physical_modifiers() &&
                    !atomic_load(&g_keys_held) && atomic_load(&g_esc_monitors) == 1) {
                    CGEventSetTimestamp(ev,clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
                    CGEventPost(kCGHIDEventTap,ev);
                    posted = YES;
                }
            }) && posted;
        } @finally {
            CFRelease(ev);
        }
        return sent;
    }
}
