// Included by bridge.m. Only run inside a pinned, approved operation. A CG
// window is a pixel space, not necessarily an AXWindows entry. AXWindow can
// legitimately name the host even on every control of a separate sheet.
static NSString *copy_ax_string_attr(AXUIElementRef, CFStringRef);
static BOOL copy_ax_bool_attr(AXUIElementRef, CFStringRef, BOOL);
static NSDictionary *copy_ax_bounds(AXUIElementRef);
static BOOL ax_link(AXUIElementRef, CFStringRef, AXUIElementRef);
static CGRect ax_rect(NSDictionary *);

static AXUIElementRef as_ax(id value) {
    return value && CFGetTypeID((__bridge CFTypeRef)value) == AXUIElementGetTypeID()
        ? (__bridge AXUIElementRef)value : NULL;
}

static CGWindowID surface_id(id element, pid_t pid) {
    CGWindowID wid = 0;
    AXUIElementRef ax = as_ax(element);
    const CypherSpiTable *spi = cypher_spi();
    return direct_ax_owner(ax,pid) && spi->AXUIElementGetWindow &&
        !spi->AXUIElementGetWindow(ax,&wid) ? wid : 0;
}

static id surface_attr(AXUIElementRef ax, CFStringRef attr) {
    CFTypeRef value = NULL;
    if (!ax || AXUIElementCopyAttributeValue(ax,attr,&value)) return nil;
    return CFBridgingRelease(value);
}

static BOOL surface_frame(id element, pid_t pid, NSDictionary **frame) {
    CGWindowID wid = surface_id(element,pid);
    NSDictionary *win = window_info(wid);
    if (!wid || [win[@"pid"] intValue] != pid || !approved_bundle(win[@"bundleId"]) ||
        [win[@"layer"] intValue] != 0 || ![win[@"isOnScreen"] boolValue]) return NO;
    NSDictionary *ax = copy_ax_bounds(as_ax(element));
    if (!ax) return NO;
    for (NSString *key in @[@"x",@"y",@"width",@"height"])
        if (fabs([win[@"bounds"][key] doubleValue]-[ax[key] doubleValue]) >= 1) return NO;
    *frame = win[@"bounds"];
    return YES;
}

// AXWindow and AXTopLevelUIElement are not interchangeable. On a popover
// both can even refer to the document. For independent ref/hit queries
// prove the actual live chain back to this distinct, verified CG surface.
static BOOL surface_member(NSDictionary *resolved, AXUIElementRef elem, pid_t pid) {
    if ([resolved[@"kind"] isEqual:@"window"]) return YES;
    id cursor = (__bridge id)elem;
    id root = resolved[@"element"];
    for (unsigned n = 0; n < 24 && !cancelled(); ++n) {
        if ([cursor isEqual:root]) return YES;
        if (surface_id(cursor,pid) != [resolved[@"windowId"] unsignedIntValue]) return NO;
        id parent = surface_attr(as_ax(cursor),kAXParentAttribute);
        if (!direct_ax_owner(as_ax(parent),pid)) return NO;
        id children = surface_attr(as_ax(parent),kAXChildrenAttribute);
        if (![children isKindOfClass:NSArray.class] || ![children containsObject:cursor]) return NO;
        cursor = parent;
    }
    return NO;
}

// Keep only bounded AX identities and geometry, never labels, values or
// pixels. Equal numeric window IDs do not imply equal accessibility objects.
static os_unfair_lock surface_lock = OS_UNFAIR_LOCK_INIT;
static NSMutableDictionary *surface_handles;
static uint64_t surface_serial;
static uint64_t surface_stamp(uint64_t wid, NSArray *identity) {
    os_unfair_lock_lock(&surface_lock);
    if (!surface_handles) surface_handles = [NSMutableDictionary dictionary];
    NSArray *previous = surface_handles[@(wid)];
    if (![previous.firstObject isEqual:identity]) {
        if (surface_handles.count >= 64) [surface_handles removeAllObjects];
        previous = @[identity,@(++surface_serial)];
        surface_handles[@(wid)] = previous;
    }
    uint64_t stamp = [previous.lastObject unsignedLongLongValue];
    os_unfair_lock_unlock(&surface_lock);
    return stamp;
}

