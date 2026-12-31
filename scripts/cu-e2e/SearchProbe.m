// Standalone macOS dogfood using the actual bridge on a worker thread.
// No system-wide AX hits, taps, screen images, agent, or permission auto-approver.
#import <ApplicationServices/ApplicationServices.h>
static void checked_post(pid_t pid, CGEventRef event);
// Assert at the last boundary, including the release events outside admit().
// Never redirect posts. The separate --command-first experiment changes
// only the flags on the requested down/up pair. An accidental global post must
// fail compilation, not turn into input on the developer's desktop.
#define CGEventPostToPid checked_post
#define CGEventPost(...) _Static_assert(0, "global post forbidden")
#define CYPHER_DC_NO_SYSTEM_INPUT 1
#import "../../crates/desktop-control/macos/bridge.m"
#undef CGEventPost
#undef CGEventPostToPid

static NSTask *child, *shield;
static NSString *bundle;
static _Atomic bool interrupted;
static bool escaped;
static bool veto;
static int vetoes;
static int failures, posts, directed, rejected;
static CypherDcTargetWindow target;
static BOOL coldOnly, rawButton, keyboardButton, strictDrag, cycles;
static BOOL commandFirst, testingPair;
static _Atomic uint32_t watchedWindow, watchedCover;
static _Atomic unsigned orderSamples, orderViolations;

// No metadata, titles, captures, or AX queries for other applications.
static void checkCover(void) {
    uint32_t wid = watchedWindow;
    if (!wid) return;
    CFArrayRef above = CGWindowListCreate(kCGWindowListOptionOnScreenAboveWindow,wid);
    BOOL ok = above && CFArrayContainsValue(above,CFRangeMake(0,CFArrayGetCount(above)),
        (const void *)(uintptr_t)watchedCover);
    if (above) CFRelease(above);
    orderSamples++;
    if (!ok) { orderViolations++; interrupted = true; }
}

static BOOL check(BOOL ok, const char *name) {
    printf("%s %s\n", ok ? "PASS" : "FAIL", name);
    if (!ok) failures++;
    return ok;
}

static NSDictionary *receipt(NSTask *task) {
    NSData *data = [NSData dataWithContentsOfFile:task == shield ? @"shield.json" : @"state.json"];
    NSDictionary *s = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
    return task.running && [s[@"pid"] intValue] == task.processIdentifier ? s : nil;
}

static NSDictionary *state(void) { return receipt(child); }
static NSDictionary *dom(void) { return state()[@"dom"]; }

// Wait only for asynchronous receipts, never resend an operation.
static BOOL until(BOOL (^condition)(void)) {
    for (int i = 0; i < 120 && child.running && shield.running && !interrupted; i++) {
        if (condition()) return YES;
        usleep(25000);
    }
    return NO;
}

static NSRunningApplication *identity(NSTask *task, NSString *identifier) {
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:task.processIdentifier];
    return task.running && !app.terminated && app.finishedLaunching && !app.active &&
        [app.bundleIdentifier isEqual:identifier] &&
        [app.executableURL.URLByResolvingSymlinksInPath.path isEqual:task.executableURL.URLByResolvingSymlinksInPath.path]
        ? app : nil;
}

static void checked_post(pid_t pid, CGEventRef event) {
    CGEventType kind = CGEventGetType(event);
    BOOL keyboard = kind == kCGEventKeyDown || kind == kCGEventKeyUp;
    // Quartz's mouse-only fields 91/92 read zero on scroll-wheel events.
    // For scroll verify the window-number field as well as receiver-side DOM scroll.
    CGEventField windowField = kind == kCGEventScrollWheel ? (CGEventField)51 :
        kCGMouseEventWindowUnderMousePointerThatCanHandleThisEvent;
    NSDictionary *s = state();
    if (!s || pid != child.processIdentifier || pid != (pid_t)target.pid ||
        !identity(child,bundle) || !target.window_id || op.target.window_id != target.window_id ||
        (target.window_id != [s[@"window"] unsignedIntValue] && target.window_id != [s[@"second"] unsignedIntValue]) ||
        (!keyboard && CGEventGetIntegerValueField(event,windowField) != target.window_id) ||
        CGEventGetIntegerValueField(event,kCGEventSourceUserData) != CYPHER_DC_SYNTHETIC_EVENT_TAG) {
        printf("guard refused type=%u pidOK=%d field51=%d field91=%d field92=%d tagOK=%d\n",
               kind,pid==child.processIdentifier,
               CGEventGetIntegerValueField(event,(CGEventField)51)==target.window_id,
               CGEventGetIntegerValueField(event,(CGEventField)91)==target.window_id,
               CGEventGetIntegerValueField(event,(CGEventField)92)==target.window_id,
               CGEventGetIntegerValueField(event,kCGEventSourceUserData)==CYPHER_DC_SYNTHETIC_EVENT_TAG);
        rejected++;
        interrupted = true;
        return;
    }
    if (testingPair && commandFirst) {
        // Standard AppKit inactive-window command-click convention. No key
        // events, focus requests or primer. Not equivalent to a plain click.
        if (kind != kCGEventLeftMouseDown && kind != kCGEventLeftMouseUp) abort();
        CGEventSetFlags(event,kCGEventFlagMaskCommand);
    }
    directed++;
    CGEventPostToPid(pid,event);
}

