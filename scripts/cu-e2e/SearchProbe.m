// Standalone native bridge dogfood; intentionally not part of unattended cargo tests.
#import "../../crates/desktop-control/macos/bridge.m"
#import <Security/Security.h>

static NSTask *child;
static NSString *bundle;
static _Atomic bool interrupted;
static int failures, posts;

static void check(BOOL ok, const char *name) {
    printf("%s %s\n", ok ? "PASS" : "FAIL", name);
    if (!ok) failures++;
}

static NSDictionary *state(void) {
    NSData *data = [NSData dataWithContentsOfFile:@"state.json"];
    NSDictionary *s = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
    return [s[@"pid"] intValue] == child.processIdentifier ? s : nil;
}

static BOOL until(BOOL (^condition)(void)) {
    for (int i = 0; i < 120 && child.running && !interrupted; i++) {
        if (condition()) return YES;
        usleep(25000);
    }
    return NO;
}

static bool stop(void *ctx) {
    return interrupted || !child.running || child.processIdentifier != (pid_t)op.target.pid;
}

static bool admit(void *ctx, void (*send)(void *), void *block) {
    if (stop(ctx) || op.foreground || !approved_bundle(bundle) ||
        [state()[@"window"] unsignedIntValue] != op.target.window_id) return false;
    posts++;
    send(block);
    return true;
}

static id attr(AXUIElementRef e, CFStringRef name) {
    CFTypeRef value = NULL;
    if (e) AXUIElementCopyAttributeValue(e, name, &value);
    return CFBridgingRelease(value);
}

static void diagnose(AXUIElementRef e, AXUIElementRef parent, AXUIElementRef root, int depth) {
    if (!e || depth > 12) return;
    pid_t logical = 0, actual = 0;
    CGWindowID w = 0;
    AXUIElementGetPid(e, &logical);
    int ax = cypher_spi()->AXUIElementGetActualPid(e, &actual);
    if (logical != child.processIdentifier || actual <= 0) return;
    cypher_spi()->AXUIElementGetWindow(e, &w);
    id back = attr(e, kAXParentAttribute), window = attr(e, kAXWindowAttribute);
    printf("%*s%s/%s remote=%d parent=%d direct=%d window=%d focused=%d actualStatus=%d owns=%d\n", depth, "",
        [attr(e,kAXRoleAttribute) UTF8String], [attr(e,kAXSubroleAttribute) UTF8String],
        actual != logical, [back isEqual:(__bridge id)parent], w == op.target.window_id,
        [window isEqual:(__bridge id)root], [attr(e,kAXFocusedAttribute) boolValue],ax,owns_element(e,logical,YES));
    if (actual != logical && owns_element(parent, logical, NO)) {
        pid_t (*responsible)(pid_t) = dlsym(RTLD_DEFAULT,"responsibility_get_pid_responsible_for_pid");
        printf("responsible=host:%d\n", responsible && responsible(actual) == logical);
        SecCodeRef code = NULL;
        if (!SecCodeCopyGuestWithAttributes(NULL,(__bridge CFDictionaryRef)@{(__bridge id)kSecGuestAttributePid:@(actual)},0,&code)) {
            CFDictionaryRef info = NULL;
            if (!SecCodeCopySigningInformation(code,kSecCSSigningInformation,&info)) {
                NSDictionary *ent = ((__bridge NSDictionary *)info)[(__bridge id)kSecCodeInfoEntitlementsDict];
                for (NSString *key in ent) if ([key containsString:@"webkit"]) puts(key.UTF8String);
                CFRelease(info);
            }
            CFRelease(code);
        }
    }
    for (id c in attr(e,kAXChildrenAttribute))
        diagnose((__bridge AXUIElementRef)c,e,root,depth+1);
}

static void keyboard(void) {
    AXUIElementRef app = AXUIElementCreateApplication(child.processIdentifier);
    CFTypeRef receiver = NULL;
    AXError err = AXUIElementCopyAttributeValue(app,kAXFocusedUIElementAttribute,&receiver);
    printf("focusedWindow=%d receiver=%d role=%s\n",
        focused_window_id_for_pid(child.processIdentifier) == op.target.window_id,
        err, [attr((AXUIElementRef)receiver,kAXRoleAttribute) UTF8String]);
    if (receiver) CFRelease(receiver);
    CFRelease(app);
}