static BOOL system_decision_active(void) {
    // Process metadata only. Never inspect a foreign agent's AX tree.
    // Clicking Continue makes Cypher active; loss of foreground alone is
    // not proof that a previously observed security broker has gone away.
    static _Atomic int32_t pendingBroker;
    for (NSString *bundle in @[@"com.apple.SecurityAgent",@"com.apple.CoreServicesUIAgent",
            @"com.apple.UserNotificationCenter",@"com.apple.usernotifications.UserNotificationsUI",
            @"com.apple.LocalAuthentication.UIAgent",@"com.apple.TCCUIService"]) {
        for (NSRunningApplication *agent in [NSRunningApplication runningApplicationsWithBundleIdentifier:bundle]) {
            if (agent.terminated || agent.processIdentifier <= 0) continue;
            if (agent.active) {
                atomic_store(&pendingBroker,agent.processIdentifier);
                return YES;
            }
            if (agent.processIdentifier != atomic_load(&pendingBroker)) continue;
            NSArray *rows = CFBridgingRelease(CGWindowListCopyWindowInfo(
                kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,0));
            if (!rows) return YES;
            for (NSDictionary *row in rows) {
                if ([row[(__bridge id)kCGWindowOwnerPID] intValue] == agent.processIdentifier &&
                    [row[(__bridge id)kCGWindowLayer] intValue] >= 0 &&
                    [row[(__bridge id)kCGWindowAlpha] doubleValue] > 0) return YES;
            }
            int32_t pid = agent.processIdentifier;
            atomic_compare_exchange_strong(&pendingBroker,&pid,0);
        }
    }
    return NO;
}

static NSString *decision_signal(NSString *label) {
    if (!label.length) return nil;
    NSString *s = [label stringByFoldingWithOptions:NSCaseInsensitiveSearch |
        NSDiacriticInsensitiveSearch | NSWidthInsensitiveSearch locale:nil].lowercaseString;
    for (NSString *part in @[@"notification",@"通知",@"알림",@"benachrichtigung",@"notificaci",
                              @"notifica",@"уведомлен",@"melding"])
        if ([s containsString:part]) return @"notifications";
    for (NSString *part in @[@"location",@"定位",@"位置",@"所在地",@"위치",@"standort",@"localis",
                              @"ubicacion",@"localiza",@"местополож"])
        if ([s containsString:part]) return @"location";
    for (NSString *part in @[@"permission",@"access to",@"access your",@"privacy",@"allow",@"don't allow",
            @"don’t allow",@"consent",@"authorize",@"grant access",@"microphone",@"camera",@"contacts",
            @"screen recording",@"accessibility",@"tracking",@"password",@"touch id",@"权限",@"許可",
            @"许可",@"允許",@"允许",@"授权",@"授權",@"访问",@"存取",@"隐私",@"隱私",@"通讯录",
            @"相机",@"麦克风",@"密码",@"アクセス",@"허용",@"erlaub",@"autoriser",@"autorizar",
            @"permitir",@"consenti",@"разреш",@"toestaan",@"доступ",@"دخول",
            @"السماح",@"السماحيات",@"अनुमति",@"izin ver",@"acceso",
            @"files and folders",@"bluetooth",@"local network",@"calendar access",@"full disk",
            @"authorization",@"authorisation",@"authrequest",@"privacyprompt",@"tccservice",
            @"录屏",@"屏幕录制",@"相册",@"照片权限",@"本地网络",@"蓝牙",@"跟踪"])
        if ([s containsString:part]) return @"sensitive";
    return nil;
}

static NSString *surface_kind(AXUIElementRef ax, NSString *role) {
    if ([role isEqual:@"AXSheet"]) return @"sheet";
    if ([role isEqual:@"AXPopover"]) return @"popover";
    if ([role isEqual:@"AXDialog"] || [role isEqual:@"AXAlert"]) return @"dialog";
    if (![role isEqual:@"AXWindow"]) return nil;
    NSString *sub = copy_ax_string_attr(ax,kAXSubroleAttribute);
    if ([sub isEqual:@"AXDialog"] || [sub isEqual:@"AXSystemDialog"] || [sub isEqual:@"AXAlert"] ||
        copy_ax_bool_attr(ax,kAXModalAttribute,NO)) return @"dialog";
    return @"window";
}

// Walk only direct-owner UI. No editor values, no renderer/foreign reads.
// In particular an NSPopover can be under its anchor, not a direct child of
// the window, and its AXTopLevelUIElement can still be the host.
typedef struct {
    pid_t pid;
    CGWindowID focused;
    uint64_t deadline;
    unsigned left;
    __unsafe_unretained NSMutableDictionary *nodes;
} SurfaceWalk;