static bool stop(void *ctx) {
    return interrupted || escaped || !child.running || !shield.running ||
        child.processIdentifier != (pid_t)op.target.pid;
}

static bool admit(void *ctx, void (*send)(void *), void *block) {
    // Independent safety stop for negative tests. Reaching it is a failure:
    // the bridge must already have refused without attempting delivery.
    if (veto) { vetoes++; return false; }
    NSDictionary *s = state();
    if (!s || op.foreground || !approved_bundle(bundle) || !identity(child,bundle) ||
        (op.target.window_id != [s[@"window"] unsignedIntValue] &&
         (!op.target.window_id || op.target.window_id != [s[@"second"] unsignedIntValue])) ||
        stop(ctx)) return false;
    posts++;
    send(block);
    return true;
}

static BOOL bind_window(CGWindowID wid) {
    cypher_dc_leave();
    NSDictionary *s = state();
    if (!wid || (wid != [s[@"window"] unsignedIntValue] && wid != [s[@"second"] unsignedIntValue])) return NO;
    NSDictionary *b = window_info(wid)[@"bounds"];
    target = (CypherDcTargetWindow){child.processIdentifier,wid,[b[@"x"] doubleValue],[b[@"y"] doubleValue],
        [b[@"width"] doubleValue],[b[@"height"] doubleValue],cypher_dc_process_epoch(child.processIdentifier),0};
    return cypher_dc_enter(target,bundle.UTF8String,false,stop,admit,NULL) &&
        window_matches(target.pid,wid,YES);
}

static NSDictionary *inspect(uint64_t generation) {
    char *json = NULL;
    if (cypher_dc_inspect_ui(target.window_id,generation,16,150,getpid(),NULL,0,&json,NULL) || !json) return nil;
    NSData *data = [NSData dataWithBytesNoCopy:json length:strlen(json) freeWhenDone:YES];
    NSDictionary *tree = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
    check(![tree.description containsString:@"NEVER-EXPOSE"],"password value absent");
    return tree[@"root"];
}

static NSDictionary *node(NSDictionary *tree, NSString *label) {
    for (NSString *key in @[@"title",@"label",@"value"]) if ([tree[key] isEqual:label]) return tree;
    for (NSDictionary *branch in tree[@"children"]) {
        NSDictionary *found = node(branch,label);
        if (found) return found;
    }
    return nil;
}

static int key(uint16_t code, uint64_t mods) {
    char *err = NULL;
    int status = cypher_dc_press_hotkey_bg(&target,code,mods,getpid(),NULL,0,&err);
    if (err) { puts(err); free(err); }
    return status;
}

static int chunk(NSString *text) {
    uint16_t units[20];
    if (text.length > 20) abort();
    [text getCharacters:units range:NSMakeRange(0,text.length)];
    char *err = NULL;
    int status = cypher_dc_type_utf16_chunk_bg(&target,units,text.length,getpid(),NULL,0,&err);
    if (err) { puts(err); free(err); }
    return status;
}

static int type(NSString *text) {
    // Rust creates a fresh OperationScope for each type_text and retains it
    // across its chunks. Do not refresh the original window geometry here.
    cypher_dc_leave();
    if (!cypher_dc_enter(target,bundle.UTF8String,false,stop,admit,NULL)) abort();
    return chunk(text);
}

static int click(double x, double y) {
    char *err = NULL;
    int status = cypher_dc_mouse_click_bg(&target,target.origin_x+x,target.origin_y+target.height-y,
        CYPHER_DC_MOUSE_LEFT,1,getpid(),NULL,0,stop,NULL,NULL,NULL,&err);
    if (err) { puts(err); free(err); }
    return status;
}

static int press(uint64_t generation, uint64_t token) {
    char *err = NULL;
    int status = cypher_dc_ax_press(generation,token,getpid(),NULL,0,&err);
    if (err) { puts(err); free(err); }
    return status;
}

static void check_renderer_denials(pid_t renderer, NSDictionary *page) {
    SecCodeRef code = NULL;
    CFDictionaryRef info = NULL;
    NSDictionary *guest = @{(__bridge id)kSecGuestAttributePid:@(renderer)};
    if (!check(trusted_renderer(renderer,nil) && !SecCodeCopyGuestWithAttributes(NULL,
        (__bridge CFDictionaryRef)guest,kSecCSDefaultFlags,&code) &&
        !SecCodeCopySigningInformation(code,kSecCSSigningInformation,&info),"fixture renderer identity")) {
        if (code) CFRelease(code);
        return;
    }
    NSString *identifier = ((__bridge NSDictionary *)info)[(__bridge id)kSecCodeInfoIdentifier];
    CFRelease(info);
    CFRelease(code);
    if (!check(identifier.length && !trusted_renderer(renderer,[NSSet setWithObject:identifier.lowercaseString]),
               "explicit renderer block applies to signature")) return;
    const char *deny[] = {identifier.UTF8String};
    int start = directed;
    veto = true;
    uint64_t button = [node(page,@"Find locally")[@"nativeToken"] unsignedLongLongValue];
    check(button && cypher_dc_ax_press(4,button,getpid(),deny,1,NULL) != 0 && !vetoes,
          "blocked renderer AXPress rejected before gate");
    vetoes = 0;
    double x = target.origin_x+80, y = target.origin_y+target.height-245;
    check(cypher_dc_mouse_click_bg(&target,x,y,CYPHER_DC_MOUSE_LEFT,1,getpid(),deny,1,
        stop,NULL,NULL,NULL,NULL) != 0 && !vetoes,"blocked renderer click rejected before gate");
    vetoes = 0;
    check(cypher_dc_mouse_scroll_bg(&target,x,y,0,-10,getpid(),deny,1,NULL) != 0 && !vetoes,
          "blocked renderer scroll rejected before gate");
    vetoes = 0;
    check(cypher_dc_mouse_move_bg(&target,x,y,getpid(),deny,1,NULL) != 0 && !vetoes,
          "blocked renderer move rejected before gate");
    vetoes = 0;
    CGRect r = ax_rect(node(page,@"Unavailable")[@"bounds"]);
    check(!CGRectIsEmpty(r) && cypher_dc_mouse_click_bg(&target,CGRectGetMidX(r),CGRectGetMidY(r),
        CYPHER_DC_MOUSE_LEFT,1,getpid(),NULL,0,stop,NULL,NULL,NULL,NULL) != 0 && !vetoes,
        "disabled button click rejected before gate");
    vetoes = 0;
    veto = false;
    check(start == directed,"zero events in policy probes");
}