static void run(void) {
    if (!until(^BOOL { return state() != nil; })) { check(NO,"child ready"); return; }
    pid_t pid = child.processIdentifier;
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    if (![app.bundleIdentifier isEqual:bundle] ||
        ![app.executableURL.URLByResolvingSymlinksInPath.path isEqual:child.executableURL.URLByResolvingSymlinksInPath.path] ||
        app.active || [state()[@"window"] intValue] != 0 || !app.finishedLaunching) {
        check(NO,"launch identity/inactive"); return;
    }
    CypherDcTargetWindow t = {.pid = pid};
    cypher_dc_enter(t, bundle.UTF8String, false, stop, admit, NULL);
    char *err = NULL;
    int status = reopen_if_windowless(app, false, &err);
    if (status || posts != 1 || !until(^BOOL { return [state()[@"window"] intValue] > 0; })) {
        printf("reopen status=%d posts=%d err=%s\n", status, posts, err);
        check(NO,"reopen"); return;
    }
    check([state()[@"opens"] intValue] == 1, "reopen once");
    check(reopen_if_windowless(app,false,NULL) == 0 && posts == 1, "reconnect");
    cypher_dc_leave();
    check(until(^BOOL { return [state()[@"dom"] count] > 0; }), "local page loaded");
    usleep(300000);
    t.window_id = [state()[@"window"] unsignedIntValue];
    NSDictionary *b = window_info(t.window_id)[@"bounds"];
    t.origin_x = [b[@"x"] doubleValue]; t.origin_y = [b[@"y"] doubleValue];
    t.width = [b[@"width"] doubleValue]; t.height = [b[@"height"] doubleValue];
    cypher_dc_enter(t, bundle.UTF8String, false, stop, admit, NULL);
    if (!window_matches(pid,t.window_id,YES)) {
        NSDictionary *win = window_info(t.window_id);
        printf("pid=%d approved=%d layer=%d onscreen=%d sameBounds=%d cancelled=%d\n",
            [win[@"pid"] intValue] == pid, approved_bundle(win[@"bundleId"]), [win[@"layer"] intValue],
            [win[@"isOnScreen"] boolValue], [b isEqual:win[@"bounds"]],cancelled());
        check(NO,"binding"); return;
    }
    AXUIElementRef root = copy_ax_window_for_cg_window(pid,t.window_id,CGRectZero,nil);
    if (!root || !cypher_spi()->AXUIElementGetActualPid) { check(NO,"AX window"); return; }
    attr(root,kAXChildrenAttribute);
    usleep(300000);
    for (id c in attr(root,kAXChildrenAttribute)) attr((__bridge AXUIElementRef)c,kAXChildrenAttribute);
    char *json = NULL;
    status = cypher_dc_inspect_ui(t.window_id,1,16,150,getpid(),NULL,0,&json,&err);
    printf("inspect=%d error=%s windowMatch=%d interrupted=%d\n",status,err,window_matches(pid,t.window_id,YES),interrupted);
    check(!status && json && strstr(json,"Local address"), "native field in production AX");
    check(!status && json && strstr(json,"Find locally"), "web button in production AX");
    check(!status && json && !strstr(json,"NEVER-EXPOSE"), "no password");
    free(json);
    keyboard();
    int start = posts;
    check(cypher_dc_press_hotkey_bg(&t,36,0,getpid(),NULL,0,&err) != 0 && posts == start,
          "unfocused Return refused");
    double x = t.origin_x+80, y = t.origin_y+t.height-245;
    status = cypher_dc_mouse_click_bg(&t,x,y-46,0,1,getpid(),NULL,0,stop,NULL,NULL,&err);
    usleep(150000);
    keyboard();
    uint16_t text[] = {'a','b','c'};
    status = cypher_dc_type_utf16_chunk_bg(&t,text,3,getpid(),NULL,0,&err);
    printf("type=%d %s\n",status,err);
    usleep(200000);
    check(!status && [state()[@"address"] isEqual:@"abc"],"address input receipt");
    status = cypher_dc_press_hotkey_bg(&t,36,0,getpid(),NULL,0,&err);
    printf("return=%d %s\n",status,err);
    usleep(200000);
    check(!status && [state()[@"submitted"] isEqual:@"abc"],"address Return receipt");
    printf("keyDown=%d\n",[state()[@"keys"] intValue]);
    AXUIElementRef at = NULL;
    int hit = AXUIElementCopyElementAtPosition(root,x,y,&at);
    printf("window hit=%d %s\n",hit,[attr(at,kAXRoleAttribute) UTF8String]);
    if (at) CFRelease(at);
    status = cypher_dc_mouse_click_bg(&t,x,y,0,1,getpid(),NULL,0,stop,NULL,NULL,&err);
    usleep(250000);
    printf("click status=%d count=%d local=%s responder=%s\n",status,[state()[@"clicks"] intValue],
        [state()[@"point"] UTF8String],[state()[@"responder"] UTF8String]);
    check(status || [state()[@"dom"][@"active"] isEqual:@"q"],"no false page focus success");
    keyboard();
    status = cypher_dc_press_hotkey_bg(&t,48,0,getpid(),NULL,0,&err);
    usleep(300000);
    printf("Tab=%d active=%s responder=%s\n",status,[state()[@"dom"][@"active"] UTF8String],[state()[@"responder"] UTF8String]);
    keyboard();
    diagnose(root,NULL,root,0);
    status = cypher_dc_type_utf16_chunk_bg(&t,text,3,getpid(),NULL,0,&err);
    printf("after Tab type=%d %s\n",status,err);
    usleep(200000);
    check(!status && [state()[@"dom"][@"query"] isEqual:@"abc"],"page input receipt");
    status = cypher_dc_press_hotkey_bg(&t,36,0,getpid(),NULL,0,&err);
    usleep(200000);
    check(!status && [state()[@"dom"][@"result"] isEqual:@"Found: abc"],"page Return receipt");
    status = cypher_dc_mouse_click_bg(&t,x+215,y,0,1,getpid(),NULL,0,stop,NULL,NULL,&err);
    usleep(250000);
    printf("submits=%d\n",[state()[@"dom"][@"submits"] intValue]);
    check(!status && [state()[@"dom"][@"submits"] intValue] == 2,"page button receipt");
    status = cypher_dc_mouse_scroll_bg(&t,x,y+80,0,-140,getpid(),NULL,0,&err);
    usleep(350000);
    check(!status && [state()[@"dom"][@"scroll"] intValue] > 0,"page scroll receipt");
    CFRelease(root);
    cypher_dc_leave();
}