static BOOL collect_surface(SurfaceWalk *walk, id element, NSMutableDictionary *surface,
                            unsigned depth) {
    if (cancelled() || depth > 24 || !walk->left ||
        clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= walk->deadline) return NO;
    walk->left--;
    AXUIElementRef ax = as_ax(element);
    AXUIElementSetMessagingTimeout(ax,0.07f);
    NSString *role = copy_ax_string_attr(ax,kAXRoleAttribute);
    if (!role.length) return NO;
    BOOL attached = ![surface[@"kind"] isEqual:@"window"];
    if (attached && [copy_ax_string_attr(ax,kAXSubroleAttribute) isEqual:@"AXSystemDialog"])
        surface[@"decision"] = @"system";
    if ([role isEqual:@"AXSecureTextField"] ||
        [copy_ax_string_attr(ax,kAXSubroleAttribute) isEqual:@"AXSecureTextField"]) {
        if (attached) surface[@"decision"] = @"sensitive";
        return YES;
    }
    BOOL button = [role isEqual:@"AXButton"] || [role isEqual:@"AXRadioButton"] ||
                  [role isEqual:@"AXCheckBox"];
    if (button || (attached && ([role isEqual:@"AXStaticText"] || element == surface[@"element"]))) {
        NSArray *labels = @[copy_ax_string_attr(ax,kAXTitleAttribute) ?: @"",
            copy_ax_string_attr(ax,kAXDescriptionAttribute) ?: @"",
            [role isEqual:@"AXStaticText"] ? (copy_ax_string_attr(ax,kAXValueAttribute) ?: @"") : @""];
        NSString *identifier = copy_ax_string_attr(ax,kAXIdentifierAttribute);
        NSString *idSignal = decision_signal(identifier);
        if (idSignal && (attached || [idSignal isEqual:@"sensitive"])) surface[@"decision"] = idSignal;
        for (NSString *label in labels) {
            if (button && label.length) surface[@"named"] = @YES;
            NSString *signal = decision_signal(label);
            if (signal && (attached || [signal isEqual:@"sensitive"] ||
                [label.lowercaseString containsString:@"enable"] || [label containsString:@"开启"])) {
                if (!surface[@"decision"] || ![signal isEqual:@"sensitive"]) surface[@"decision"] = signal;
            }
        }
    }
    CFTypeRef value = NULL;
    AXError status = AXUIElementCopyAttributeValue(ax,kAXChildrenAttribute,&value);
    NSArray *children = CFBridgingRelease(value);
    if (status == kAXErrorNoValue || status == kAXErrorAttributeUnsupported) return YES;
    if (status || ![children isKindOfClass:NSArray.class] || children.count > walk->left) return NO;
    // AppKit inserts AXSheet amongst the host's document controls. Once
    // present, don't require the obscured document (a map, web page, etc.)
    // to be traversable, and don't classify its buttons as the decision.
    BOOL hasSheet = NO;
    if (!depth) for (id child in children) {
        if (direct_ax_owner(as_ax(child),walk->pid) &&
            [copy_ax_string_attr(as_ax(child),kAXRoleAttribute) isEqual:@"AXSheet"]) {
            hasSheet = YES;
            break;
        }
    }
    for (id child in children) {
        if (cancelled() || clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= walk->deadline) return NO;
        AXUIElementRef item = as_ax(child);
        if (!direct_ax_owner(item,walk->pid)) {
            // Embedded content still has to pass the independent renderer
            // policy in the inspector, receiver scan and final hit checks.
            pid_t logical = 0;
            if (!item || AXUIElementGetPid(item,&logical) || logical != walk->pid || attached) return NO;
            continue;
        }
        CGWindowID wid = surface_id(child,walk->pid);
        NSString *kind = surface_kind(item,copy_ax_string_attr(item,kAXRoleAttribute));
        if (hasSheet && !kind) continue;
        if (!wid) return NO;
        if (wid == [surface[@"windowId"] unsignedIntValue]) {
            if (kind || !collect_surface(walk,child,surface,depth+1)) return NO;
            continue;
        }
        NSDictionary *frame = nil;
        if (!kind || [kind isEqual:@"window"] || walk->nodes[@(wid)] ||
            !ax_link(item,kAXParentAttribute,ax) ||
            !ax_link(item,kAXWindowAttribute,as_ax(surface[@"root"])) ||
            !surface_frame(child,walk->pid,&frame)) return NO;
        // Verify each anchor edge back to the host, not just AXWindow.
        id anchor = element;
        for (unsigned n = 0; ![anchor isEqual:surface[@"element"]]; n++) {
            if (n >= depth || surface_id(anchor,walk->pid) != [surface[@"windowId"] unsignedIntValue])
                return NO;
            id parent = surface_attr(as_ax(anchor),kAXParentAttribute);
            if (!direct_ax_owner(as_ax(parent),walk->pid)) return NO;
            id siblings = surface_attr(as_ax(parent),kAXChildrenAttribute);
            if (![siblings isKindOfClass:NSArray.class] || ![siblings containsObject:anchor]) return NO;
            anchor = parent;
        }
        BOOL blocks = ![kind isEqual:@"popover"] || walk->focused == wid ||
                      copy_ax_bool_attr(item,kAXModalAttribute,NO);
        NSMutableDictionary *nested = [@{@"element":child,@"root":surface[@"root"],
            @"rootId":surface[@"rootId"],@"windowId":@(wid),@"kind":kind,@"frame":frame,
            @"blocking":@(blocks),@"parent":surface[@"windowId"]} mutableCopy];
        walk->nodes[@(wid)] = nested;
        if (!collect_surface(walk,child,nested,depth+1)) return NO;
    }
    return YES;
}