static void on_escape(void *ctx) { escaped = true; }

static BOOL refresh_cycle(int revision) {
    uint64_t gen = 10*revision;
    NSDictionary *old = inspect(gen);
    uint64_t prior = [node(old,@"Find locally")[@"nativeToken"] unsignedLongLongValue];
    uint64_t address = [node(old,@"Local address")[@"nativeToken"] unsignedLongLongValue];
    NSString *local = [NSString stringWithFormat:@"local-%d",revision];
    if (!check(prior && address && !cypher_dc_ax_set_value(gen,address,"",NULL) &&
        until(^BOOL { return [state()[@"address"] isEqual:@""]; }) &&
        !click(80,291) && !type(local) && until(^BOOL { return [state()[@"address"] isEqual:local]; }),
        "fresh local address input")) return NO;
    if (!check(!key(36,0) && until(^BOOL { return [state()[@"revision"] intValue] == revision &&
        [state()[@"submitted"] isEqual:local] && [dom()[@"submits"] isEqual:@0]; }),
        "address Return loads local form once")) return NO;
    int before = posts;
    if (!check(press(gen,prior) == CYPHER_DC_ERR_STALE_REF && posts == before,
        "old document button rejected even without another inspect")) return NO;
    double start = NSProcessInfo.processInfo.systemUptime;
    NSDictionary *page = inspect(++gen);
    NSDictionary *button = node(page,@"Find locally");
    CGRect b = ax_rect(button[@"bounds"]);
    printf("revision=%d first=%d inspectMs=%.1f buttonX=%.0f buttonY=%.0f\n",revision,
        !!button,(NSProcessInfo.processInfo.systemUptime-start)*1000,
        b.origin.x-target.origin_x,target.origin_y+target.height-CGRectGetMidY(b));
    if (!check(button && [node(page,@"Local address")[@"focused"] boolValue] &&
        !key(48,0) && until(^BOOL { return [dom()[@"active"] isEqual:@"q"]; }),
        "refresh first inspection and verified Tab")) return NO;
    NSString *query = @[@"English only", @"中文🙂测试", @"mixed🙂汉字"][revision-1];
    NSString *result = [@"Found: " stringByAppendingString:query];
    if (!check([node(inspect(++gen),@"Page query")[@"focused"] boolValue] && !type(query) &&
        until(^BOOL { return [dom()[@"query"] isEqual:query]; }),"new query, correct focus and value")) return NO;
    uint64_t token = [node(inspect(++gen),@"Find locally")[@"nativeToken"] unsignedLongLongValue];
    int events = directed;
    if (!check(token && !press(gen,token) && until(^BOOL { return [dom()[@"result"] isEqual:result]; }) &&
        directed == events && [dom()[@"submits"] intValue] == 1 && node(inspect(++gen),result),
        "refresh AXPress once with DOM and AX result, zero CG")) return NO;
    return check([state()[@"address"] isEqual:local] && [state()[@"submissions"] intValue] == revision+1 &&
        [dom()[@"query"] isEqual:query] && [dom()[@"submits"] intValue] == 1,"refresh receipts isolated");
}