int main(int argc, char **argv) {
    @autoreleasepool {
        setbuf(stdout,NULL);
        if (argc != 2 || !AXIsProcessTrusted()) { puts("BLOCKED: AX"); return 2; }
        bundle = @(argv[1]);
        child = [NSTask new];
        child.executableURL = [NSURL fileURLWithPath:@"Search.app/Contents/MacOS/Search"];
        [NSWorkspace.sharedWorkspace.notificationCenter addObserverForName:NSWorkspaceDidActivateApplicationNotification
            object:nil queue:nil usingBlock:^(NSNotification *note) { interrupted = true; }];
        double x,y;
        if (!cypher_dc_current_cursor_position(&x,&y)) return 2;
        [child launch];
        __block BOOL done = NO;
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
            @autoreleasepool { run(); }
            dispatch_async(dispatch_get_main_queue(), ^{ done = YES; });
        });
        int samples = 0;
        while (!done) {
            @autoreleasepool {
                [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:.008]];
                double sx,sy;
                if (!cypher_dc_current_cursor_position(&sx,&sy) || sx != x || sy != y) interrupted = true;
                samples++;
            }
        }
        check(!interrupted && ![state()[@"activations"] intValue], "no activation or cursor drift");
        printf("samples=%d failures=%d\n",samples,failures);
        if (child.running) [child terminate];
        [child waitUntilExit];
        return failures ? 1 : 0;
    }
}