static NSDictionary *resolve_surface(pid_t pid, CGWindowID requested) {
    if (cancelled() || !requested || pid <= 0 || pid == getpid() ||
        (uint32_t)pid != op.target.pid || !approved_bundle(bundle_id_for_pid(pid)) ||
        !AXIsProcessTrusted()) return nil;
    uint64_t epoch = cypher_dc_process_epoch(pid);
    if (!epoch || (op.target.epoch && epoch != op.target.epoch)) return nil;
    id app = CFBridgingRelease(AXUIElementCreateApplication(pid));
    if (!app) return nil;
    AXUIElementSetMessagingTimeout(as_ax(app),0.15f);
    NSArray *windows = surface_attr(as_ax(app),kAXWindowsAttribute);
    CFTypeRef focusValue = NULL;
    AXError focusStatus = AXUIElementCopyAttributeValue(as_ax(app),kAXFocusedWindowAttribute,&focusValue);
    id focus = CFBridgingRelease(focusValue);
    CGWindowID focused = surface_id(focus,pid);
    BOOL foreignFocus = focus && !direct_ax_owner(as_ax(focus),pid);
    if (![windows isKindOfClass:NSArray.class] || !windows.count || windows.count > 40 ||
        (focusStatus && focusStatus != kAXErrorNoValue) || (focus && !focused && !foreignFocus)) return nil;
    NSMutableDictionary *nodes = [NSMutableDictionary dictionary];
    NSMutableDictionary *enumeratedChildren = [NSMutableDictionary dictionary];
    SurfaceWalk walk = {pid,focused,clock_gettime_nsec_np(CLOCK_UPTIME_RAW)+650000000,600,nodes};
    NSMutableDictionary *modal = nil;
    for (id window in windows) {
        CGWindowID wid = surface_id(window,pid);
        if (!wid) return nil;
        if (![window_info(wid)[@"isOnScreen"] boolValue]) continue;
        AXUIElementRef ax = as_ax(window);
        NSString *kind = surface_kind(ax,copy_ax_string_attr(ax,kAXRoleAttribute));
        if (!kind) return nil;
        if (!ax_link(ax,kAXParentAttribute,as_ax(app))) {
            // Some apps also enumerate the attached AX object. It is not
            // a new root; require rediscovery via a real parent below.
            if ([kind isEqual:@"window"] || enumeratedChildren[@(wid)]) return nil;
            enumeratedChildren[@(wid)] = window;
            continue;
        }
        if (![kind isEqual:@"window"] && ![kind isEqual:@"dialog"]) return nil;
        NSDictionary *frame = nil;
        if (nodes[@(wid)] || !surface_frame(window,pid,&frame)) return nil;
        BOOL blocks = copy_ax_bool_attr(ax,kAXModalAttribute,NO);
        NSMutableDictionary *node = [@{@"element":window,@"root":window,@"rootId":@(wid),
            @"windowId":@(wid),@"kind":kind,@"frame":frame,@"blocking":@(blocks)} mutableCopy];
        nodes[@(wid)] = node;
        if (blocks) {
            if (modal) return nil;
            modal = node;
        }
    }
    NSArray *roots = nodes.allValues;
    for (NSMutableDictionary *node in roots) {
        if (modal && modal != node) continue;
        if (!collect_surface(&walk,node[@"element"],node,0)) return nil;
    }
    for (NSNumber *key in enumeratedChildren)
        if (![nodes[key][@"element"] isEqual:enumeratedChildren[key]]) return nil;
    if (!nodes[@(requested)] || (focused && ![nodes[@(focused)][@"element"] isEqual:focus])) return nil;
    NSMutableDictionary *choice = modal ?: nodes[@(requested)];
    NSMutableDictionary *decision = nil;
    NSMutableArray *identity = [NSMutableArray arrayWithObject:@(epoch)];
    NSArray *ids = [nodes.allKeys sortedArrayUsingSelector:@selector(compare:)];
    for (NSNumber *key in ids) {
        NSMutableDictionary *node = nodes[key];
        if ((!modal || modal==node || node[@"parent"]) && ![node[@"kind"] isEqual:@"window"] &&
            !node[@"named"] && !node[@"decision"])
            node[@"decision"] = @"uncertain";
        if (node[@"decision"]) {
            if (decision) return nil;
            decision = node;
        }
        if (node[@"parent"] && [node[@"blocking"] boolValue]) {
            NSMutableDictionary *parent = nodes[node[@"parent"]];
            if (parent[@"blockedBy"]) return nil;
            parent[@"blockedBy"] = key;
        }
    }
    if (decision) {
        // A permission sheet on another document is a veto, not permission
        // to resume on that document after the user dismisses it.
        if (decision != modal && ![decision[@"rootId"] isEqual:choice[@"rootId"]]) return nil;
        choice = decision;
    }
    else {
        while (choice[@"blockedBy"]) choice = nodes[choice[@"blockedBy"]];
        if (!foreignFocus && [choice[@"blocking"] boolValue] && ![choice[@"element"] isEqual:focus]) return nil;
    }
    if (foreignFocus || system_decision_active() || [bundle_id_for_pid(pid) isEqual:@"com.apple.systempreferences"])
        choice[@"decision"] = @"system";
    // An independent app-modal dialog has no document parent. Only resume a
    // document when the app has precisely one other verified root.
    if (choice == modal && roots.count == 2)
        for (NSDictionary *node in roots) if (node != modal) choice[@"rootId"] = node[@"windowId"];
    NSMutableArray *occlusions = [NSMutableArray array];
    for (NSNumber *key in ids) {
        NSDictionary *node = nodes[key];
        if (node != choice && [node[@"kind"] isEqual:@"popover"] &&
            [node[@"rootId"] isEqual:choice[@"rootId"]] && ![node[@"blocking"] boolValue])
            [occlusions addObject:node[@"frame"]];
        if ([node[@"rootId"] isEqual:choice[@"rootId"]] || node == choice)
            [identity addObject:@[key,node[@"element"],node[@"frame"],node[@"kind"],node[@"blocking"]]];
    }
    if (cancelled() || epoch != cypher_dc_process_epoch(pid) ||
        focused_window_id_for_pid(pid) != focused) return nil;
    choice[@"epoch"] = @(epoch);
    choice[@"occlusions"] = occlusions;
    choice[@"focusedId"] = @(focused);
    choice[@"stamp"] = @(surface_stamp([choice[@"windowId"] unsignedIntValue],identity));
    choice[@"rootStamp"] = @(surface_stamp([choice[@"rootId"] unsignedIntValue] | (1ULL<<32),
        @[@(epoch),nodes[choice[@"rootId"]][@"element"]]));
    return choice;
}