static void negative_cases(CGWindowID primary, CGWindowID cover) {
    uint64_t button = [node(inspect(99),@"Find locally")[@"nativeToken"] unsignedLongLongValue];
    if (!check(button > 0,"live visible button before wrong-window and move tests")) return;
    AXUIElementRef root = copy_ax_window_for_cg_window(target.pid,primary,CGRectZero,nil);
    AXUIElementRef other = copy_ax_window_for_cg_window(shield.processIdentifier,cover,CGRectZero,nil);
    int before = posts;
    check(root && other && !element_host((AxScope){root,nil},other,root,target.pid) &&
          !valid_ax_action(other) && !trusted_renderer(shield.processIdentifier,nil), "foreign AX owner rejected");
    check(!apple_signed_overlays(@[@{@"pid":@(shield.processIdentifier),@"layer":@20,
                                    @"bundleId":@"com.apple.dock"}]),"spoofed overlay not trusted");
    if (other) CFRelease(other);
    if (root) CFRelease(root);
    check(posts == before,"zero foreign posts");

    check([NSData.data writeToFile:@"add-window" atomically:YES],"second window request");
    if (!check(until(^BOOL { return [state()[@"second"] intValue] > 0; }),"second window created")) return;
    usleep(300000);
    if (!check(bind_window([state()[@"second"] unsignedIntValue]),"bind second same-PID window")) return;
    check(press(99,button) == CYPHER_DC_ERR_STALE_REF && posts == before,
          "live remote button cannot cross to second same-PID window");
    AXUIElementRef second = copy_ax_window_for_cg_window(target.pid,target.window_id,CGRectZero,nil);
    check(second && exact_ax_window(second,target.pid,target.window_id) &&
          !exact_ax_window(second,target.pid,primary),"AX hit distinguishes same-PID windows");
    if (second) CFRelease(second);
    double x = target.origin_x+30, y = target.origin_y+target.height-125;
    check(!cypher_dc_mouse_drag_bg(&target,x,y,x+100,y,CYPHER_DC_MOUSE_LEFT,128,
        getpid(),NULL,0,stop,NULL,NULL) && until(^BOOL {
        return [state()[@"padDown"] intValue] == 1 && [state()[@"padUp"] intValue] == 1 &&
            [state()[@"padMoves"] intValue] > 0 && [state()[@"distance"] intValue] == 100;
    }),"native mouse-only pad receives one drag of 100pt");
    if (!check(!click(80,291) && !type(@"second") && until(^BOOL {
        return [state()[@"other"] isEqual:@"second"];
    }),"second window receives its own input")) return;
    // Deliberately change the active field between chunks without retiring
    // the native text scope. Both fields belong to this same approved window.
    if (!check(!key(48,0) && until(^BOOL { return [state()[@"nextFocused"] boolValue]; }),
               "Tab crosses fields in the same window")) return;
    before = posts;
    check(chunk(@"INVALID") != 0 && posts == before,"previous text scope cannot spill into new field");
    if (!check(bind_window(primary),"rebind original window")) return;
    before = posts;
    check(key(36,0) != 0 && posts == before,"wrong key window, zero Return posts");
    [NSData.data writeToFile:@"move-window" atomically:YES];
    if (!check(until(^BOOL { return [state()[@"moved"] boolValue]; }),"application confirms frame change")) return;
    // No settle delay or additional AX/CG observation before the stale click.
    check(click(80,291) != 0 && posts == before,"moved window invalidates pointer");
    check(press(99,button) == CYPHER_DC_ERR_STALE_REF && posts == before,
          "moved window invalidates button");
    if (!check(bind_window(primary),"bind refreshed geometry")) return;
    check(press(99,button) == CYPHER_DC_ERR_STALE_REF && posts == before,
          "old button geometry not revived by rebinding");
    button = [node(inspect(100),@"Find locally")[@"nativeToken"] unsignedLongLongValue];
    before = posts;
    // Invoke the production callback locally. Never install a tap or post Esc.
    EscMonitorState monitor = {.callback = on_escape};
    CGEventSourceRef tagged = create_tagged_source();
    CGEventRef event = CGEventCreateKeyboardEvent(tagged,53,true);
    esc_event_tap_callback(NULL,kCGEventKeyDown,event,&monitor);
    check(!escaped,"tagged Esc ignored");
    CFRelease(event);
    CFRelease(tagged);
    CGEventSourceRef plain = CGEventSourceCreate(kCGEventSourceStatePrivate);
    event = CGEventCreateKeyboardEvent(plain,53,true);
    check(CGEventGetIntegerValueField(event,kCGEventSourceUserData) == 0,"untagged local Esc fixture");
    esc_event_tap_callback(NULL,kCGEventKeyDown,event,&monitor);
    CFRelease(event);
    CFRelease(plain);
    check(escaped && button && press(100,button) != 0 && click(80,291) != 0 && key(36,0) != 0 && posts == before,
          "Esc callback cancels further delivery");
}

static void diagnose_hit(double x, double y) {
    AXUIElementRef root = AXUIElementCreateApplication(target.pid);
    AXUIElementRef hit = NULL;
    AXError status = AXUIElementCopyElementAtPosition(root,target.origin_x+x,target.origin_y+target.height-y,&hit);
    CFRelease(root);
    if (!hit) { printf("hit status=%d\n",status); return; }
    BOOL embedded = embedded_in_window(hit,target.pid,target.window_id,nil);
    BOOL direct = exact_ax_window(hit,target.pid,target.window_id);
    if (embedded || direct) {
        printf("hit status=%d embedded=%d role=%s actions=%s enabled=%d bounds=%s\n",status,embedded,
               copy_ax_string_attr(hit,kAXRoleAttribute).UTF8String,copy_ax_actions(hit).description.UTF8String,
               copy_ax_bool_attr(hit,kAXEnabledAttribute,NO),copy_ax_bounds(hit).description.UTF8String);
    } else puts("unbound hit");
    CFRelease(hit);
}