static BOOL surface_matches(NSDictionary *resolved) {
    return resolved && !resolved[@"decision"] &&
        [resolved[@"windowId"] unsignedIntValue] == op.target.window_id &&
        (!op.target.surface || [resolved[@"stamp"] unsignedLongLongValue] == op.target.surface);
}

static BOOL live_input_surface(void) {
    return surface_matches(resolve_surface(op.target.pid,op.target.window_id)) &&
        window_matches(op.target.pid,op.target.window_id,YES);
}

static BOOL live_surface_point(CGPoint point) {
    NSDictionary *surface = resolve_surface(op.target.pid,op.target.window_id);
    if (!surface_matches(surface) || !CGRectContainsPoint(ax_rect(surface[@"frame"]),point)) return NO;
    for (NSDictionary *occlusion in surface[@"occlusions"])
        if (CGRectContainsPoint(ax_rect(occlusion),point)) return NO;
    return YES;
}

CypherDcStatus cypher_dc_resolve_surface(char **json_out, char **err_out) {
    @autoreleasepool {
        if (!window_matches(op.target.pid,op.target.window_id,YES)) return CYPHER_DC_ERR_NOT_FOUND;
        NSDictionary *surface = resolve_surface(op.target.pid,op.target.window_id);
        if (!surface || !window_matches(op.target.pid,op.target.window_id,YES)) {
            set_error(err_out,@"[surface.unverified] Unverified or ambiguous window relationship. No input authorized.");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        NSArray *keys = @[@"rootId",@"windowId",@"kind",@"blocking",@"focusedId",
                          @"epoch",@"stamp",@"rootStamp",@"decision"];
        return serialize_json([surface dictionaryWithValuesForKeys:keys],json_out,err_out);
    }
}