static void run(void) {
    if (!check(until(^BOOL { return state() && receipt(shield); }),"disposable children ready")) return;
    pid_t pid = child.processIdentifier;
    NSRunningApplication *app = identity(child,bundle);
    if (!check(app && identity(shield,[bundle stringByAppendingString:@".shield"]) &&
               ![state()[@"window"] intValue],"exact child identities, zero target windows")) return;
    CypherDcTargetWindow initial = {.pid = pid};
    if (!cypher_dc_enter(initial,bundle.UTF8String,false,stop,admit,NULL)) abort();
    if (!check(!reopen_if_windowless(app,false,NULL) && posts == 1 &&
        until(^BOOL { return [state()[@"window"] intValue] > 0 && dom().count > 0; }),
        "nonactivating reopen and local page load")) return;
    check(!reopen_if_windowless(app,false,NULL) && posts == 1 && [state()[@"opens"] intValue] == 1,
          "warm reconnect has no second reopen");
    CGWindowID primary = [state()[@"window"] unsignedIntValue];
    CGWindowID cover = [receipt(shield)[@"window"] unsignedIntValue];
    if (!check(bind_window(primary),"bind primary")) return;
    // Compare IDs only; never request another app's window contents or titles.
    CFArrayRef above = CGWindowListCreate(kCGWindowListOptionOnScreenAboveWindow,primary);
    BOOL covered = above && CFArrayContainsValue(above,CFRangeMake(0,CFArrayGetCount(above)),
        (const void *)(uintptr_t)cover);
    if (above) CFRelease(above);
    if (!check(covered && [window_info(cover)[@"bounds"] isEqual:window_info(primary)[@"bounds"]],
          "opaque fixture above target, identical geometry")) return;
    watchedCover = cover;
    watchedWindow = primary;
    double start = NSProcessInfo.processInfo.systemUptime;
    NSDictionary *cold = inspect(1);
    printf("cold=%d ageMs=%.1f inspectMs=%.1f\n",node(cold,@"Find locally") != nil,
        (start-[state()[@"loaded"] doubleValue])*1000,(NSProcessInfo.processInfo.systemUptime-start)*1000);
    uint64_t address = [node(cold,@"Local address")[@"nativeToken"] unsignedLongLongValue];
    check(address != 0,"native field actionable");
    check(node(cold,@"Find locally") != nil,"cold web inspection");
    if (!node(cold,@"Find locally")) {
        AXUIElementRef w = copy_ax_window_for_cg_window(pid,primary,CGRectZero,nil);
        for (id host in ax_copy_children_array(w)) {
            AXUIElementRef e = (__bridge AXUIElementRef)host;
            if (!owns_element(e,pid,YES) || ![copy_ax_string_attr(e,kAXRoleAttribute) isEqual:@"AXGroup"]) continue;
            double mark = NSProcessInfo.processInfo.systemUptime;
            CFIndex count = 0;
            int polls = 0;
            AXError err;
            do {
                err = AXUIElementGetAttributeValueCount(e,kAXChildrenAttribute,&count);
                polls++;
                if (!err && count) break;
                usleep(3000);
            } while (NSProcessInfo.processInfo.systemUptime-mark < .12);
            id childNode = ax_copy_children_array(e).firstObject;
            pid_t hostPid = element_host((AxScope){w,nil},(__bridge AXUIElementRef)childNode,e,pid);
            printf("after first inspect deltaMs=%.1f polls=%d count=%ld err=%d attached=%d\n",
                (NSProcessInfo.processInfo.systemUptime-mark)*1000,polls,count,err,hostPid && hostPid!=pid);
        }
        if (w) CFRelease(w);
    }
    if (coldOnly) return;
    usleep(300000);
    NSDictionary *warm = inspect(2);
    NSDictionary *find = node(warm,@"Find locally");
    check([find[@"nativeToken"] unsignedLongLongValue] && [find[@"pressOnly"] boolValue] &&
          [find[@"actions"] isEqual:@[@"AXPress"]],"warm web button has press-only reference");
    NSDictionary *off = node(warm,@"Unavailable");
    check(off && ![off[@"enabled"] boolValue] && ![off[@"nativeToken"] unsignedLongLongValue] &&
          ![off[@"actions"] count],"disabled button has no action or reference");
    AXUIElementRef root = copy_ax_window_for_cg_window(pid,primary,CGRectZero,nil);
    if (!check(root != NULL,"window AX root")) return;
    CFTypeRef order = NULL;
    AXUIElementCopyAttributeValue(root,CFSTR("AXChildrenInNavigationOrder"),&order);
    BOOL hasContainer = NO;
    for (id host in CFBridgingRelease(order)) {
        AXUIElementRef candidate = (__bridge AXUIElementRef)host;
        if (owns_element(candidate,pid,YES) && [copy_ax_string_attr(candidate,kAXRoleAttribute) isEqual:@"AXGroup"])
            hasContainer = YES;
    }
    check(hasContainer,"window exposes approved navigation container");
    NSMutableDictionary *tokens = [NSMutableDictionary dictionary];
    NSDictionary *bulk = try_bulk_inspect_ax_window(root,nil,16,300,tokens);
    check(node(bulk,@"Find locally") != nil,"bulk AX sees embedded controls");
    AxWalkCtx walk = {.scope = {root,nil},.max_depth = 16,.max_nodes = 300,.next_token = 1,.elements = tokens};
    check(node(walk_ax_element(root,NULL,0,0,&walk),@"Find locally") != nil,"live walk sees embedded controls");
    CFRelease(root);
    check(cypher_dc_ax_set_value(1,address,"INVALID",NULL) == CYPHER_DC_ERR_STALE_REF &&
          press(2,0) == CYPHER_DC_ERR_STALE_REF && posts == 1,
          "stale and observation-only tokens refused");
    uint64_t current = [node(warm,@"Local address")[@"nativeToken"] unsignedLongLongValue];
    check(!cypher_dc_ax_set_value(2,current,"local",NULL) && until(^BOOL {
        return [state()[@"address"] isEqual:@"local"];
    }),"AppKit AX set value receipt");
    int axPosts = posts;
    check(key(36,0) != 0 && posts == axPosts,"AX value without key window: zero Return posts");
    check(!cypher_dc_ax_set_value(2,current,"",NULL) && until(^BOOL {
        return [state()[@"address"] isEqual:@""];
    }),"AppKit field cleared via verified ref");
    if (!check(!click(80,291) && !type(@"abc") && until(^BOOL {
        return [state()[@"address"] isEqual:@"abc"];
    }),"AppKit address input")) return;
    if (!check(!key(36,0) && until(^BOOL { return [state()[@"submitted"] isEqual:@"abc"]; }),
               "AppKit Return receipt")) return;

    testingPair = YES;
    int status = click(80,245);
    testingPair = NO;
    usleep(200000);
    BOOL focused = [dom()[@"active"] isEqual:@"q"];
    printf("web editor focused=%d downs=%d metaDowns=%d\n",focused,[dom()[@"downs"] intValue],
           [dom()[@"metaDowns"] intValue]);
    check((!status && focused) || (status == CYPHER_DC_ERR_INVALID_ARGUMENT && !focused),
          "editor click result agrees with DOM focus");
    // desktop_act drops the binding on errors. Observe and rebind explicitly,
    // then navigate only from the verified original field, never an assumed focus.
    if (!focused && !check(bind_window(primary) &&
          [node(inspect(3),@"Local address")[@"focused"] boolValue],
          "reinspect confirms original field after ignored click")) return;
    int clickCount = [state()[@"clicks"] intValue];
    if (!focused && !check(!key(48,0) && until(^BOOL { return [dom()[@"active"] isEqual:@"q"]; }),
                           "Tab establishes page focus without additional click")) return;
    check(clickCount == 2 && [state()[@"clicks"] intValue] == clickCount,"exactly two requested clicks before typing");
    AXUIElementRef axApp = AXUIElementCreateApplication(pid);
    CFTypeRef value = NULL;
    AXError error = AXUIElementCopyAttributeValue(axApp,kAXFocusedUIElementAttribute,&value);
    if (value) CFRelease(value);
    CFRelease(axApp);
    printf("focusedWindow=%d applicationReceiverStatus=%d\n",focused_window_id_for_pid(pid)==primary,error);
    id field = unique_receiver(nil);
    pid_t actual = 0;
    check(field && !cypher_spi()->AXUIElementGetActualPid((__bridge AXUIElementRef)field,&actual) &&
          actual > 0 && actual != pid && !valid_ax_action((__bridge AXUIElementRef)field),
          "distinct renderer, unique receiver, no direct mutation");
    check(embedded_in_window((__bridge AXUIElementRef)field,pid,primary,nil) &&
          !embedded_in_window((__bridge AXUIElementRef)field,pid,cover,nil),
          "embedded hit round-trips to exact host window only");
    NSString *query = @"abc中文🙂";
    if (!check(!type(query) && until(^BOOL { return [dom()[@"query"] isEqual:query]; }),
               "web query receipt incl Chinese and emoji")) return;
    NSString *result = [@"Found: " stringByAppendingString:query];
    if (!check(!key(36,0) && until(^BOOL { return [dom()[@"result"] isEqual:result] &&
        [dom()[@"submits"] intValue] == 1; }),"web Return actually submitted")) return;
    NSDictionary *page = inspect(4);
    if (field && embedded_in_window((__bridge AXUIElementRef)field,pid,primary,nil))
        check_renderer_denials(actual,page);
    check(node(page,result) != nil,"result readable via production AX");
    int down = [dom()[@"downs"] intValue], events = directed;
    if (rawButton) {
        diagnose_hit(295,245);
        checkCover();
        if (interrupted) return;
        testingPair = YES;
        int rc = click(295,245);
        testingPair = NO;
        checkCover();
        check(!rc && until(^BOOL { return [dom()[@"submits"] intValue] == 2 &&
            [dom()[@"downs"] intValue] == down+1; }),"web button mouse submission");
        printf("AppKit mouse %s DOM metaDowns=%d metaClicks=%d\n",[state()[@"mouse"] description].UTF8String,
               [dom()[@"metaDowns"] intValue],[dom()[@"metaClicks"] intValue]);
        check(directed == events+2 && [state()[@"mouse"][@"command"] boolValue] == commandFirst,
              "one mouse pair, receiver confirms requested modifier");
    } else if (keyboardButton) {
        if (!check(!key(48,kCGEventFlagMaskAlternate) && until(^BOOL {
            return [dom()[@"active"] isEqual:@"find"];
        }),"Option-Tab focuses button")) return;
        int count = [dom()[@"submits"] intValue];
        if (!check(!key(49,0) && until(^BOOL { return [dom()[@"submits"] intValue] == count+1 &&
            [dom()[@"result"] isEqual:result]; }),"Space activates focused button")) return;
    } else {
        uint64_t button = [node(page,@"Find locally")[@"nativeToken"] unsignedLongLongValue];
        int before = posts;
        const char *deny[] = {bundle.UTF8String};
        check(press(2,[find[@"nativeToken"] unsignedLongLongValue]) == CYPHER_DC_ERR_STALE_REF &&
            cypher_dc_ax_set_value(4,button,"INVALID",NULL) == CYPHER_DC_ERR_INVALID_ARGUMENT &&
            cypher_dc_ax_press(4,button,getpid(),deny,1,NULL) == CYPHER_DC_ERR_APP_BLOCKED &&
            actual > 0 && cypher_dc_ax_press(4,button,actual,NULL,0,NULL) == CYPHER_DC_ERR_STALE_REF &&
            cypher_dc_ax_press(4,button,pid,NULL,0,NULL) == CYPHER_DC_ERR_SELF_BLOCKED && posts == before,
            "stale / write / blocked / self denied before press");
        check(!press(4,button) && until(^BOOL { return [dom()[@"submits"] intValue] == 2; }),
              "web button AXPress submission");
        check(press(4,button) == CYPHER_DC_ERR_STALE_REF && posts == before+1 && directed == events,
              "one-shot press cannot replay, zero CG events");
    }
    printf("button=%s events=%d downsDelta=%d submits=%d queryFocus=%d buttonFocus=%d\n",
        commandFirst?"command":rawButton?"mouse":keyboardButton?"keyboard":"AXPress",directed-events,
        [dom()[@"downs"] intValue]-down,[dom()[@"submits"] intValue],
        [dom()[@"active"] isEqual:@"q"],[dom()[@"active"] isEqual:@"find"]);
    if (!check([dom()[@"submits"] intValue] == 2 && [dom()[@"result"] isEqual:result],
               "exactly one button submit with correct result")) return;
    if (rawButton || strictDrag) {
        double x = target.origin_x+30, y = target.origin_y+target.height-35;
        int before = directed;
        char *err = NULL;
        int status = cypher_dc_mouse_drag_bg(&target,x,y,x+100,y,CYPHER_DC_MOUSE_LEFT,128,
            getpid(),NULL,0,stop,NULL,&err);
        if (err) { puts(err); free(err); }
        if (strictDrag) check(!status && until(^BOOL {
                return [dom()[@"padDown"] intValue] == 1 && [dom()[@"padUp"] intValue] == 1 &&
                       [dom()[@"distance"] intValue] == 100;
            }) && directed-before > 2, "mouse-only surface gets down, drag to exact end and up");
        else check(status == CYPHER_DC_ERR_INVALID_ARGUMENT && directed == before &&
                   ![dom()[@"padDown"] intValue],"embedded drag rejected before mouseDown");
        printf("drag events=%d padDown=%d padUp=%d distance=%d\n",directed-before,
            [dom()[@"padDown"] intValue],[dom()[@"padUp"] intValue],[dom()[@"distance"] intValue]);
        printf("AppKit drags=%d x=%d DOM moves=%d lastX=%d upX=%d buttons=%d\n",
            [state()[@"drags"] intValue],[state()[@"dragX"] intValue],[dom()[@"moves"] intValue],
            [dom()[@"lastX"] intValue],[dom()[@"upX"] intValue],[dom()[@"buttons"] intValue]);
    }
    BOOL viaKey = !rawButton;
    NSDictionary *notesBounds = node(inspect(5),@"Notes")[@"bounds"];
    double notesY = target.origin_y+target.height-[notesBounds[@"y"] doubleValue]-[notesBounds[@"height"] doubleValue]/2;
    printf("textarea y=%.1f\n",notesY);
    testingPair = !viaKey;
    int notesStatus = viaKey ? key(48,0) : click(80,notesY);
    testingPair = NO;
    if (!check(!notesStatus &&
               until(^BOOL { return [dom()[@"active"] isEqual:@"notes"]; }),
               viaKey ? "Tab focuses textarea" : "click focuses textarea")) return;
    NSString *prefix = @"你好🙂\nabcdefghijklmno";
    NSString *suffix = @"第二行🙂";
    NSString *notes = [prefix stringByAppendingString:suffix];
    check(!type(prefix) && !chunk(suffix) && until(^BOOL { return [dom()[@"notes"] isEqual:notes]; }),
          "multiline Chinese + emoji receipt");
    check(!cypher_dc_mouse_scroll_bg(&target,target.origin_x+80,target.origin_y+150,0,-140,
          getpid(),NULL,0,NULL) && until(^BOOL { return [dom()[@"scroll"] intValue] > 0; }),
          "page actually scrolled");
    check(!key(48,0) && until(^BOOL { return [dom()[@"active"] isEqual:@"locked"]; }),
          "Tab reaches protected control");
    int before = posts;
    check(type(@"BLOCKED") != 0 && posts == before,"password input denied");
    check([dom()[@"submits"] intValue] == 2 && [dom()[@"query"] isEqual:query] &&
        ![dom()[@"offClicks"] intValue] && [dom()[@"result"] isEqual:result],
        "no late or disabled submit and no cross-write");
    // Start fresh at the top after the prior scroll; do not address a
    // control outside the visible viewport.
    if (!check(!cypher_dc_mouse_scroll_bg(&target,target.origin_x+80,target.origin_y+150,0,500,
        getpid(),NULL,0,NULL) && until(^BOOL { return [dom()[@"scroll"] isEqual:@0]; }),
        "return to visible controls")) return;
    if (cycles) {
        for (int i=1;i<=3;i++) if (!refresh_cycle(i)) return;
    }
    negative_cases(primary,cover);
    cypher_dc_leave();
    check([state()[@"submissions"] intValue] == (cycles ? 4 : 1) &&
          [state()[@"address"] isEqual:cycles ? @"local-3" : @"abc"] &&
          [state()[@"next"] isEqual:@""] &&
          [state()[@"other"] isEqual:@"second"],"no cross-field or duplicate address submission");
}

static NSTask *launch(NSString *path, NSArray *args) {
    NSTask *task = [NSTask new];
    task.executableURL = [NSURL fileURLWithPath:path];
    task.arguments = args;
    [task launch];
    return task;
}

int main(int argc, char **argv) {
    @autoreleasepool {
        setbuf(stdout,NULL);
        if (argc < 2 || !AXIsProcessTrusted()) { puts("BLOCKED: AX"); return 2; }
        bundle = @(argv[1]);
        coldOnly = argc == 3 && !strcmp(argv[2],"--cold-only");
        commandFirst = argc == 3 && !strcmp(argv[2],"--command-first");
        rawButton = commandFirst || (argc == 3 && (!strcmp(argv[2],"--raw") || !strcmp(argv[2],"--accept-first")));
        keyboardButton = argc == 3 && !strcmp(argv[2],"--keyboard");
        cycles = argc == 3 && !strcmp(argv[2],"--cycles");
        strictDrag = argc == 3 && !strcmp(argv[2],"--strict-drag");
        [NSWorkspace.sharedWorkspace.notificationCenter addObserverForName:NSWorkspaceDidActivateApplicationNotification
            object:nil queue:nil usingBlock:^(NSNotification *note) { interrupted = true; }];
        double x,y;
        if (!cypher_dc_current_cursor_position(&x,&y)) return 2;
        __block BOOL done = NO;
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
            @autoreleasepool {
                check(bounded_main_hit(^BOOL { return NSThread.isMainThread; }),"worker query reaches main");
                dispatch_async(dispatch_get_main_queue(), ^{ usleep(190000); });
                __block BOOL ran = NO;
                BOOL accepted = bounded_main_hit(^BOOL { ran = YES; return YES; });
                check(!accepted && bounded_main_hit(^BOOL { return !ran; }),"expired main query discarded");
                check(!bounded_main_hit(^BOOL { usleep(190000); return YES; }) &&
                    bounded_main_hit(^BOOL { return NSThread.isMainThread; }),"late result cannot authorize next hit");
            }
            dispatch_async(dispatch_get_main_queue(), ^{ done = YES; });
        });
        while (!done) [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:.008]];
        done = NO;
        shield = launch(@"Shield.app/Contents/MacOS/Search",@[@"--shield"]);
        child = launch(@"Search.app/Contents/MacOS/Search",commandFirst ? @[] : strictDrag ? @[@"--accept-first"] :
            (argc == 3 ? @[@(argv[2])] : @[]));
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
            @autoreleasepool {
                run();
                cypher_dc_leave();
                cypher_dc_ax_clear_refs();
            }
            dispatch_async(dispatch_get_main_queue(), ^{ done = YES; });
        });
        int samples = 0;
        uint64_t previous = clock_gettime_nsec_np(CLOCK_UPTIME_RAW), maxGap = 0;
        while (!done) {
            @autoreleasepool {
                [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:.008]];
                checkCover();
                double sx,sy;
                if (!cypher_dc_current_cursor_position(&sx,&sy) || sx != x || sy != y) interrupted = true;
                uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
                maxGap = MAX(maxGap,now-previous);
                previous = now;
                samples++;
            }
        }
        NSDictionary *s = receipt(shield);
        printf("orderSamples=%u violations=%u becameKey=%d coverKey=%d\n",orderSamples,orderViolations,
               [state()[@"becameKey"] intValue],[s[@"becameKey"] intValue]);
        check(orderSamples && !orderViolations && ![state()[@"becameKey"] intValue] &&
              ![s[@"becameKey"] intValue],"fixture order preserved and neither window became key");
        check(s && ![s[@"clicks"] intValue] && ![s[@"keys"] intValue] && ![s[@"scrolls"] intValue],
              "shield zero input");
        check(!interrupted && ![state()[@"activations"] intValue] && ![s[@"activations"] intValue],
              "no activation or cursor drift");
        check((coldOnly ? directed == 0 : directed > 0) && !rejected,"all tagged event destinations verified");
        printf("samples=%d maxGapMs=%.1f directed=%d rejected=%d failures=%d\n",
               samples,maxGap/1e6,directed,rejected,failures);
        for (NSTask *task in @[child,shield]) {
            if (task.running) [task terminate];
            [task waitUntilExit];
        }
        return interrupted || rejected ? 3 : failures ? 1 : 0;
    }
}
