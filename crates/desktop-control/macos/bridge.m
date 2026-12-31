#import "bridge.h"

#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <CoreFoundation/CoreFoundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <QuartzCore/QuartzCore.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <Security/Security.h>

#import <dlfcn.h>
#import <math.h>
#import <os/lock.h>
#import <pthread.h>
#import <stdatomic.h>
#import <stdlib.h>
#import <string.h>
#import <time.h>
#import <unistd.h>

// ============================================================================
// Clean-Room Dynamic macOS SPI Soft-Link Table (dlopen/dlsym, dispatch_once)
// ============================================================================

typedef uint32_t CypherCGSConnectionID;
typedef void (*CypherCGSConnectionNotifyProc)(
    uint32_t type,
    void *data,
    size_t dataLength,
    void *userParameter,
    CypherCGSConnectionID cid
);

typedef struct {
    // CoreGraphics
    void (*CGEventSetWindowLocation)(CGEventRef event, CGPoint location);
    CypherCGSConnectionID (*CGSMainConnectionID)(void);
    CGError (*CGSRegisterConnectionNotifyProc)(
        CypherCGSConnectionID cid,
        CypherCGSConnectionNotifyProc proc,
        uint32_t event,
        void *context
    );
    CGError (*CGSRemoveConnectionNotifyProc)(
        CypherCGSConnectionID cid,
        CypherCGSConnectionNotifyProc proc,
        uint32_t event,
        void *context
    );
    CGError (*CGSRequestNotificationsForWindows)(
        CypherCGSConnectionID cid,
        const CGWindowID *windowList,
        int32_t count
    );
    CGError (*CGSGetWindowBounds)(
        CypherCGSConnectionID cid,
        CGWindowID wid,
        CGRect *outBounds
    );
    CGError (*CGSGetScreenRectForWindow)(
        CypherCGSConnectionID cid,
        CGWindowID wid,
        CGRect *outRect
    );

    // HIServices
    AXError (*AXUIElementCopyHierarchy)(
        AXUIElementRef element,
        CFArrayRef attributes,
        CFDictionaryRef options,
        CFTypeRef *outHierarchy
    );
    CFStringRef kSkipInspectionForAttributesKey;
    CFStringRef kArrayAttributesKey;
    CFStringRef kTruncateStringsKey;
    CFStringRef kMaxArrayCountKey;
    CFStringRef kResultValueKey;
    CFStringRef kResultCountKey;
    CFStringRef kIncompleteResultKey;
    AXError (*AXUIElementGetWindow)(AXUIElementRef element, CGWindowID *outWindow);
    AXError (*AXUIElementGetActualPid)(AXUIElementRef element, pid_t *outPid);
    OSStatus (*SetApplicationDesiresAttention)(
        const ProcessSerialNumber *psn,
        Boolean desiresAttention
    );
    OSStatus (*GetProcessForPID)(pid_t pid, ProcessSerialNumber *psn);

    // SkyLight
    CGError (*SLSDisableUpdate)(CypherCGSConnectionID cid);
    CGError (*SLSReenableUpdate)(CypherCGSConnectionID cid);
    CFArrayRef (*SLSHWCaptureWindowListInRect)(
        CypherCGSConnectionID cid,
        const CGWindowID *windowList,
        uint32_t count,
        CGRect rect,
        uint32_t options
    );
} CypherSpiTable;

static CFStringRef load_cfstring_symbol(void *handle, const char *name) {
    if (!handle || !name) {
        return NULL;
    }
    CFStringRef *sym = (CFStringRef *)dlsym(handle, name);
    return (sym != NULL) ? *sym : NULL;
}

static const CypherSpiTable *cypher_spi(void) {
    static CypherSpiTable table;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        memset(&table, 0, sizeof(table));

        void *cg = dlopen(
            "/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics",
            RTLD_LAZY | RTLD_LOCAL
        );
        if (cg) {
            table.CGEventSetWindowLocation =
                (void (*)(CGEventRef, CGPoint))dlsym(cg, "CGEventSetWindowLocation");
            table.CGSMainConnectionID =
                (CypherCGSConnectionID (*)(void))dlsym(cg, "CGSMainConnectionID");
            table.CGSRegisterConnectionNotifyProc =
                (CGError (*)(CypherCGSConnectionID, CypherCGSConnectionNotifyProc, uint32_t, void *))
                dlsym(cg, "CGSRegisterConnectionNotifyProc");
            table.CGSRemoveConnectionNotifyProc =
                (CGError (*)(CypherCGSConnectionID, CypherCGSConnectionNotifyProc, uint32_t, void *))
                dlsym(cg, "CGSRemoveConnectionNotifyProc");
            table.CGSRequestNotificationsForWindows =
                (CGError (*)(CypherCGSConnectionID, const CGWindowID *, int32_t))
                dlsym(cg, "CGSRequestNotificationsForWindows");
            table.CGSGetWindowBounds =
                (CGError (*)(CypherCGSConnectionID, CGWindowID, CGRect *))
                dlsym(cg, "CGSGetWindowBounds");
            table.CGSGetScreenRectForWindow =
                (CGError (*)(CypherCGSConnectionID, CGWindowID, CGRect *))
                dlsym(cg, "CGSGetScreenRectForWindow");
        }

        void *hi = dlopen(
            "/System/Library/Frameworks/ApplicationServices.framework/Frameworks/HIServices.framework/HIServices",
            RTLD_LAZY | RTLD_LOCAL
        );
        if (hi) {
            table.AXUIElementCopyHierarchy =
                (AXError (*)(AXUIElementRef, CFArrayRef, CFDictionaryRef, CFTypeRef *))
                dlsym(hi, "AXUIElementCopyHierarchy");
            table.kSkipInspectionForAttributesKey = load_cfstring_symbol(
                hi, "kAXUIElementCopyHierarchySkipInspectionForAttributesKey"
            );
            table.kArrayAttributesKey = load_cfstring_symbol(
                hi, "kAXUIElementCopyHierarchyArrayAttributesKey"
            );
            table.kTruncateStringsKey = load_cfstring_symbol(
                hi, "kAXUIElementCopyHierarchyTruncateStringsKey"
            );
            table.kMaxArrayCountKey = load_cfstring_symbol(
                hi, "kAXUIElementCopyHierarchyMaxArrayCountKey"
            );
            table.kResultValueKey = load_cfstring_symbol(
                hi, "kAXUIElementCopyHierarchyResultValueKey"
            );
            table.kResultCountKey = load_cfstring_symbol(
                hi, "kAXUIElementCopyHierarchyResultCountKey"
            );
            table.kIncompleteResultKey = load_cfstring_symbol(
                hi, "kAXUIElementCopyHierarchyIncompleteResultKey"
            );
            table.AXUIElementGetWindow =
                (AXError (*)(AXUIElementRef, CGWindowID *))dlsym(hi, "_AXUIElementGetWindow");
            table.AXUIElementGetActualPid =
                (AXError (*)(AXUIElementRef, pid_t *))dlsym(hi, "_AXUIElementGetActualPid");
            table.SetApplicationDesiresAttention =
                (OSStatus (*)(const ProcessSerialNumber *, Boolean))
                dlsym(hi, "_SetApplicationDesiresAttention");
            table.GetProcessForPID =
                (OSStatus (*)(pid_t, ProcessSerialNumber *))dlsym(hi, "GetProcessForPID");
        }

        void *sl = dlopen(
            "/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight",
            RTLD_LAZY | RTLD_LOCAL
        );
        if (sl) {
            table.SLSDisableUpdate =
                (CGError (*)(CypherCGSConnectionID))dlsym(sl, "SLSDisableUpdate");
            table.SLSReenableUpdate =
                (CGError (*)(CypherCGSConnectionID))dlsym(sl, "SLSReenableUpdate");
            table.SLSHWCaptureWindowListInRect =
                (CFArrayRef (*)(CypherCGSConnectionID, const CGWindowID *, uint32_t, CGRect, uint32_t))
                dlsym(sl, "SLSHWCaptureWindowListInRect");
        }
    });
    return &table;
}

// ============================================================================
// String / JSON / Policy Helpers
// ============================================================================

static char *dup_nsstring(NSString *str) {
    if (!str) {
        return NULL;
    }
    const char *utf8 = [str UTF8String];
    return utf8 ? strdup(utf8) : NULL;
}

static void set_error(char **err_out, NSString *message) {
    if (!err_out) {
        return;
    }
    *err_out = dup_nsstring(message ?: @"unknown macOS desktop-control error");
}

void cypher_dc_free_string(char *ptr) {
    free(ptr);
}

void cypher_dc_free_bytes(uint8_t *ptr) {
    free(ptr);
}

static NSSet<NSString *> *build_blocked_set(const char *const *blocked, size_t len) {
    NSMutableSet<NSString *> *set = [NSMutableSet setWithCapacity:len];
    for (size_t i = 0; i < len; i++) {
        if (blocked[i] != NULL) {
            NSString *s = [NSString stringWithUTF8String:blocked[i]];
            if (s.length > 0) {
                [set addObject:[s lowercaseString]];
            }
        }
    }
    return set;
}

static BOOL is_bundle_blocked(NSString *bundle_id, NSSet<NSString *> *blocked_set) {
    if (bundle_id.length == 0 || blocked_set.count == 0) {
        return NO;
    }
    return [blocked_set containsObject:[bundle_id lowercaseString]];
}

static NSString *bundle_id_for_pid(pid_t pid) {
    if (pid <= 0) {
        return nil;
    }
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    return app.bundleIdentifier;
}

static NSString *app_name_for_pid(pid_t pid) {
    if (pid <= 0) {
        return nil;
    }
    NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    return app.localizedName;
}

static CGDirectDisplayID display_for_point(CGPoint pt) {
    CGDirectDisplayID display_id = CGMainDisplayID();
    uint32_t count = 0;
    if (CGGetDisplaysWithPoint(pt, 1, &display_id, &count) == kCGErrorSuccess && count > 0) {
        return display_id;
    }
    return CGMainDisplayID();
}

static double display_backing_scale(CGDirectDisplayID display_id) {
    CGDisplayModeRef mode = CGDisplayCopyDisplayMode(display_id);
    if (!mode) {
        return 1.0;
    }
    size_t pixel_width = CGDisplayModeGetPixelWidth(mode);
    size_t logical_width = CGDisplayModeGetWidth(mode);
    CGDisplayModeRelease(mode);
    if (logical_width == 0 || pixel_width == 0) {
        return 1.0;
    }
    double scale = (double)pixel_width / (double)logical_width;
    return (isfinite(scale) && scale > 0.0) ? scale : 1.0;
}

static CypherDcStatus serialize_json(id obj, char **json_out, char **err_out) {
    NSError *error = nil;
    NSData *data = [NSJSONSerialization dataWithJSONObject:obj options:0 error:&error];
    if (!data) {
        set_error(err_out, @"failed to serialize native response");
        return CYPHER_DC_ERR_SYSTEM;
    }
    NSString *jsonStr = [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
    *json_out = dup_nsstring(jsonStr);
    if (!*json_out) {
        set_error(err_out, @"failed to allocate UTF-8 JSON buffer");
        return CYPHER_DC_ERR_SYSTEM;
    }
    return CYPHER_DC_OK;
}

static NSDictionary *window_dict_from_cg_info(NSDictionary *info) {
    NSNumber *widNum = info[(__bridge NSString *)kCGWindowNumber];
    NSNumber *pidNum = info[(__bridge NSString *)kCGWindowOwnerPID];
    NSNumber *layerNum = info[(__bridge NSString *)kCGWindowLayer];
    NSDictionary *boundsDict = info[(__bridge NSString *)kCGWindowBounds];
    if (!widNum || !pidNum || !boundsDict) {
        return nil;
    }

    CGRect bounds = CGRectZero;
    if (!CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)boundsDict, &bounds)) {
        return nil;
    }
    if (!isfinite(bounds.origin.x) || !isfinite(bounds.origin.y) ||
        !isfinite(bounds.size.width) || !isfinite(bounds.size.height) ||
        bounds.size.width < 1.0 || bounds.size.height < 1.0) {
        return nil;
    }

    pid_t pid = (pid_t)[pidNum intValue];
    NSString *ownerName = info[(__bridge NSString *)kCGWindowOwnerName] ?: app_name_for_pid(pid) ?: @"";
    NSString *bundleId = bundle_id_for_pid(pid);
    NSString *title = info[(__bridge NSString *)kCGWindowName] ?: @"";
    int layer = layerNum ? [layerNum intValue] : 0;

    CGPoint center = CGPointMake(CGRectGetMidX(bounds), CGRectGetMidY(bounds));
    CGDirectDisplayID displayId = display_for_point(center);
    double backingScale = display_backing_scale(displayId);

    NSMutableDictionary *out = [NSMutableDictionary dictionaryWithDictionary:@{
        @"windowId": @((uint32_t)[widNum unsignedIntValue]),
        @"pid": @((uint32_t)pid),
        @"appName": ownerName,
        @"title": title,
        @"bounds": @{
            @"x": @(bounds.origin.x),
            @"y": @(bounds.origin.y),
            @"width": @(bounds.size.width),
            @"height": @(bounds.size.height),
        },
        @"displayId": @((uint32_t)displayId),
        @"backingScale": @(backingScale),
        @"isOnScreen": [info[(__bridge NSString *)kCGWindowIsOnscreen] boolValue] ? @YES : @NO,
        // Z-order is not focus evidence. Only authorized AX resolution or
        // the verified result of a focus operation can set this flag.
        @"isFocused": @NO,
        @"layer": @(layer),
    }];
    if (bundleId.length > 0) {
        out[@"bundleId"] = bundleId;
    }
    return out;
}

// ============================================================================
// Global State: HUD Window ID + AX Native Ref Table
// ============================================================================

static _Atomic uint32_t g_hud_window_number = 0;
static _Atomic uint32_t g_overlay_window_number = 0;
static _Atomic bool g_system_notice_visible = false;
static _Atomic bool g_hud_panel_visible = false;
static _Atomic uint32_t g_hud_current_mode = CYPHER_DC_HUD_MODE_BACKGROUND;

static os_unfair_lock g_hud_target_lock = OS_UNFAIR_LOCK_INIT;
static NSString *g_hud_last_target_app = nil;
static NSString *g_hud_last_system_app = nil;

static void hud_remember_target_app(NSString *targetApp) {
    NSString *trimmed = [targetApp stringByTrimmingCharactersInSet:
        [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    if (trimmed.length == 0) {
        return;
    }
    os_unfair_lock_lock(&g_hud_target_lock);
    g_hud_last_target_app = [trimmed copy];
    os_unfair_lock_unlock(&g_hud_target_lock);
}

static NSString *hud_current_target_app(void) {
    os_unfair_lock_lock(&g_hud_target_lock);
    NSString *copy = [g_hud_last_target_app copy];
    os_unfair_lock_unlock(&g_hud_target_lock);
    return copy;
}

static void hud_clear_target_app(void) {
    os_unfair_lock_lock(&g_hud_target_lock);
    g_hud_last_target_app = nil;
    g_hud_last_system_app = nil;
    os_unfair_lock_unlock(&g_hud_target_lock);
}

static BOOL hud_system_app_matches(NSString *appName) {
    NSString *trimmed = [appName stringByTrimmingCharactersInSet:
        [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    os_unfair_lock_lock(&g_hud_target_lock);
    BOOL same = (trimmed.length == 0 && g_hud_last_system_app.length == 0) ||
                (trimmed.length > 0 && [g_hud_last_system_app isEqualToString:trimmed]);
    os_unfair_lock_unlock(&g_hud_target_lock);
    return same;
}

static void hud_record_system_app(NSString *appName) {
    NSString *trimmed = [appName stringByTrimmingCharactersInSet:
        [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    os_unfair_lock_lock(&g_hud_target_lock);
    g_hud_last_system_app = (trimmed.length > 0) ? [trimmed copy] : nil;
    os_unfair_lock_unlock(&g_hud_target_lock);
}

static NSString *hud_format_system_input_action(NSString *targetApp) {
    NSString *trimmed = [targetApp stringByTrimmingCharactersInSet:
        [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    if (trimmed.length > 0) {
        return [NSString stringWithFormat:@"Using mouse & keyboard in %@", trimmed];
    }
    return @"Using mouse & keyboard";
}

static os_unfair_lock g_ax_lock = OS_UNFAIR_LOCK_INIT;
static uint64_t g_ax_generation = 0;
static uint64_t g_ax_high_water = 0;
static NSMutableDictionary<NSNumber *, id> *g_ax_elements = nil;

static void ax_store_reset(uint64_t generation, NSMutableDictionary<NSNumber *, id> *elements) {
    os_unfair_lock_lock(&g_ax_lock);
    if (generation > g_ax_high_water) {
        g_ax_high_water = generation;
        g_ax_generation = generation;
        g_ax_elements = elements;
    }
    os_unfair_lock_unlock(&g_ax_lock);
}

void cypher_dc_ax_clear_refs(void) {
    os_unfair_lock_lock(&g_ax_lock);
    g_ax_generation = 0;
    [g_ax_elements removeAllObjects];
    g_ax_elements = nil;
    os_unfair_lock_unlock(&g_ax_lock);
}

// Session-scoped single-window SCWindow cache (60s safety backstop TTL, live-validated on
// every capture against windowID/pid/bundleId/bounds/isOnScreen/policy/blocklist, cleared on
// stream stop / bg focus release / HUD hide, and refreshed once automatically on capture error)
// so consecutive single-window captures across multi-second LLM turns skip full-system
// SCShareableContent enumeration. Never used for full-display captures.
static const uint64_t kScWindowCacheTtlNs = 60000000000ULL;

typedef struct {
    uint32_t window_id;
    uint32_t pid;
    CGRect frame;
    BOOL is_on_screen;
    uint64_t captured_at_ns;
} CypherScWindowCacheMeta;

static os_unfair_lock g_sc_win_cache_lock = OS_UNFAIR_LOCK_INIT;
static CypherScWindowCacheMeta g_sc_win_cache_meta = {0};
static id g_sc_win_cache_window = nil; // SCWindow * under @available(macOS 14.0, *)
static NSString *g_sc_win_cache_bundle = nil;

static void sc_window_cache_clear(void) {
    id oldWindow = nil;
    NSString *oldBundle = nil;
    os_unfair_lock_lock(&g_sc_win_cache_lock);
    oldWindow = g_sc_win_cache_window;
    oldBundle = g_sc_win_cache_bundle;
    g_sc_win_cache_window = nil;
    g_sc_win_cache_bundle = nil;
    memset(&g_sc_win_cache_meta, 0, sizeof(g_sc_win_cache_meta));
    os_unfair_lock_unlock(&g_sc_win_cache_lock);
    (void)oldWindow;
    (void)oldBundle;
}

static BOOL sc_window_cache_meta_matches(
    const CypherScWindowCacheMeta *meta,
    NSString *cachedBundle,
    uint32_t window_id,
    uint32_t pid,
    NSString *expectedBundle,
    CGRect expectedFrame,
    BOOL liveOnScreen,
    uint64_t now_ns
) {
    if (!meta || meta->window_id == 0 || meta->window_id != window_id) {
        return NO;
    }
    if (meta->pid == 0 || meta->pid != pid) {
        return NO;
    }
    if (cachedBundle.length == 0 || expectedBundle.length == 0 ||
        [cachedBundle caseInsensitiveCompare:expectedBundle] != NSOrderedSame) {
        return NO;
    }
    if (!meta->is_on_screen || !liveOnScreen) {
        return NO;
    }
    if (now_ns < meta->captured_at_ns || (now_ns - meta->captured_at_ns) > kScWindowCacheTtlNs) {
        return NO;
    }
    if (fabs(meta->frame.origin.x - expectedFrame.origin.x) >= 1.0 ||
        fabs(meta->frame.origin.y - expectedFrame.origin.y) >= 1.0 ||
        fabs(meta->frame.size.width - expectedFrame.size.width) >= 1.0 ||
        fabs(meta->frame.size.height - expectedFrame.size.height) >= 1.0) {
        return NO;
    }
    return YES;
}

static void sc_window_cache_store(
    id windowObj,
    uint32_t window_id,
    uint32_t pid,
    NSString *bundleId,
    CGRect frame,
    BOOL isOnScreen,
    uint64_t now_ns
) {
    if (!windowObj || window_id == 0 || pid == 0 || bundleId.length == 0 || !isOnScreen) {
        sc_window_cache_clear();
        return;
    }
    id oldWindow = nil;
    NSString *oldBundle = nil;
    NSString *bundleCopy = [bundleId copy];
    os_unfair_lock_lock(&g_sc_win_cache_lock);
    oldWindow = g_sc_win_cache_window;
    oldBundle = g_sc_win_cache_bundle;
    g_sc_win_cache_window = windowObj;
    g_sc_win_cache_bundle = bundleCopy;
    g_sc_win_cache_meta.window_id = window_id;
    g_sc_win_cache_meta.pid = pid;
    g_sc_win_cache_meta.frame = frame;
    g_sc_win_cache_meta.is_on_screen = isOnScreen;
    g_sc_win_cache_meta.captured_at_ns = now_ns;
    os_unfair_lock_unlock(&g_sc_win_cache_lock);
    (void)oldWindow;
    (void)oldBundle;
}

static id sc_window_cache_lookup(
    uint32_t window_id,
    uint32_t pid,
    NSString *expectedBundle,
    CGRect expectedFrame,
    BOOL liveOnScreen,
    uint64_t now_ns
) {
    id hit = nil;
    id evictedWindow = nil;
    NSString *evictedBundle = nil;
    os_unfair_lock_lock(&g_sc_win_cache_lock);
    if (g_sc_win_cache_window != nil) {
        if (sc_window_cache_meta_matches(
                &g_sc_win_cache_meta,
                g_sc_win_cache_bundle,
                window_id,
                pid,
                expectedBundle,
                expectedFrame,
                liveOnScreen,
                now_ns)) {
            hit = g_sc_win_cache_window;
        } else {
            evictedWindow = g_sc_win_cache_window;
            evictedBundle = g_sc_win_cache_bundle;
            g_sc_win_cache_window = nil;
            g_sc_win_cache_bundle = nil;
            memset(&g_sc_win_cache_meta, 0, sizeof(g_sc_win_cache_meta));
        }
    }
    os_unfair_lock_unlock(&g_sc_win_cache_lock);
    (void)evictedWindow;
    (void)evictedBundle;
    return hit;
}

static BOOL sc_window_cache_should_retry(BOOL used_cached, int attempt, BOOL is_cancelled) {
    return used_cached && attempt == 0 && !is_cancelled;
}

static id ax_store_lookup(uint64_t generation, uint64_t native_token, BOOL *stale_out) {
    os_unfair_lock_lock(&g_ax_lock);
    id found = nil;
    if (g_ax_generation == 0 || g_ax_generation != generation) {
        if (stale_out) {
            *stale_out = YES;
        }
    } else {
        found = g_ax_elements[@(native_token)];
        if (stale_out) {
            *stale_out = (found == nil);
        }
    }
    os_unfair_lock_unlock(&g_ax_lock);
    return found;
}

// ============================================================================
// TCC & System Settings
// ============================================================================

void cypher_dc_tcc_status(bool *accessibility, bool *screen_recording, bool *macos_supported) {
    @autoreleasepool {
        if (accessibility) {
            *accessibility = AXIsProcessTrusted() ? true : false;
        }
        if (screen_recording) {
            *screen_recording = CGPreflightScreenCaptureAccess() ? true : false;
        }
        if (macos_supported) {
            if (@available(macOS 14.0, *)) {
                *macos_supported = ([SCScreenshotManager class] != nil) ? true : false;
            } else {
                *macos_supported = false;
            }
        }
    }
}

CypherDcStatus cypher_dc_spi_capabilities(char **json_out, char **err_out) {
    @autoreleasepool {
        if (!json_out) {
            set_error(err_out, @"json_out is NULL");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        *json_out = NULL;
        const CypherSpiTable *spi = cypher_spi();
        BOOL cgWindowLocation = (spi->CGEventSetWindowLocation != NULL);
        BOOL cgConnection = (spi->CGSMainConnectionID != NULL);
        BOOL cgOrdering = (spi->CGSRegisterConnectionNotifyProc != NULL &&
                           spi->CGSRemoveConnectionNotifyProc != NULL &&
                           spi->CGSRequestNotificationsForWindows != NULL);
        BOOL cgBounds = (spi->CGSGetWindowBounds != NULL &&
                         spi->CGSGetScreenRectForWindow != NULL);
        BOOL hiCopyHierarchy = (spi->AXUIElementCopyHierarchy != NULL);
        BOOL hiCopyHierarchyKeys = (spi->kSkipInspectionForAttributesKey != NULL &&
                                    spi->kArrayAttributesKey != NULL &&
                                    spi->kTruncateStringsKey != NULL &&
                                    spi->kMaxArrayCountKey != NULL &&
                                    spi->kResultValueKey != NULL &&
                                    spi->kResultCountKey != NULL &&
                                    spi->kIncompleteResultKey != NULL);
        BOOL hiGetWindow = (spi->AXUIElementGetWindow != NULL);
        BOOL hiGetActualPid = (spi->AXUIElementGetActualPid != NULL);
        BOOL hiDesiresAttention = (spi->SetApplicationDesiresAttention != NULL);
        BOOL hiGetProcessForPid = (spi->GetProcessForPID != NULL);
        BOOL slUpdateControl = (spi->SLSDisableUpdate != NULL && spi->SLSReenableUpdate != NULL);
        BOOL slHwCapture = (spi->SLSHWCaptureWindowListInRect != NULL);

        NSDictionary *caps = @{
            @"coreGraphicsWindowLocation": cgWindowLocation ? @YES : @NO,
            @"coreGraphicsConnection": cgConnection ? @YES : @NO,
            @"coreGraphicsWindowOrdering": cgOrdering ? @YES : @NO,
            @"coreGraphicsWindowBounds": cgBounds ? @YES : @NO,
            @"hiServicesCopyHierarchy": hiCopyHierarchy ? @YES : @NO,
            @"hiServicesCopyHierarchyKeys": hiCopyHierarchyKeys ? @YES : @NO,
            @"hiServicesGetWindow": hiGetWindow ? @YES : @NO,
            @"hiServicesGetActualPid": hiGetActualPid ? @YES : @NO,
            @"hiServicesDesiresAttention": hiDesiresAttention ? @YES : @NO,
            @"hiServicesGetProcessForPid": hiGetProcessForPid ? @YES : @NO,
            @"skyLightUpdateControl": slUpdateControl ? @YES : @NO,
            @"skyLightHwCaptureWindowListInRect": slHwCapture ? @YES : @NO,
        };
        return serialize_json(caps, json_out, err_out);
    }
}

bool cypher_dc_current_cursor_position(double *x_out, double *y_out) {
    CGEventRef ev = CGEventCreate(NULL);
    if (!ev) {
        return false;
    }
    CGPoint pt = CGEventGetLocation(ev);
    CFRelease(ev);
    if (x_out) *x_out = pt.x;
    if (y_out) *y_out = pt.y;
    return true;
}

CypherDcStatus cypher_dc_count_modifying_keyboard_taps(uint32_t *count_out, char **err_out) {
    if (!count_out) {
        set_error(err_out, @"count_out is NULL");
        return CYPHER_DC_ERR_INVALID_ARGUMENT;
    }
    *count_out = 0;

    uint32_t tapCount = 0;
    CGError err = CGGetEventTapList(0, NULL, &tapCount);
    if (err != kCGErrorSuccess) {
        set_error(err_out, [NSString stringWithFormat:@"CGGetEventTapList failed (%d)", (int)err]);
        return CYPHER_DC_ERR_SYSTEM;
    }
    if (tapCount == 0) {
        return CYPHER_DC_OK;
    }

    if (tapCount > 65520) {
        set_error(err_out, @"excessive CGEventTap count reported by WindowServer");
        return CYPHER_DC_ERR_SYSTEM;
    }
    uint32_t capacity = tapCount + 16;
    CGEventTapInformation *list =
        (CGEventTapInformation *)calloc(capacity, sizeof(CGEventTapInformation));
    if (!list) {
        set_error(err_out, @"failed to allocate CGEventTapInformation buffer");
        return CYPHER_DC_ERR_SYSTEM;
    }
    uint32_t actual = 0;
    err = CGGetEventTapList(capacity, list, &actual);
    if (err != kCGErrorSuccess) {
        free(list);
        set_error(err_out, [NSString stringWithFormat:@"CGGetEventTapList(list) failed (%d)", (int)err]);
        return CYPHER_DC_ERR_SYSTEM;
    }

    if (actual > capacity) {
        free(list);
        set_error(err_out, @"event tap enumeration changed");
        return CYPHER_DC_ERR_SYSTEM;
    }
    // Modifying keyboard tap mask: keyDown (1<<10) | keyUp (1<<11) | flagsChanged (1<<12) = 0x1c00.
    // Ignore listen-only taps (like our physical Esc monitor).
    const CGEventMask kModifyingKbdMask =
        CGEventMaskBit(kCGEventKeyDown) |
        CGEventMaskBit(kCGEventKeyUp) |
        CGEventMaskBit(kCGEventFlagsChanged);
    pid_t selfPid = getpid();
    uint32_t modifyingCount = 0;
    for (uint32_t i = 0; i < actual; i++) {
        const CGEventTapInformation *info = &list[i];
        if (!info->enabled) {
            continue;
        }
        if ((info->options & kCGEventTapOptionListenOnly) != 0) {
            continue;
        }
        if ((info->eventsOfInterest & kModifyingKbdMask) == 0) {
            continue;
        }
        // Count every modifying keyboard tap installed by our process.
        if (info->tappingProcess == selfPid) {
            modifyingCount += 1;
        }
    }
    free(list);
    *count_out = modifyingCount;
    return CYPHER_DC_OK;
}

static NSRunningApplication *live_frontmost_application(void);

static BOOL is_tcc_granted_for_pane(int32_t pane) {
    if (pane == CYPHER_DC_PANE_ACCESSIBILITY) {
        return AXIsProcessTrusted() ? YES : NO;
    }
    if (pane == CYPHER_DC_PANE_SCREEN_RECORDING) {
        return CGPreflightScreenCaptureAccess() ? YES : NO;
    }
    return NO;
}

static BOOL is_tcc_prompt_owner_name(NSString *name) {
    if (!name || name.length == 0) {
        return NO;
    }
    static NSArray<NSString *> *kPromptOwners = nil;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        kPromptOwners = @[
            @"UniversalAccessAuthWarn",
            @"CoreServicesUIAgent",
            @"UserNotificationCenter",
            @"SecurityAgent",
            @"ScreenCaptureUI",
            @"screencaptureui",
        ];
    });
    for (NSString *candidate in kPromptOwners) {
        if ([name caseInsensitiveCompare:candidate] == NSOrderedSame) {
            return YES;
        }
    }
    return NO;
}

static NSSet<NSNumber *> *snapshot_tcc_prompt_window_ids(void) {
    NSMutableSet<NSNumber *> *ids = [NSMutableSet set];
    CFArrayRef rawList = CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly,
        kCGNullWindowID
    );
    if (!rawList) {
        return ids;
    }
    NSArray *windows = (__bridge_transfer NSArray *)rawList;
    for (NSDictionary *info in windows) {
        NSString *owner = info[(__bridge NSString *)kCGWindowOwnerName];
        if (![owner isKindOfClass:[NSString class]] || !is_tcc_prompt_owner_name(owner)) {
            continue;
        }
        NSNumber *layerNum = info[(__bridge NSString *)kCGWindowLayer];
        int layer = layerNum ? [layerNum intValue] : 0;
        if (layer < 3) {
            continue;
        }
        NSNumber *alphaNum = info[(__bridge NSString *)kCGWindowAlpha];
        if (alphaNum && [alphaNum doubleValue] <= 0.001) {
            continue;
        }
        NSDictionary *boundsDict = info[(__bridge NSString *)kCGWindowBounds];
        CGRect bounds = CGRectZero;
        if (!boundsDict ||
            !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)boundsDict, &bounds)) {
            continue;
        }
        if (bounds.size.width < 120.0 || bounds.size.height < 80.0) {
            continue;
        }
        NSNumber *widNum = info[(__bridge NSString *)kCGWindowNumber];
        if (widNum && [widNum unsignedIntValue] != 0) {
            [ids addObject:widNum];
        }
    }
    return ids;
}

static BOOL frontmost_is_tcc_prompt_agent(void) {
    NSRunningApplication *front = live_frontmost_application();
    if (!front) {
        return NO;
    }
    if (is_tcc_prompt_owner_name(front.localizedName)) {
        return YES;
    }
    NSString *execName = front.executableURL.lastPathComponent;
    if (is_tcc_prompt_owner_name(execName)) {
        return YES;
    }
    return NO;
}

CypherDcStatus cypher_dc_request_tcc_permission(
    int32_t pane,
    int32_t *outcome_out,
    char **err_out
) {
    @autoreleasepool {
        if (!outcome_out) {
            set_error(err_out, @"outcome_out must not be NULL");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        if (pane != CYPHER_DC_PANE_ACCESSIBILITY &&
            pane != CYPHER_DC_PANE_SCREEN_RECORDING) {
            set_error(err_out, @"unknown TCC permission pane");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        if (is_tcc_granted_for_pane(pane)) {
            *outcome_out = CYPHER_DC_TCC_ALREADY_GRANTED;
            return CYPHER_DC_OK;
        }

        NSSet<NSNumber *> *beforeWindowIds = snapshot_tcc_prompt_window_ids();
        BOOL frontWasTccAgent = frontmost_is_tcc_prompt_agent();

        void (^triggerPrompt)(void) = ^{
            @autoreleasepool {
                if (pane == CYPHER_DC_PANE_ACCESSIBILITY) {
                    NSDictionary *opts = @{ (__bridge id)kAXTrustedCheckOptionPrompt: @YES };
                    (void)AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)opts);
                } else {
                    (void)CGRequestScreenCaptureAccess();
                }
            }
        };

        if (NSThread.isMainThread) {
            triggerPrompt();
        } else {
            const int64_t budget = 500 * NSEC_PER_MSEC;
            dispatch_semaphore_t done = dispatch_semaphore_create(0);
            dispatch_async(dispatch_get_main_queue(), ^{
                triggerPrompt();
                dispatch_semaphore_signal(done);
            });
            (void)dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, budget));
        }

        // Poll briefly on the calling non-main thread (up to 300ms: 6 x 50ms) to distinguish
        // a newly presented macOS authorization dialog from silent TCC prompt suppression
        // (e.g., macOS 26 Screen Recording). Never open System Settings directly here.
        const int kPolls = NSThread.isMainThread ? 1 : 6;
        for (int i = 0; i < kPolls; i++) {
            if (!NSThread.isMainThread) {
                usleep(50 * 1000);
            }
            if (is_tcc_granted_for_pane(pane)) {
                *outcome_out = CYPHER_DC_TCC_ALREADY_GRANTED;
                return CYPHER_DC_OK;
            }
            NSSet<NSNumber *> *nowWindowIds = snapshot_tcc_prompt_window_ids();
            for (NSNumber *wid in nowWindowIds) {
                if (![beforeWindowIds containsObject:wid]) {
                    *outcome_out = CYPHER_DC_TCC_PROMPT_SHOWN;
                    return CYPHER_DC_OK;
                }
            }
            if (!frontWasTccAgent && frontmost_is_tcc_prompt_agent()) {
                *outcome_out = CYPHER_DC_TCC_PROMPT_SHOWN;
                return CYPHER_DC_OK;
            }
        }

        *outcome_out = CYPHER_DC_TCC_NEEDS_SETTINGS;
        return CYPHER_DC_OK;
    }
}

CypherDcStatus cypher_dc_open_system_settings(int32_t pane, char **err_out) {
    @autoreleasepool {
        NSString *urlString = nil;
        if (pane == CYPHER_DC_PANE_ACCESSIBILITY) {
            urlString = @"x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
        } else if (pane == CYPHER_DC_PANE_SCREEN_RECORDING) {
            urlString = @"x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
        } else {
            set_error(err_out, @"unknown System Settings pane");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        NSURL *url = [NSURL URLWithString:urlString];
        if (!url) {
            set_error(err_out, @"invalid System Settings URL");
            return CYPHER_DC_ERR_SYSTEM;
        }
        BOOL ok = [[NSWorkspace sharedWorkspace] openURL:url];
        if (!ok) {
            set_error(err_out, [NSString stringWithFormat:@"failed to open %@", urlString]);
            return CYPHER_DC_ERR_SYSTEM;
        }
        return CYPHER_DC_OK;
    }
}

// ============================================================================
// Windows, Focus & Frontmost App
// ============================================================================

static NSRunningApplication *live_frontmost_application(void);
static CGWindowID focused_window_id_for_pid(pid_t pid);
static BOOL verified_front(pid_t pid, CGWindowID wid);

typedef struct {
    CypherDcTargetWindow target;
    const char *bundle;
    bool foreground;
    CypherDcCancelCheck check;
    CypherDcAdmit admit;
    void *ctx;
    CypherDcHitCheck hit;
    const void *policy;
    AXUIElementRef textReceiver;
} Operation;
static _Thread_local Operation op;

bool cypher_dc_enter(CypherDcTargetWindow target, const char *bundle, bool foreground,
                     CypherDcCancelCheck check, CypherDcAdmit admit, void *ctx) {
    if (op.check || !check || !admit) return false;
    op = (Operation){.target=target, .bundle=bundle, .foreground=foreground,
                     .check=check, .admit=admit, .ctx=ctx};
    return true;
}

void cypher_dc_leave(void) {
    if (op.textReceiver) CFRelease(op.textReceiver);
    op = (Operation){0};
}

void cypher_dc_set_hit_check(CypherDcHitCheck check, const void *policy) {
    op.hit = check;
    op.policy = policy;
}

static BOOL cancelled(void) { return !op.check || op.check(op.ctx); }

// Unlike the descriptive list_windows fallback, authorization may not rely on
// NSWorkspace's cached frontmost app, or infer key focus from window ordering.
// Heavy apps (e.g. WKWebView or >1000 AX nodes) can briefly return a transient
// AX IPC failure (kAXErrorCannotComplete / focusedWid==0) immediately after
// mouseDown while handling focus transition; retry once only on a transient AX
// IPC miss, never on a confirmed different frontmost PID or focused window.
static BOOL verified_front(pid_t pid, CGWindowID wid) {
    if (pid <= 0 || pid == getpid() || !AXIsProcessTrusted()) return NO;
    AXUIElementRef system = AXUIElementCreateSystemWide();
    if (!system) return NO;
    AXUIElementSetMessagingTimeout(system, 0.2f);
    BOOL ok = NO;
    for (int attempt = 0; attempt < 2; ++attempt) {
        if (attempt > 0) {
            if (op.check != NULL && op.check(op.ctx)) break;
            usleep(10000);
            if (op.check != NULL && op.check(op.ctx)) break;
        }
        CFTypeRef app = NULL;
        pid_t actual = 0;
        AXError appErr = AXUIElementCopyAttributeValue(system, kAXFocusedApplicationAttribute, &app);
        if (appErr == kAXErrorSuccess && app && CFGetTypeID(app) == AXUIElementGetTypeID() &&
            AXUIElementGetPid((AXUIElementRef)app, &actual) == kAXErrorSuccess) {
            CFRelease(app);
            if (actual != pid) {
                break;
            }
            if (!wid) {
                ok = YES;
                break;
            }
            CGWindowID focusedWid = focused_window_id_for_pid(pid);
            if (focusedWid == wid) {
                ok = YES;
                break;
            }
            if (focusedWid != 0) {
                break;
            }
        } else {
            if (app) CFRelease(app);
            if (appErr != kAXErrorCannotComplete && appErr != kAXErrorFailure) {
                break;
            }
        }
    }
    CFRelease(system);
    return ok;
}

static void invoke_post(void *block) {
    ((__bridge dispatch_block_t)block)();
}

static BOOL live_input_surface(void);
static BOOL admit_verified(dispatch_block_t block) {
    return !cancelled() && op.admit(op.ctx, invoke_post, (__bridge void *)block);
}
static BOOL deliver(dispatch_block_t block) {
    // Includes AX, activation, menus, directed and system events. An existing
    // coordinate, valid CG ID or AX ref cannot bypass a newly attached sheet.
    return !cancelled() && (!op.target.window_id || live_input_surface()) &&
        admit_verified(block);
}

static NSDictionary *window_info(CGWindowID wid) {
    if (!wid) return nil;
    NSArray *rows = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionIncludingWindow, wid));
    NSDictionary *row = rows.count == 1 ? rows.firstObject : nil;
    if ([row[(__bridge NSString *)kCGWindowNumber] unsignedIntValue] != wid) return nil;
    return window_dict_from_cg_info(row);
}

CypherDcStatus cypher_dc_resolve_window(uint32_t wid, char **json_out, char **err_out) {
    @autoreleasepool {
        NSDictionary *win = window_info(wid);
        int layer = [win[@"layer"] intValue];
        if (!win || ![win[@"bundleId"] length] || [win[@"pid"] intValue] <= 0 || layer < 0 || layer > 10) {
            set_error(err_out, @"Window not found or unverifiable owner");
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        return serialize_json(win, json_out, err_out);
    }
}

#include <libproc.h>
uint64_t cypher_dc_process_epoch(uint32_t pid) {
    struct proc_bsdinfo info = {0};
    if (!pid || pid > INT_MAX || pid == (uint32_t)getpid() ||
        proc_pidinfo((int)pid, PROC_PIDTBSDINFO, 0, &info, sizeof(info)) != sizeof(info) ||
        info.pbi_pid != pid || !info.pbi_start_tvsec) return 0;
    return info.pbi_start_tvsec * 1000000ULL + info.pbi_start_tvusec;
}

static BOOL approved_bundle(NSString *bundle) {
    return op.bundle && bundle.length && [bundle caseInsensitiveCompare:
        [NSString stringWithUTF8String:op.bundle]] == NSOrderedSame;
}

static BOOL window_matches(pid_t pid, CGWindowID wid, BOOL requireVisible) {
    if (cancelled() || pid <= 0 || pid == getpid() || (uint32_t)pid != op.target.pid ||
        !wid || wid != op.target.window_id) return NO;
    NSDictionary *win = window_info(wid);
    NSDictionary *b = win[@"bounds"];
    int layer = [win[@"layer"] intValue];
    return (!op.target.epoch || op.target.epoch == cypher_dc_process_epoch(pid)) &&
        [win[@"pid"] intValue] == pid && approved_bundle(win[@"bundleId"]) &&
        layer >= 0 && layer <= 10 && (!requireVisible || [win[@"isOnScreen"] boolValue]) &&
        fabs([b[@"x"] doubleValue] - op.target.origin_x) < 1.0 &&
        fabs([b[@"y"] doubleValue] - op.target.origin_y) < 1.0 &&
        fabs([b[@"width"] doubleValue] - op.target.width) < 1.0 &&
        fabs([b[@"height"] doubleValue] - op.target.height) < 1.0 &&
        (!op.foreground || verified_front(pid, wid)) && !cancelled();
}

static BOOL input_geometry_matches(pid_t pid, CGWindowID wid);
static BOOL live_surface_point(CGPoint point);

static BOOL pointer_matches(pid_t pid, CGWindowID wid, CGPoint pt) {
    if (!cypher_spi()->CGEventSetWindowLocation ||
        !CGRectContainsPoint(CGRectMake(op.target.origin_x, op.target.origin_y,
            op.target.width, op.target.height), pt)) return NO;
    // Re-query with exactly the preflight policy, including every drag point,
    // before acquiring the delivery gate. Raw CG z-order alone is insufficient.
    if (op.foreground && (!op.hit || !op.policy || !op.hit(op.policy,pt.x,pt.y,pid,wid))) return NO;
    // The full surface proof includes AX/CG geometry as well as independent
    // popovers that can extend far outside their anchor's AX bounds.
    return live_surface_point(pt) && window_matches(pid,wid,YES);
}

CypherDcStatus cypher_dc_list_windows(
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **json_out,
    char **err_out
) {
    @autoreleasepool {
        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        CFArrayRef rawList = CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID
        );
        if (!rawList) {
            set_error(err_out, @"CGWindowListCopyWindowInfo returned NULL");
            return CYPHER_DC_ERR_SYSTEM;
        }
        NSArray *windows = (__bridge_transfer NSArray *)rawList;

        NSMutableArray *result = [NSMutableArray arrayWithCapacity:windows.count];
        for (NSDictionary *info in windows) {
            NSNumber *layerNum = info[(__bridge NSString *)kCGWindowLayer];
            if (layerNum && [layerNum intValue] != 0) {
                continue;
            }
            NSNumber *pidNum = info[(__bridge NSString *)kCGWindowOwnerPID];
            if (!pidNum) {
                continue;
            }
            pid_t pid = (pid_t)[pidNum intValue];
            if (pid <= 0 || (uint32_t)pid == exclude_pid) {
                continue;
            }
            NSString *bundleId = bundle_id_for_pid(pid);
            if (is_bundle_blocked(bundleId, blocked)) {
                continue;
            }
            NSDictionary *entry = window_dict_from_cg_info(info);
            if (entry) {
                [result addObject:entry];
            }
        }
        return serialize_json(result, json_out, err_out);
    }
}

// Reject foreign and self-hosted proxies before invoking any AppKit-backed
// window query. Neither an AXWindows entry nor a focused window is trusted.
static BOOL direct_ax_owner(AXUIElementRef elem, pid_t pid) {
    const CypherSpiTable *spi = cypher_spi();
    pid_t logical = 0, actual = 0;
    return pid > 0 && pid != getpid() && elem && CFGetTypeID(elem) == AXUIElementGetTypeID() &&
        !AXUIElementGetPid(elem,&logical) && logical == pid && spi->AXUIElementGetActualPid &&
        !spi->AXUIElementGetActualPid(elem,&actual) && actual == pid;
}

#include "surface.inc"

static AXUIElementRef copy_ax_window_for_cg_window(
    pid_t pid,
    CGWindowID targetWindowId,
    CGRect targetBounds,
    NSString *targetTitle
) {
    (void)targetBounds;
    (void)targetTitle;
    if (pid <= 0 || pid == getpid() || pid != (pid_t)op.target.pid ||
        !targetWindowId || targetWindowId != op.target.window_id) return NULL;
    NSDictionary *resolved = resolve_surface(pid,targetWindowId);
    if (!surface_matches(resolved)) return NULL;
    return (AXUIElementRef)CFBridgingRetain(resolved[@"element"]);
}

static NSRunningApplication *live_frontmost_application(void) {
    // 1. Query Accessibility's live focused application directly (uncached Mach IPC to
    //    WindowServer; stays accurate on background threads and headless processes where
    //    NSWorkspace.sharedWorkspace.frontmostApplication is cached on the main runloop).
    if (AXIsProcessTrusted()) {
        AXUIElementRef systemWide = AXUIElementCreateSystemWide();
        if (systemWide) {
            AXUIElementSetMessagingTimeout(systemWide, 0.2f);
            CFTypeRef focusedApp = NULL;
            if (AXUIElementCopyAttributeValue(
                    systemWide, kAXFocusedApplicationAttribute, &focusedApp) == kAXErrorSuccess &&
                focusedApp && CFGetTypeID(focusedApp) == AXUIElementGetTypeID()) {
                pid_t pid = 0;
                if (AXUIElementGetPid((AXUIElementRef)focusedApp, &pid) == kAXErrorSuccess &&
                    pid > 0) {
                    NSRunningApplication *app =
                        [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
                    if (app) {
                        CFRelease(focusedApp);
                        CFRelease(systemWide);
                        return app;
                    }
                }
            }
            if (focusedApp) {
                CFRelease(focusedApp);
            }
            CFRelease(systemWide);
        }
    }

    // 2. Fallback when AX is unavailable: probe top on-screen layer-0 window owners via
    //    NSRunningApplication.isActive before falling back to NSWorkspace's cached value.
    CFArrayRef rawList = CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID
    );
    if (rawList) {
        NSArray *windows = (__bridge_transfer NSArray *)rawList;
        int checked = 0;
        for (NSDictionary *info in windows) {
            NSNumber *layerNum = info[(__bridge NSString *)kCGWindowLayer];
            if (layerNum && [layerNum intValue] != 0) {
                continue;
            }
            NSNumber *pidNum = info[(__bridge NSString *)kCGWindowOwnerPID];
            if (!pidNum) {
                continue;
            }
            pid_t pid = (pid_t)[pidNum intValue];
            if (pid <= 0) {
                continue;
            }
            NSRunningApplication *app =
                [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
            if (app && app.isActive) {
                return app;
            }
            if (++checked >= 8) {
                break;
            }
        }
    }

    return [[NSWorkspace sharedWorkspace] frontmostApplication];
}

static void raise_ax_window_front(AXUIElementRef axWin) {
    if (!axWin || !AXIsProcessTrusted()) return;
    AXUIElementSetMessagingTimeout(axWin, 0.25f);
    if (copy_ax_bool_attr(axWin, kAXMinimizedAttribute, NO)) {
        (void)AXUIElementSetAttributeValue(axWin, kAXMinimizedAttribute, kCFBooleanFalse);
    }
    (void)AXUIElementSetAttributeValue(axWin, kAXMainAttribute, kCFBooleanTrue);
    (void)AXUIElementPerformAction(axWin, kAXRaiseAction);
}

// Brings a policy-checked, non-self target app (and optional AX window) forward even
// when Cypher is NOT frontmost. On macOS 14+, cooperative activation via
// -[NSRunningApplication activateWithOptions:0] is silently ignored from a background
// caller. Setting kAXFrontmostAttribute via Accessibility (which Cypher holds TCC for),
// raising the exact target window, and calling NSApplicationActivateIgnoringOtherApps
// reliably switches focus to the approved target.
static BOOL request_app_and_window_frontmost(NSRunningApplication *app, AXUIElementRef axWin) {
    if (!app || app.terminated) return NO;
    pid_t pid = app.processIdentifier;
    if (pid <= 0 || pid == getpid()) return NO;

    if (app.hidden) {
        [app unhide];
    }

    if (axWin && AXIsProcessTrusted()) {
        AXUIElementSetMessagingTimeout(axWin, 0.25f);
        if (copy_ax_bool_attr(axWin, kAXMinimizedAttribute, NO)) {
            (void)AXUIElementSetAttributeValue(axWin, kAXMinimizedAttribute, kCFBooleanFalse);
        }
    }

    BOOL axFrontRequested = NO;
    if (AXIsProcessTrusted()) {
        AXUIElementRef appAx = AXUIElementCreateApplication(pid);
        if (appAx) {
            AXUIElementSetMessagingTimeout(appAx, 0.25f);
            if (AXUIElementSetAttributeValue(appAx, kAXFrontmostAttribute, kCFBooleanTrue) ==
                kAXErrorSuccess) {
                axFrontRequested = YES;
            }
            CFRelease(appAx);
        }
    }

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    BOOL appKitRequested = [app activateWithOptions:NSApplicationActivateIgnoringOtherApps];
#pragma clang diagnostic pop

    if (axWin) {
        raise_ax_window_front(axWin);
    }

    return axFrontRequested || appKitRequested || verified_front(pid, 0);
}

static BOOL activate_app_window_deliver(
    NSRunningApplication *app,
    CGWindowID wid,
    AXUIElementRef axWin
) {
    if (!app || app.terminated || app.processIdentifier <= 0 ||
        app.processIdentifier == getpid() || cancelled()) {
        return NO;
    }
    pid_t pid = app.processIdentifier;
    if (verified_front(pid, wid)) return YES;

    cypher_dc_release_bg_focus();

    __block BOOL accepted = NO;
    if (!deliver(^{
        accepted = request_app_and_window_frontmost(app, axWin);
    }) || !accepted) {
        return NO;
    }

    // LaunchServices / WindowServer may switch processes asynchronously before AX
    // reports the new focus. Poll up to 1500ms verifying actual focus, and re-issue
    // kAXMainAttribute/kAXRaiseAction once after the app becomes frontmost if a
    // sibling window initially held key focus.
    CFTimeInterval deadline = CACurrentMediaTime() + 1.5;
    BOOL raisedOnce = NO;
    do {
        if (cancelled() || app.terminated) return NO;
        if (wid != 0 && !window_matches(pid, wid, YES)) return NO;
        if (verified_front(pid, wid)) return YES;
        if (!raisedOnce && axWin && verified_front(pid, 0)) {
            raisedOnce = YES;
            if (!deliver(^{ raise_ax_window_front(axWin); })) return NO;
        }
        usleep(10000);
    } while (CACurrentMediaTime() < deadline);
    return verified_front(pid, wid);
}

static BOOL activate_running_app_compat(NSRunningApplication *app) {
    return activate_app_window_deliver(app, 0, NULL);
}

CypherDcStatus cypher_dc_focus_window(
    uint32_t window_id,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **json_out,
    char **err_out
) {
    @autoreleasepool {
        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        CFArrayRef rawList = CGWindowListCopyWindowInfo(
            kCGWindowListOptionIncludingWindow, window_id
        );
        if (!rawList) {
            set_error(err_out, @"CGWindowListCopyWindowInfo returned NULL");
            return CYPHER_DC_ERR_SYSTEM;
        }
        NSArray *windows = (__bridge_transfer NSArray *)rawList;

        NSDictionary *found = nil;
        for (NSDictionary *info in windows) {
            NSNumber *widNum = info[(__bridge NSString *)kCGWindowNumber];
            if (widNum && [widNum unsignedIntValue] == window_id) {
                found = info;
                break;
            }
        }
        if (!found) {
            set_error(err_out, [NSString stringWithFormat:@"window %u not found", window_id]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }

        pid_t pid = (pid_t)[found[(__bridge NSString *)kCGWindowOwnerPID] intValue];
        if (pid <= 0 || (uint32_t)pid == exclude_pid) {
            set_error(err_out, [NSString stringWithFormat:@"%u", (uint32_t)pid]);
            return CYPHER_DC_ERR_SELF_BLOCKED;
        }
        NSString *bundleId = bundle_id_for_pid(pid);
        if (is_bundle_blocked(bundleId, blocked)) {
            set_error(err_out, bundleId ?: @"");
            return CYPHER_DC_ERR_APP_BLOCKED;
        }

        NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        if (!app) {
            set_error(err_out, [NSString stringWithFormat:@"application for pid %d not running", pid]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }

        if (!window_matches(pid, window_id, YES)) {
            set_error(err_out, [NSString stringWithFormat:@"window %u changed or is no longer visible", window_id]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        // Release any Sky-style background WindowOrderingObserver before bringing
        // the target window to the foreground so it does not push the window back.
        cypher_dc_release_bg_focus();
        AXUIElementRef axWin = copy_ax_window_for_cg_window(pid, window_id, CGRectZero, nil);
        if (!axWin) {
            set_error(err_out, [NSString stringWithFormat:@"could not resolve AXUIElement for window %u", window_id]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        BOOL activated = window_matches(pid, window_id, YES) &&
            activate_app_window_deliver(app, window_id, axWin);
        CFRelease(axWin);
        if (!activated || !verified_front(pid, window_id) || !window_matches(pid, window_id, YES)) {
            set_error(err_out, @"Could not confirm focused window");
            return CYPHER_DC_ERR_SYSTEM;
        }

        NSMutableDictionary *entry = [window_dict_from_cg_info(found) mutableCopy];
        if (!entry) {
            set_error(err_out, @"target window has invalid geometry");
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        entry[@"isFocused"] = activated ? @YES : @NO;
        return serialize_json(entry, json_out, err_out);
    }
}

CypherDcStatus cypher_dc_frontmost_app(
    uint32_t *pid_out,
    char **bundle_id_out,
    char **app_name_out,
    char **err_out
) {
    (void)err_out;
    @autoreleasepool {
        NSRunningApplication *app = live_frontmost_application();
        if (!app) {
            if (pid_out) *pid_out = 0;
            if (bundle_id_out) *bundle_id_out = NULL;
            if (app_name_out) *app_name_out = NULL;
            return CYPHER_DC_OK;
        }
        if (pid_out) {
            *pid_out = (uint32_t)app.processIdentifier;
        }
        if (bundle_id_out) {
            *bundle_id_out = dup_nsstring(app.bundleIdentifier);
        }
        if (app_name_out) {
            *app_name_out = dup_nsstring(app.localizedName);
        }
        return CYPHER_DC_OK;
    }
}

// ============================================================================
// Application Identity, Pre-Launch Resolution & NSWorkspace Launch/Activate
// ============================================================================

static NSString *normalize_app_name_ns(NSString *raw) {
    if (!raw) {
        return @"";
    }
    NSString *trimmed = [raw stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
    if (trimmed.length >= 4 && [[trimmed substringFromIndex:(trimmed.length - 4)] caseInsensitiveCompare:@".app"] == NSOrderedSame) {
        trimmed = [[trimmed substringToIndex:(trimmed.length - 4)]
            stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
    }
    return trimmed;
}

static NSString *bundle_display_name(NSBundle *bundle, NSURL *url) {
    if (bundle) {
        NSString *display = [bundle objectForInfoDictionaryKey:@"CFBundleDisplayName"];
        if ([display isKindOfClass:[NSString class]] && display.length > 0) {
            return display;
        }
        NSString *name = [bundle objectForInfoDictionaryKey:@"CFBundleName"];
        if ([name isKindOfClass:[NSString class]] && name.length > 0) {
            return name;
        }
    }
    if (url) {
        NSString *last = [[url lastPathComponent] stringByDeletingPathExtension];
        if (last.length > 0) {
            return last;
        }
    }
    return @"";
}

static NSRunningApplication *find_best_running_app_for_bundle_id(NSString *bundleId) {
    if (bundleId.length == 0) {
        return nil;
    }
    NSArray<NSRunningApplication *> *apps =
        [NSRunningApplication runningApplicationsWithBundleIdentifier:bundleId];
    NSRunningApplication *fallback = nil;
    for (NSRunningApplication *app in apps) {
        if (app.isTerminated) {
            continue;
        }
        if (app.activationPolicy == NSApplicationActivationPolicyRegular) {
            return app;
        }
        if (!fallback) {
            fallback = app;
        }
    }
    return fallback;
}

static NSRunningApplication *find_best_running_app_for_name(NSString *cleanName, BOOL *ambiguous) {
    if (cleanName.length == 0) {
        return nil;
    }
    NSArray<NSRunningApplication *> *apps = [[NSWorkspace sharedWorkspace] runningApplications];
    NSRunningApplication *fallback = nil;
    for (NSRunningApplication *app in apps) {
        if (app.isTerminated) {
            continue;
        }
        NSString *loc = normalize_app_name_ns(app.localizedName);
        NSString *bundleStem = app.bundleURL
            ? normalize_app_name_ns([app.bundleURL lastPathComponent])
            : @"";
        BOOL matches =
            (loc.length > 0 && [loc caseInsensitiveCompare:cleanName] == NSOrderedSame) ||
            (bundleStem.length > 0 && [bundleStem caseInsensitiveCompare:cleanName] == NSOrderedSame);
        if (!matches) continue;
        if (fallback) { *ambiguous = YES; return nil; }
        fallback = app;
    }
    return fallback;
}

static NSURL *search_app_bundle_in_dir(
    NSFileManager *fm,
    NSString *dirPath,
    NSString *cleanName,
    int maxSubdirDepth
) {
    BOOL isDir = NO;
    if (![fm fileExistsAtPath:dirPath isDirectory:&isDir] || !isDir) {
        return nil;
    }
    NSError *err = nil;
    NSArray<NSString *> *entries = [fm contentsOfDirectoryAtPath:dirPath error:&err];
    if (!entries) {
        return nil;
    }

    NSURL *bundleNameMatch = nil;
    NSMutableArray<NSString *> *subdirs = [NSMutableArray array];
    for (NSString *entry in entries) {
        if ([entry hasPrefix:@"."]) {
            continue;
        }
        NSString *fullPath = [dirPath stringByAppendingPathComponent:entry];
        if ([[entry pathExtension] caseInsensitiveCompare:@"app"] == NSOrderedSame) {
            NSString *stem = [entry stringByDeletingPathExtension];
            if ([stem caseInsensitiveCompare:cleanName] == NSOrderedSame) {
                return [NSURL fileURLWithPath:fullPath];
            }
            if (!bundleNameMatch) {
                NSBundle *b = [NSBundle bundleWithPath:fullPath];
                NSString *disp = normalize_app_name_ns(bundle_display_name(b, nil));
                if (disp.length > 0 && [disp caseInsensitiveCompare:cleanName] == NSOrderedSame) {
                    bundleNameMatch = [NSURL fileURLWithPath:fullPath];
                }
            }
        } else if (maxSubdirDepth > 0) {
            BOOL childIsDir = NO;
            if ([fm fileExistsAtPath:fullPath isDirectory:&childIsDir] && childIsDir) {
                [subdirs addObject:fullPath];
            }
        }
    }
    if (bundleNameMatch) {
        return bundleNameMatch;
    }
    if (maxSubdirDepth > 0) {
        for (NSString *sub in subdirs) {
            NSURL *found = search_app_bundle_in_dir(fm, sub, cleanName, maxSubdirDepth - 1);
            if (found) {
                return found;
            }
        }
    }
    return nil;
}

static NSURL *find_installed_app_url_by_name(NSString *cleanName) {
    if (cleanName.length == 0) {
        return nil;
    }
    NSFileManager *fm = [NSFileManager defaultManager];
    NSString *homeApps = [NSHomeDirectory() stringByAppendingPathComponent:@"Applications"];
    NSArray<NSString *> *roots = @[
        @"/Applications",
        @"/System/Applications",
        @"/System/Applications/Utilities",
        homeApps,
        @"/System/Library/CoreServices",
    ];
    NSString *fileName = [NSString stringWithFormat:@"%@.app", cleanName];
    for (NSString *root in roots) {
        NSString *direct = [root stringByAppendingPathComponent:fileName];
        BOOL isDir = NO;
        if ([fm fileExistsAtPath:direct isDirectory:&isDir] && isDir) {
            return [NSURL fileURLWithPath:direct];
        }
    }
    for (NSString *root in roots) {
        int depth = ([root isEqualToString:@"/Applications"] || [root isEqualToString:homeApps]) ? 1 : 0;
        NSURL *found = search_app_bundle_in_dir(fm, root, cleanName, depth);
        if (found) {
            return found;
        }
    }
    return nil;
}

static NSDictionary *resolve_app_candidate(
    NSString *rawAppName,
    NSString *rawBundleId,
    NSRunningApplication **runningOut,
    NSURL **urlOut
) {
    if (runningOut) *runningOut = nil;
    if (urlOut) *urlOut = nil;

    NSString *bundleId = rawBundleId
        ? [rawBundleId stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]]
        : @"";
    NSString *cleanName = normalize_app_name_ns(rawAppName);

    NSRunningApplication *running = nil;
    NSURL *appUrl = nil;

    if (bundleId.length > 0) {
        running = find_best_running_app_for_bundle_id(bundleId);
        appUrl = [[NSWorkspace sharedWorkspace] URLForApplicationWithBundleIdentifier:bundleId];
        if (!appUrl && running.bundleURL) {
            appUrl = running.bundleURL;
        }
    }

    if (!bundleId.length && !running && !appUrl && cleanName.length > 0) {
        BOOL ambiguous = NO;
        running = find_best_running_app_for_name(cleanName, &ambiguous);
        if (ambiguous) return nil;
        if (running.bundleURL) {
            appUrl = running.bundleURL;
        }
        if (!appUrl) {
            appUrl = find_installed_app_url_by_name(cleanName);
        }
        if (!running && appUrl) {
            NSBundle *bundle = [NSBundle bundleWithURL:appUrl];
            if (bundle.bundleIdentifier.length > 0) {
                running = find_best_running_app_for_bundle_id(bundle.bundleIdentifier);
            }
        }
    }

    if (!running && !appUrl) {
        return nil;
    }

    NSBundle *bundle = appUrl ? [NSBundle bundleWithURL:appUrl] : nil;
    NSString *resolvedBundleId = running.bundleIdentifier;
    if (resolvedBundleId.length == 0) {
        resolvedBundleId = bundle.bundleIdentifier;
    }
    if (!resolvedBundleId.length || (bundleId.length &&
        [bundleId caseInsensitiveCompare:resolvedBundleId] != NSOrderedSame)) return nil;

    NSString *resolvedName = running.localizedName;
    if (resolvedName.length == 0) {
        resolvedName = bundle_display_name(bundle, appUrl);
    }
    if (resolvedName.length == 0) {
        resolvedName = cleanName.length > 0 ? cleanName : (resolvedBundleId ?: @"");
    }

    NSArray<NSRunningApplication *> *sameBundleApps =
        [NSRunningApplication runningApplicationsWithBundleIdentifier:resolvedBundleId];
    NSUInteger regularCount = 0;
    for (NSRunningApplication *inst in sameBundleApps) {
        if (!inst.isTerminated && inst.activationPolicy == NSApplicationActivationPolicyRegular) {
            regularCount++;
        }
    }
    if (regularCount > 1)
        return nil;
    if (runningOut) *runningOut = running;
    if (urlOut) *urlOut = appUrl;

    BOOL isRunning = (running != nil && !running.isTerminated);
    NSMutableDictionary *dict = [NSMutableDictionary dictionaryWithDictionary:@{
        @"appName": resolvedName,
        @"isRunning": isRunning ? @YES : @NO,
    }];
    if (resolvedBundleId.length > 0) {
        dict[@"bundleId"] = resolvedBundleId;
    }
    if (appUrl.path.length > 0) {
        dict[@"bundlePath"] = appUrl.path;
    }
    if (running != nil && !running.isTerminated && running.processIdentifier > 0) {
        dict[@"pid"] = @((uint32_t)running.processIdentifier);
    }
    return dict;
}

CypherDcStatus cypher_dc_app_identity_for_pid(
    uint32_t pid,
    char **json_out,
    char **err_out
) {
    @autoreleasepool {
        if (!json_out) {
            set_error(err_out, @"json_out is NULL");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        *json_out = NULL;
        if (pid == 0) {
            return CYPHER_DC_OK;
        }
        NSRunningApplication *app =
            [NSRunningApplication runningApplicationWithProcessIdentifier:(pid_t)pid];
        NSString *name = app.localizedName;
        NSString *bundleId = app.bundleIdentifier;
        NSString *bundlePath = app.bundleURL.path;

        if (!app && pid == (uint32_t)getpid()) {
            NSBundle *mainBundle = [NSBundle mainBundle];
            if (mainBundle) {
                bundleId = mainBundle.bundleIdentifier;
                bundlePath = mainBundle.bundlePath;
                name = bundle_display_name(mainBundle, mainBundle.bundleURL);
            }
        }
        if (name.length == 0 && bundleId.length == 0) {
            return CYPHER_DC_OK;
        }
        NSMutableDictionary *dict = [NSMutableDictionary dictionaryWithDictionary:@{
            @"appName": name.length > 0 ? name : (bundleId ?: @""),
            @"pid": @(pid),
            @"isRunning": @YES,
        }];
        if (bundleId.length > 0) {
            dict[@"bundleId"] = bundleId;
        }
        if (bundlePath.length > 0) {
            dict[@"bundlePath"] = bundlePath;
        }
        return serialize_json(dict, json_out, err_out);
    }
}

CypherDcStatus cypher_dc_resolve_app(
    const char *app_name,
    const char *bundle_id,
    char **json_out,
    char **err_out
) {
    @autoreleasepool {
        if (!json_out) {
            set_error(err_out, @"json_out is NULL");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        *json_out = NULL;
        NSString *nsName = app_name ? [NSString stringWithUTF8String:app_name] : nil;
        NSString *nsBundle = bundle_id ? [NSString stringWithUTF8String:bundle_id] : nil;
        if (normalize_app_name_ns(nsName).length == 0 &&
            [nsBundle stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]].length == 0) {
            set_error(err_out, @"open_app requires appName and/or bundleId");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }

        NSDictionary *resolved = resolve_app_candidate(nsName, nsBundle, NULL, NULL);
        if (!resolved) {
            set_error(err_out, @"Application not found or ambiguous; use an exact bundle ID");
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        return serialize_json(resolved, json_out, err_out);
    }
}

static CGWindowID focused_window_id_for_pid(pid_t pid) {
    if (pid <= 0) {
        return 0;
    }
    const CypherSpiTable *spi = cypher_spi();
    // Skip AXUIElement queries against our own PID: HIServices short-circuits Mach IPC
    // for self-PID and synchronously invokes AppKit on the calling (background) thread.
    // CoreGraphics CGWindowListCopyWindowInfo below is thread-safe and returns our
    // frontmost layer-0 window directly.
    if (pid != getpid() && AXIsProcessTrusted() && spi->AXUIElementGetWindow != NULL) {
        AXUIElementRef appElem = AXUIElementCreateApplication(pid);
        if (appElem) {
            AXUIElementSetMessagingTimeout(appElem, 0.2f);
            CFTypeRef focusedWin = NULL;
            CGWindowID wid = 0;
            if (AXUIElementCopyAttributeValue(appElem, kAXFocusedWindowAttribute, &focusedWin) == kAXErrorSuccess &&
                direct_ax_owner((AXUIElementRef)focusedWin, pid)) {
                if (spi->AXUIElementGetWindow((AXUIElementRef)focusedWin, &wid) == kAXErrorSuccess && wid != 0) {
                    CFRelease(focusedWin);
                    CFRelease(appElem);
                    return wid;
                }
            }
            if (focusedWin) CFRelease(focusedWin);
            CFRelease(appElem);
        }
    }
    if (pid == getpid()) {
        uint32_t hudWinNum = atomic_load(&g_hud_window_number);
        uint32_t overlayWinNum = atomic_load(&g_overlay_window_number);
        CFArrayRef rawList = CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID
        );
        if (rawList) {
            NSArray *windows = (__bridge_transfer NSArray *)rawList;
            for (NSDictionary *info in windows) {
                if ([info[(__bridge NSString *)kCGWindowOwnerPID] intValue] != pid) continue;
                if ([info[(__bridge NSString *)kCGWindowLayer] intValue] != 0) continue;
                uint32_t wid = [info[(__bridge NSString *)kCGWindowNumber] unsignedIntValue];
                if (wid == 0 || wid == hudWinNum || wid == overlayWinNum) continue;
                return (CGWindowID)wid;
            }
        }
    }
    return 0;
}

static CGWindowID main_window_id_for_pid(pid_t pid) {
    if (pid <= 0 || pid == getpid() || !AXIsProcessTrusted()) {
        return 0;
    }
    const CypherSpiTable *spi = cypher_spi();
    if (!spi->AXUIElementGetWindow) {
        return 0;
    }
    AXUIElementRef appElem = AXUIElementCreateApplication(pid);
    if (!appElem) {
        return 0;
    }
    AXUIElementSetMessagingTimeout(appElem, 0.2f);
    CFTypeRef mainWin = NULL;
    CGWindowID wid = 0;
    if (AXUIElementCopyAttributeValue(appElem, kAXMainWindowAttribute, &mainWin) == kAXErrorSuccess &&
        direct_ax_owner((AXUIElementRef)mainWin, pid)) {
        (void)spi->AXUIElementGetWindow((AXUIElementRef)mainWin, &wid);
    }
    if (mainWin) CFRelease(mainWin);
    CFRelease(appElem);
    return wid;
}

// Locate a foreign process's AXWindow for a given CGWindowID without requiring TLS `op`.
// Strictly refuses self-PID to preserve off-main-thread AppKit safety.
static AXUIElementRef copy_ax_window_for_cg_window_unscoped(pid_t pid, CGWindowID wid) {
    if (pid <= 0 || pid == getpid() || !wid || !AXIsProcessTrusted()) {
        return NULL;
    }
    const CypherSpiTable *spi = cypher_spi();
    if (!spi->AXUIElementGetWindow) {
        return NULL;
    }
    AXUIElementRef appElem = AXUIElementCreateApplication(pid);
    if (!appElem) {
        return NULL;
    }
    AXUIElementSetMessagingTimeout(appElem, 0.25f);
    AXUIElementRef found = NULL;
    CFTypeRef winArrayRef = NULL;
    if (AXUIElementCopyAttributeValue(appElem, kAXWindowsAttribute, &winArrayRef) == kAXErrorSuccess &&
        winArrayRef && CFGetTypeID(winArrayRef) == CFArrayGetTypeID()) {
        NSArray *wins = (__bridge_transfer NSArray *)winArrayRef;
        for (id obj in wins) {
            AXUIElementRef candidate = as_ax(obj);
            if (!direct_ax_owner(candidate, pid)) continue;
            CGWindowID cwid = 0;
            if (spi->AXUIElementGetWindow(candidate, &cwid) == kAXErrorSuccess && cwid == wid) {
                found = (AXUIElementRef)CFRetain(candidate);
                break;
            }
        }
    } else if (winArrayRef) {
        CFRelease(winArrayRef);
    }
    CFRelease(appElem);
    return found;
}

// If `attachedWid` belongs to an attached AXSheet/AXDialog/AXAlert that is not listed at
// top-level kAXWindowsAttribute (e.g. Apple Maps Notifications sheet), locate and return
// its owning host AXWindow so `present_window_for_user` raises the exact window + sheet.
static AXUIElementRef copy_ax_host_window_for_attached_cg_window(pid_t pid, CGWindowID attachedWid) {
    if (pid <= 0 || pid == getpid() || !attachedWid || !AXIsProcessTrusted()) {
        return NULL;
    }
    const CypherSpiTable *spi = cypher_spi();
    if (!spi->AXUIElementGetWindow) {
        return NULL;
    }
    AXUIElementRef appElem = AXUIElementCreateApplication(pid);
    if (!appElem) {
        return NULL;
    }
    AXUIElementSetMessagingTimeout(appElem, 0.25f);
    AXUIElementRef hostFound = NULL;
    CFTypeRef winArrayRef = NULL;
    if (AXUIElementCopyAttributeValue(appElem, kAXWindowsAttribute, &winArrayRef) == kAXErrorSuccess &&
        winArrayRef && CFGetTypeID(winArrayRef) == CFArrayGetTypeID()) {
        NSArray *wins = (__bridge_transfer NSArray *)winArrayRef;
        for (id obj in wins) {
            AXUIElementRef winAx = as_ax(obj);
            if (!direct_ax_owner(winAx, pid)) continue;
            AXUIElementSetMessagingTimeout(winAx, 0.1f);
            // 1. Check AppKit AXSheets attribute.
            id sheetsObj = surface_attr(winAx, CFSTR("AXSheets"));
            if ([sheetsObj isKindOfClass:NSArray.class]) {
                for (id sheet in (NSArray *)sheetsObj) {
                    AXUIElementRef sax = as_ax(sheet);
                    CGWindowID swid = 0;
                    if (direct_ax_owner(sax, pid) &&
                        spi->AXUIElementGetWindow(sax, &swid) == kAXErrorSuccess &&
                        swid == attachedWid) {
                        hostFound = (AXUIElementRef)CFRetain(winAx);
                        break;
                    }
                }
            }
            if (hostFound) break;
            // 2. Check direct AXChildren for attached-layer roles (AXSheet/AXDialog/AXAlert).
            id childrenObj = surface_attr(winAx, kAXChildrenAttribute);
            if ([childrenObj isKindOfClass:NSArray.class]) {
                NSArray *children = (NSArray *)childrenObj;
                NSUInteger limit = MIN(children.count, (NSUInteger)64);
                for (NSUInteger i = 0; i < limit; i++) {
                    AXUIElementRef cax = as_ax(children[i]);
                    if (!direct_ax_owner(cax, pid)) continue;
                    CGWindowID cwid = 0;
                    if (spi->AXUIElementGetWindow(cax, &cwid) == kAXErrorSuccess && cwid == attachedWid) {
                        hostFound = (AXUIElementRef)CFRetain(winAx);
                        break;
                    }
                }
            }
            if (hostFound) break;
        }
    } else if (winArrayRef) {
        CFRelease(winArrayRef);
    }
    CFRelease(appElem);
    return hostFound;
}

static void restore_activate_app_safely(NSRunningApplication *app) {
    if (!app || app.isTerminated) {
        return;
    }
    if (app.processIdentifier == getpid()) {
        if (NSApp != nil) {
            void (^activateSelf)(void) = ^{
                [app activateWithOptions:0];
            };
            if ([NSThread isMainThread]) {
                activateSelf();
            } else {
                dispatch_async(dispatch_get_main_queue(), activateSelf);
            }
        }
        return;
    }
    [app activateWithOptions:0];
}

static void raise_window_by_ax(pid_t pid, CGWindowID wid) {
    if (pid <= 0 || wid == 0) {
        return;
    }
    // Never invoke AXUIElement APIs targeting our own process off the main thread:
    // HIServices short-circuits IPC for self-PID and calls AppKit's
    // -[NSWindow makeKeyAndOrderFront:] synchronously on the calling thread,
    // crashing with SIGTRAP ("Must only be used from the main thread").
    if (pid == getpid()) {
        if (NSApp != nil) {
            void (^raiseSelf)(void) = ^{
                NSWindow *win = [NSApp windowWithWindowNumber:(NSInteger)wid];
                if (win != nil) {
                    [win orderFront:nil];
                }
            };
            if ([NSThread isMainThread]) {
                raiseSelf();
            } else {
                dispatch_async(dispatch_get_main_queue(), raiseSelf);
            }
        }
        return;
    }
    if (!AXIsProcessTrusted()) {
        return;
    }
    AXUIElementRef axWin = copy_ax_window_for_cg_window_unscoped(pid, wid);
    if (axWin) {
        AXUIElementSetMessagingTimeout(axWin, 0.25f);
        (void)AXUIElementPerformAction(axWin, kAXRaiseAction);
        CFRelease(axWin);
    }
}

bool cypher_dc_test_self_pid_off_main_guards(void) {
    if ([NSThread isMainThread]) {
        return false;
    }
    pid_t selfPid = getpid();
    if (copy_ax_window_for_cg_window(selfPid, UINT32_MAX, CGRectZero, nil) != NULL) {
        return false;
    }
    if (copy_ax_window_for_cg_window_unscoped(selfPid, UINT32_MAX) != NULL) {
        return false;
    }
    if (window_matches(selfPid, UINT32_MAX, YES)) {
        return false;
    }
    (void)focused_window_id_for_pid(selfPid);
    (void)main_window_id_for_pid(selfPid);
    raise_window_by_ax(selfPid, 1);
    restore_activate_app_safely([NSRunningApplication currentApplication]);
    return true;
}

// User-initiated non-input helper: brings an approved target application window
// (and any attached sheet/dialog) to the front so the user can inspect or answer
// a prompt directly. Never sends mouse or keyboard input.
CypherDcStatus cypher_dc_present_window_for_user(
    uint32_t pid,
    uint32_t window_id,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
) {
    @autoreleasepool {
        if (pid == 0 || pid > (uint32_t)INT32_MAX) {
            set_error(err_out, @"present_window_for_user requires a valid PID");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        pid_t targetPid = (pid_t)pid;
        if (targetPid == getpid() || (exclude_pid != 0 && pid == exclude_pid)) {
            set_error(err_out, [NSString stringWithFormat:@"%u", pid]);
            return CYPHER_DC_ERR_SELF_BLOCKED;
        }
        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        NSRunningApplication *app =
            [NSRunningApplication runningApplicationWithProcessIdentifier:targetPid];
        if (!app || app.isTerminated) {
            set_error(err_out, [NSString stringWithFormat:@"application for pid %u is not running", pid]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        NSString *bundleId = app.bundleIdentifier ?: bundle_id_for_pid(targetPid);
        if (is_bundle_blocked(bundleId, blocked)) {
            set_error(err_out, bundleId ?: @"blocked");
            return CYPHER_DC_ERR_APP_BLOCKED;
        }

        // Release any active WindowOrderingObserver so it does not push the app back.
        cypher_dc_release_bg_focus();

        if (app.isHidden) {
            [app unhide];
        }

        AXUIElementRef targetWin = NULL;
        if (AXIsProcessTrusted()) {
            if (window_id != 0) {
                targetWin = copy_ax_window_for_cg_window_unscoped(targetPid, (CGWindowID)window_id);
                if (!targetWin) {
                    targetWin = copy_ax_host_window_for_attached_cg_window(targetPid, (CGWindowID)window_id);
                }
            }
            if (!targetWin) {
                AXUIElementRef appElem = AXUIElementCreateApplication(targetPid);
                if (appElem) {
                    AXUIElementSetMessagingTimeout(appElem, 0.25f);
                    CFTypeRef candidate = NULL;
                    if (AXUIElementCopyAttributeValue(appElem, kAXFocusedWindowAttribute, &candidate) == kAXErrorSuccess &&
                        direct_ax_owner((AXUIElementRef)candidate, targetPid)) {
                        targetWin = (AXUIElementRef)candidate;
                    } else {
                        if (candidate) CFRelease(candidate);
                        candidate = NULL;
                        if (AXUIElementCopyAttributeValue(appElem, kAXMainWindowAttribute, &candidate) == kAXErrorSuccess &&
                            direct_ax_owner((AXUIElementRef)candidate, targetPid)) {
                            targetWin = (AXUIElementRef)candidate;
                        } else {
                            if (candidate) CFRelease(candidate);
                            candidate = NULL;
                            if (AXUIElementCopyAttributeValue(appElem, kAXWindowsAttribute, &candidate) == kAXErrorSuccess &&
                                candidate && CFGetTypeID(candidate) == CFArrayGetTypeID()) {
                                NSArray *wins = (__bridge_transfer NSArray *)candidate;
                                for (id obj in wins) {
                                    AXUIElementRef ax = as_ax(obj);
                                    if (direct_ax_owner(ax, targetPid)) {
                                        targetWin = (AXUIElementRef)CFRetain(ax);
                                        break;
                                    }
                                }
                            } else if (candidate) {
                                CFRelease(candidate);
                            }
                        }
                    }
                    CFRelease(appElem);
                }
            }
        }

        (void)request_app_and_window_frontmost(app, targetWin);

        if (targetWin) {
            // Brief best-effort poll so if another sibling window took focus on
            // activation, we re-raise targetWin and its attached sheets once frontmost.
            CFTimeInterval deadline = CACurrentMediaTime() + 0.3;
            while (!app.isTerminated && !verified_front(targetPid, 0) &&
                   CACurrentMediaTime() < deadline) {
                usleep(10000);
            }
            if (!app.isTerminated) {
                raise_ax_window_front(targetWin);

                // Also raise any attached sheet/dialog so permission prompts sit on top.
                id sheetsObj = surface_attr(targetWin, CFSTR("AXSheets"));
                if ([sheetsObj isKindOfClass:NSArray.class]) {
                    for (id sheet in (NSArray *)sheetsObj) {
                        AXUIElementRef sax = as_ax(sheet);
                        if (direct_ax_owner(sax, targetPid)) {
                            AXUIElementSetMessagingTimeout(sax, 0.2f);
                            (void)AXUIElementPerformAction(sax, kAXRaiseAction);
                        }
                    }
                }
                id childrenObj = surface_attr(targetWin, kAXChildrenAttribute);
                if ([childrenObj isKindOfClass:NSArray.class]) {
                    NSArray *children = (NSArray *)childrenObj;
                    NSUInteger limit = MIN(children.count, (NSUInteger)64);
                    for (NSUInteger i = 0; i < limit; i++) {
                        AXUIElementRef cax = as_ax(children[i]);
                        if (!direct_ax_owner(cax, targetPid)) continue;
                        NSString *role = copy_ax_string_attr(cax, kAXRoleAttribute);
                        if ([role isEqual:@"AXSheet"] || [role isEqual:@"AXDialog"] || [role isEqual:@"AXAlert"]) {
                            AXUIElementSetMessagingTimeout(cax, 0.2f);
                            (void)AXUIElementPerformAction(cax, kAXRaiseAction);
                        }
                    }
                }
            }
            CFRelease(targetWin);
        }
        return CYPHER_DC_OK;
    }
}

static NSArray<NSNumber *> *visible_layer0_window_ids_for_pid(pid_t pid) {
    NSMutableArray<NSNumber *> *ids = [NSMutableArray array];
    if (pid <= 0) return ids;
    CFArrayRef rawList = CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID
    );
    if (!rawList) return ids;
    NSArray *windows = (__bridge_transfer NSArray *)rawList;
    for (NSDictionary *info in windows) {
        if ([info[(__bridge NSString *)kCGWindowOwnerPID] intValue] != pid) continue;
        if ([info[(__bridge NSString *)kCGWindowLayer] intValue] != 0) continue;
        NSDictionary *bd = info[(__bridge NSString *)kCGWindowBounds];
        CGRect r = CGRectZero;
        if (!bd || !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bd, &r) ||
            r.size.width < 1.0 || r.size.height < 1.0) continue;
        uint32_t wid = [info[(__bridge NSString *)kCGWindowNumber] unsignedIntValue];
        if (wid != 0) {
            [ids addObject:@(wid)];
        }
    }
    return ids;
}

// An empty on-screen list alone does not mean an app has no windows. AXWindows
// includes minimized windows and windows on other Spaces. Never infer zero from
// a failed query, a hidden app or an app still restoring its startup windows.
static BOOL needs_reopen(pid_t pid, BOOL hidden, BOOL ready, NSArray *onScreen,
                         AXError (^countWindows)(CFIndex *)) {
    if (pid <= 0 || hidden || !ready || !onScreen) return NO;
    for (NSDictionary *row in onScreen) {
        if ([row[(__bridge id)kCGWindowOwnerPID] intValue] == pid &&
            [row[(__bridge id)kCGWindowLayer] intValue] == 0) return NO;
    }
    CFIndex count = -1;
    return countWindows(&count) == kAXErrorSuccess && count == 0;
}

static CypherDcStatus reopen_if_windowless(NSRunningApplication *app, bool activate, char **err_out) {
    pid_t pid = app.processIdentifier;
    if (cancelled()) {
        set_error(err_out, @"reopen aborted by cancellation");
        return CYPHER_DC_ERR_ABORTED;
    }
    if (pid <= 0 || pid == getpid() || (uint32_t)pid != op.target.pid ||
        !approved_bundle(app.bundleIdentifier)) {
        set_error(err_out, @"application identity is not approved for reopen");
        return CYPHER_DC_ERR_APP_BLOCKED;
    }
    NSArray *rows = CFBridgingRelease(CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
    BOOL empty = needs_reopen(pid, app.hidden, app.finishedLaunching, rows, ^AXError(CFIndex *count) {
        if (!AXIsProcessTrusted()) return kAXErrorAPIDisabled;
        AXUIElementRef element = AXUIElementCreateApplication(pid);
        if (!element) return kAXErrorFailure;
        AXUIElementSetMessagingTimeout(element, 0.3f);
        AXError status = AXUIElementGetAttributeValueCount(element, kAXWindowsAttribute, count);
        CFRelease(element);
        return status;
    });
    if (!empty) return CYPHER_DC_OK;

    // Like a Dock reopen, but addressed to this process only. No global input,
    // launch-by-name, activation fallback, interactive permission prompt or retry.
    NSAppleEventDescriptor *event = [NSAppleEventDescriptor appleEventWithEventClass:kCoreEventClass
        eventID:kAEReopenApplication targetDescriptor:[NSAppleEventDescriptor descriptorWithProcessIdentifier:pid]
        returnID:kAutoGenerateReturnID transactionID:kAnyTransactionID];
    [event setParamDescriptor:[NSAppleEventDescriptor descriptorWithBoolean:activate]
                  forKeyword:kAEApplicationActivationExpected];
    NSRunningApplication *current = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
    if (!event || ![app isEqual:current] || current.terminated || current.hidden ||
        !approved_bundle(current.bundleIdentifier)) {
        set_error(err_out, @"Application changed before reopen; refresh the window list");
        return CYPHER_DC_ERR_NOT_FOUND;
    }
    __block OSStatus status = noErr;
    if (!deliver(^{
        status = AESendMessage(event.aeDesc, NULL, kAENoReply | kAENeverInteract |
            kAEDontReconnect | kAEDoNotPromptForUserConsent, kAEDefaultTimeout);
    })) {
        set_error(err_out, @"reopen AppleEvent aborted by cancellation");
        return CYPHER_DC_ERR_ABORTED;
    }
    if (status != noErr) {
        set_error(err_out, [NSString stringWithFormat:@"Cannot reopen the approved app (OSStatus %d); open a window manually", (int)status]);
        return CYPHER_DC_ERR_SYSTEM;
    }
    // Sending the request does not prove a window exists. The controller polls
    // and binds only a unique visible window with the same PID and bundle ID.
    return CYPHER_DC_OK;
}

CypherDcStatus cypher_dc_open_app(
    const char *app_name,
    const char *bundle_id,
    bool activate,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **json_out,
    char **err_out
) {
    @autoreleasepool {
        if (!json_out) {
            set_error(err_out, @"json_out is NULL");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        *json_out = NULL;

        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        NSString *nsName = app_name ? [NSString stringWithUTF8String:app_name] : nil;
        NSString *nsBundle = bundle_id ? [NSString stringWithUTF8String:bundle_id] : nil;

        if (is_bundle_blocked(nsBundle, blocked)) {
            set_error(err_out, nsBundle ?: @"");
            return CYPHER_DC_ERR_APP_BLOCKED;
        }

        NSRunningApplication *running = nil;
        NSURL *appUrl = nil;
        NSDictionary *resolved = resolve_app_candidate(nsName, nsBundle, &running, &appUrl);
        if (!resolved) {
            set_error(err_out, @"Application not found or ambiguous; use an exact bundle ID");
            return CYPHER_DC_ERR_NOT_FOUND;
        }

        NSNumber *resolvedPidNum = resolved[@"pid"];
        if (resolvedPidNum && (uint32_t)[resolvedPidNum unsignedIntValue] == exclude_pid) {
            set_error(err_out, [NSString stringWithFormat:@"%u", exclude_pid]);
            return CYPHER_DC_ERR_SELF_BLOCKED;
        }
        NSString *resolvedBundleId = resolved[@"bundleId"];
        if (is_bundle_blocked(resolvedBundleId, blocked)) {
            set_error(err_out, resolvedBundleId ?: @"");
            return CYPHER_DC_ERR_APP_BLOCKED;
        }

        BOOL wasRunning = (running != nil && !running.isTerminated);
        NSRunningApplication *finalApp = running;

        if (!approved_bundle(resolvedBundleId) || op.target.pid != resolvedPidNum.unsignedIntValue ||
            resolvedPidNum.intValue == getpid() || cancelled()) {
            set_error(err_out, @"Launch identity changed or operation cancelled");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        if (wasRunning) {
            if (activate) {
                pid_t pid = running.processIdentifier;
                CGWindowID key = focused_window_id_for_pid(pid);
                NSDictionary *surface = key ? resolve_surface(pid, key) : nil;
                if (system_decision_active()) {
                    set_error(err_out, @"[decision.required] macOS system prompt active; let the user handle this decision.");
                    return CYPHER_DC_ERR_INVALID_ARGUMENT;
                }
                if (surface[@"decision"]) {
                    set_error(err_out, @"[decision.required] No activation sent. Let the user handle this decision.");
                    return CYPHER_DC_ERR_INVALID_ARGUMENT;
                }
                cypher_dc_release_bg_focus();
            }
            CypherDcStatus status = reopen_if_windowless(running, activate, err_out);
            if (status != CYPHER_DC_OK) return status;
            if (activate && !activate_running_app_compat(running)) {
                if (cancelled()) {
                    set_error(err_out, @"open_app activation aborted by cancellation");
                    return CYPHER_DC_ERR_ABORTED;
                }
                set_error(err_out, @"Could not verify the approved app's foreground activation");
                return CYPHER_DC_ERR_SYSTEM;
            }
        } else {
            if (!appUrl || !approved_bundle([NSBundle bundleWithURL:appUrl].bundleIdentifier) ||
                [NSThread isMainThread]) {
                set_error(err_out, @"Cannot cold-launch unverified app bundle or from main thread");
                return CYPHER_DC_ERR_INVALID_ARGUMENT;
            }
            NSWorkspaceOpenConfiguration *config = [NSWorkspaceOpenConfiguration configuration];
            config.activates = activate;
            config.createsNewApplicationInstance = NO;
            config.allowsRunningApplicationSubstitution = NO;
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            __block NSRunningApplication *launched = nil;
            if (cancelled()) {
                set_error(err_out, @"open_app launch aborted by cancellation");
                return CYPHER_DC_ERR_ABORTED;
            }
            if (!deliver(^{ [[NSWorkspace sharedWorkspace] openApplicationAtURL:appUrl configuration:config
                completionHandler:^(NSRunningApplication *opened, NSError *error) {
                    if (!error) launched = opened;
                    dispatch_semaphore_signal(sem);
                }]; })) {
                set_error(err_out, @"open_app launch aborted by cancellation");
                return CYPHER_DC_ERR_ABORTED;
            }
            if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 5LL * NSEC_PER_SEC)) != 0) {
                set_error(err_out, @"Timed out waiting for macOS to launch the requested application");
                return CYPHER_DC_ERR_SYSTEM;
            }
            finalApp = launched;
        }
        if (cancelled()) {
            set_error(err_out, @"open_app aborted by cancellation");
            return CYPHER_DC_ERR_ABORTED;
        }
        if (!finalApp || finalApp.terminated || finalApp.processIdentifier <= 0 ||
            finalApp.processIdentifier == getpid() || (uint32_t)finalApp.processIdentifier == exclude_pid ||
            !approved_bundle(finalApp.bundleIdentifier)) {
            set_error(err_out, @"launched application did not produce a verifiable running process");
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        // Report actual activation honestly: cold-launching or reopening an app on macOS
        // often brings it forward asynchronously; wait up to 1.0s on cold launch when activate=true.
        BOOL actual = verified_front(finalApp.processIdentifier, 0);
        if (!wasRunning && activate && !actual) {
            CFTimeInterval frontDeadline = CACurrentMediaTime() + 1.0;
            while (!actual && !cancelled() && !finalApp.terminated && CACurrentMediaTime() < frontDeadline) {
                usleep(20000);
                actual = verified_front(finalApp.processIdentifier, 0);
            }
            if (cancelled()) {
                set_error(err_out, @"open_app cold-launch activation wait aborted by cancellation");
                return CYPHER_DC_ERR_ABORTED;
            }
        }
        if (activate && !actual) {
            set_error(err_out, @"The approved app did not retain foreground focus");
            return CYPHER_DC_ERR_SYSTEM;
        }

        NSString *finalName = finalApp.localizedName;
        if (finalName.length == 0) {
            finalName = resolved[@"appName"] ?: @"";
        }
        NSString *finalBundle = finalApp.bundleIdentifier;
        if (finalBundle.length == 0) {
            finalBundle = resolvedBundleId;
        }

        pid_t finalPid = finalApp.processIdentifier;
        NSArray<NSNumber *> *visibleWids = visible_layer0_window_ids_for_pid(finalPid);
        CGWindowID preferredWid = 0;
        if (visibleWids.count > 0) {
            CGWindowID focWid = focused_window_id_for_pid(finalPid);
            if (focWid != 0 && [visibleWids containsObject:@(focWid)]) {
                preferredWid = focWid;
            } else {
                CGWindowID mainWid = main_window_id_for_pid(finalPid);
                if (mainWid != 0 && [visibleWids containsObject:@(mainWid)]) {
                    preferredWid = mainWid;
                } else {
                    preferredWid = (CGWindowID)[visibleWids.firstObject unsignedIntValue];
                }
            }
        }

        NSMutableDictionary *out = [NSMutableDictionary dictionaryWithDictionary:@{
            @"appName": finalName,
            @"launched": !wasRunning ? @YES : @NO,
            @"activated": actual ? @YES : @NO,
            @"visibleWindowIds": visibleWids,
        }];
        if (preferredWid != 0) {
            out[@"preferredWindowId"] = @((uint32_t)preferredWid);
        }
        if (finalBundle.length > 0) {
            out[@"bundleId"] = finalBundle;
        }
        if (finalApp && finalApp.processIdentifier > 0) {
            out[@"pid"] = @((uint32_t)finalApp.processIdentifier);
        } else if (resolvedPidNum) {
            out[@"pid"] = resolvedPidNum;
        }
        return serialize_json(out, json_out, err_out);
    }
}

// ============================================================================
// Pre-click Top-Window Hit-Test
// ============================================================================

// Never capture the worker's TLS, cancellation token or out pointers. A queued
// query expires without touching AX; a late result lives only in the block's
// retained storage. No dispatch_sync, state mutex or delivery lock here.
static BOOL bounded_main_hit(BOOL (^query)(void)) {
    if (NSThread.isMainThread) return query();
    const int64_t budget = 250 * NSEC_PER_MSEC;
    uint64_t deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + budget;
    dispatch_semaphore_t ready = dispatch_semaphore_create(0);
    __block BOOL matched = NO;
    dispatch_async(dispatch_get_main_queue(), ^{
        @autoreleasepool {
            if (clock_gettime_nsec_np(CLOCK_UPTIME_RAW) < deadline) matched = query();
            dispatch_semaphore_signal(ready);
        }
    });
    return !dispatch_semaphore_wait(ready,dispatch_time(DISPATCH_TIME_NOW,budget)) &&
        clock_gettime_nsec_np(CLOCK_UPTIME_RAW) < deadline && matched;
}

static BOOL exact_ax_window(AXUIElementRef hit, pid_t pid, CGWindowID window) {
    CGWindowID wid = 0;
    const CypherSpiTable *spi = cypher_spi();
    return window && direct_ax_owner(hit,pid) && spi->AXUIElementGetWindow &&
        !spi->AXUIElementGetWindow(hit,&wid) && wid == window;
}

static BOOL embedded_in_window(AXUIElementRef elem, pid_t pid, CGWindowID wid, NSSet *blocked);

static id resolved_ax_hit(CGPoint point, pid_t pid, CGWindowID window, NSSet *blocked) {
    if (pid <= 0 || !window || pid == getpid() || !AXIsProcessTrusted()) return nil;
    __block id resolved = nil;
    BOOL ready = bounded_main_hit(^BOOL {
        AXUIElementRef system = AXUIElementCreateSystemWide();
        if (!system) return NO;
        AXUIElementSetMessagingTimeout(system,0.15f);
        AXUIElementRef hit = NULL;
        AXError status = AXUIElementCopyElementAtPosition(system,point.x,point.y,&hit);
        CFRelease(system);
        if (!hit) return NO;
        pid_t logical = 0, actual = 0;
        const CypherSpiTable *spi = cypher_spi();
        BOOL matches = !status && !AXUIElementGetPid(hit,&logical) && logical == pid &&
            spi->AXUIElementGetActualPid && !spi->AXUIElementGetActualPid(hit,&actual) &&
            actual > 0 && actual != getpid();
        if (matches) resolved = (__bridge id)hit;
        CFRelease(hit);
        return matches;
    });
    if (!ready) return nil;
    AXUIElementRef hit = (__bridge AXUIElementRef)resolved;
    AXUIElementSetMessagingTimeout(hit,0.15f);
    return (exact_ax_window(hit,pid,window) || embedded_in_window(hit,pid,window,blocked)) ? resolved : nil;
}

static BOOL exact_ax_hit(CGPoint point, pid_t pid, CGWindowID window, NSSet *blocked) {
    return resolved_ax_hit(point,pid,window,blocked) != nil;
}

// Mirrors `policy.rs::is_transparent_system_overlay` so hit-test stops at the first
// real application window (including layer 3..=10 attached sheets/dialogs/popovers)
// rather than walking past it to layer 0.
static BOOL is_transparent_system_overlay_dict(NSDictionary *winJson) {
    if (!winJson) return NO;
    int layer = [winJson[@"layer"] intValue];
    if (layer <= 0) return NO;
    NSString *bundleId = winJson[@"bundleId"];
    if ([bundleId isKindOfClass:[NSString class]]) {
        NSString *trimmed = [bundleId stringByTrimmingCharactersInSet:
            [NSCharacterSet whitespaceAndNewlineCharacterSet]];
        if (trimmed.length > 0) {
            static NSArray<NSString *> *overlayBundles = nil;
            static dispatch_once_t once;
            dispatch_once(&once, ^{
                overlayBundles = @[
                    @"com.apple.notificationcenterui",
                    @"com.apple.WindowManager",
                    @"com.apple.controlcenter",
                    @"com.apple.Spotlight",
                    @"com.apple.WindowServer",
                    @"com.apple.dock",
                    @"com.apple.SystemUIServer",
                    @"com.apple.wallpaper.agent",
                ];
            });
            for (NSString *cand in overlayBundles) {
                if ([trimmed caseInsensitiveCompare:cand] == NSOrderedSame) {
                    return YES;
                }
            }
            return NO;
        }
    }
    NSString *appName = winJson[@"appName"];
    if (![appName isKindOfClass:[NSString class]]) return NO;
    NSString *trimmed = [appName stringByTrimmingCharactersInSet:
        [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    if (trimmed.length > 4 &&
        [[[trimmed substringFromIndex:trimmed.length - 4] lowercaseString] isEqualToString:@".app"]) {
        trimmed = [[trimmed substringToIndex:trimmed.length - 4] stringByTrimmingCharactersInSet:
            [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    }
    if (trimmed.length == 0) return NO;
    static NSArray<NSString *> *overlayNames = nil;
    static dispatch_once_t nameOnce;
    dispatch_once(&nameOnce, ^{
        overlayNames = @[
            @"Window Server",
            @"WindowServer",
            @"Notification Center",
            @"Notification Centre",
            @"NotificationCenter",
            @"Control Center",
            @"Control Centre",
            @"ControlCenter",
            @"WindowManager",
            @"Spotlight",
            @"Dock",
            @"SystemUIServer",
        ];
    });
    for (NSString *cand in overlayNames) {
        if ([trimmed caseInsensitiveCompare:cand] == NSOrderedSame) {
            return YES;
        }
    }
    return NO;
}

// A bundle/display-name allowlist alone could be spoofed. Require Apple
// signing on every overlay preceding `candidates.lastObject` (the underlying
// target window, which may be a third-party app window or layer 3..=10 sheet).
static BOOL apple_signed_overlays(NSArray *candidates) {
    if (candidates.count < 2) return NO;
    static SecRequirementRef requirement;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        SecRequirementCreateWithString(CFSTR("anchor apple"),kSecCSDefaultFlags,&requirement);
    });
    for (NSUInteger i = 0; i + 1 < candidates.count; i++) {
        NSDictionary *candidate = candidates[i];
        pid_t pid = [candidate[@"pid"] intValue];
        if (!requirement || pid <= 0 || pid == getpid()) return NO;
        NSDictionary *guest = @{(__bridge id)kSecGuestAttributePid:@(pid)};
        SecCodeRef code = NULL;
        if (SecCodeCopyGuestWithAttributes(NULL,(__bridge CFDictionaryRef)guest,
                                          kSecCSDefaultFlags,&code) != errSecSuccess) return NO;
        BOOL valid = SecCodeCheckValidity(code,kSecCSDefaultFlags,requirement) == errSecSuccess;
        CFRelease(code);
        if (!valid) return NO;
    }
    return YES;
}

CypherDcStatus cypher_dc_hit_test(
    double x,
    double y,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **json_out,
    char **err_out
) {
    @autoreleasepool {
        CFArrayRef rawList = CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID
        );
        if (!rawList) {
            set_error(err_out, @"CGWindowListCopyWindowInfo returned NULL");
            return CYPHER_DC_ERR_SYSTEM;
        }
        NSArray *windows = (__bridge_transfer NSArray *)rawList;
        uint32_t hudWinNum = atomic_load(&g_hud_window_number);
        uint32_t overlayWinNum = atomic_load(&g_overlay_window_number);
        CGPoint pt = CGPointMake(x, y);

        // Walk front-to-back across all layers >= 0 (including SecurityAgent sheets on
        // elevated layers) while skipping only desktop elements (layer < 0), invisible
        // windows (alpha <= 0), and our own click-through HUD & virtual cursor overlays.
        // Collect overlapping elevated-layer candidates up through the first normal
        // (`layer == 0`) window so Rust's `AccessPolicy::classify_hit_candidates` can
        // skip transparent click-through macOS system overlays using AX confirmation
        // while keeping SecurityAgent / self-PID / real banner hits fail-safe.
        NSMutableArray *candidates = [NSMutableArray array];
        for (NSDictionary *info in windows) {
            NSNumber *layerNum = info[(__bridge NSString *)kCGWindowLayer];
            int layer = layerNum ? [layerNum intValue] : 0;
            if (layer < 0) {
                continue;
            }
            NSNumber *widNum = info[(__bridge NSString *)kCGWindowNumber];
            uint32_t wid = widNum ? [widNum unsignedIntValue] : 0;
            if ((hudWinNum != 0 && wid == hudWinNum) ||
                (overlayWinNum != 0 && wid == overlayWinNum)) {
                continue;
            }
            NSNumber *alphaNum = info[(__bridge NSString *)kCGWindowAlpha];
            if (alphaNum && [alphaNum doubleValue] <= 0.001) {
                continue;
            }
            NSDictionary *boundsDict = info[(__bridge NSString *)kCGWindowBounds];
            CGRect bounds = CGRectZero;
            if (!boundsDict || !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)boundsDict, &bounds)) {
                continue;
            }
            if (bounds.size.width <= 0.0 || bounds.size.height <= 0.0) {
                continue;
            }
            if (CGRectContainsPoint(bounds, pt)) {
                NSDictionary *winJson = window_dict_from_cg_info(info);
                if (winJson) {
                    [candidates addObject:winJson];
                    BOOL isOverlay = is_transparent_system_overlay_dict(winJson);
                    if (layer == 0 || (!isOverlay && layer >= 0 && layer <= 10)) {
                        break;
                    }
                }
            }
        }

        // Only query macOS Accessibility's real hit-tester when elevated-layer system
        // overlays sit above a real application window (layer 0..=10, including attached
        // sheets/dialogs/popovers).
        pid_t axPid = 0;
        NSDictionary *under = candidates.lastObject;
        int underLayer = under ? [under[@"layer"] intValue] : -1;
        NSSet<NSString *> *blockedSet = build_blocked_set(blocked_bundle_ids, blocked_len);
        if (candidates.count > 1 && underLayer >= 0 && underLayer <= 10 &&
            !is_bundle_blocked(under[@"bundleId"], blockedSet) &&
            apple_signed_overlays(candidates) &&
            exact_ax_hit(pt, [under[@"pid"] intValue], [under[@"windowId"] unsignedIntValue], blockedSet)) {
            axPid = [under[@"pid"] intValue];
        }

        NSMutableDictionary *payload = [NSMutableDictionary dictionaryWithDictionary:@{
            @"hit": candidates.count > 0 ? @YES : @NO,
            @"candidates": candidates,
        }];
        if (candidates.count > 0) {
            payload[@"window"] = candidates[0];
        }
        if (axPid > 0) {
            payload[@"axPid"] = @((uint32_t)axPid);
        }
        return serialize_json(payload, json_out, err_out);
    }
}

// ============================================================================
// Bounded AXUIElement Tree Inspection & Actions
// ============================================================================

static NSString *copy_ax_string_attr(AXUIElementRef elem, CFStringRef attr) {
    CFTypeRef val = NULL;
    if (AXUIElementCopyAttributeValue(elem, attr, &val) != kAXErrorSuccess || !val) {
        return nil;
    }
    NSString *result = nil;
    CFTypeID tid = CFGetTypeID(val);
    if (tid == CFStringGetTypeID()) {
        result = [(__bridge NSString *)val copy];
    } else if (tid == CFNumberGetTypeID()) {
        result = [(__bridge NSNumber *)val stringValue];
    } else if (tid == CFBooleanGetTypeID()) {
        result = CFBooleanGetValue((CFBooleanRef)val) ? @"true" : @"false";
    }
    CFRelease(val);
    return result;
}

static BOOL copy_ax_bool_attr(AXUIElementRef elem, CFStringRef attr, BOOL defaultVal) {
    CFTypeRef val = NULL;
    if (AXUIElementCopyAttributeValue(elem, attr, &val) != kAXErrorSuccess || !val) {
        return defaultVal;
    }
    BOOL out = defaultVal;
    if (CFGetTypeID(val) == CFBooleanGetTypeID()) {
        out = CFBooleanGetValue((CFBooleanRef)val) ? YES : NO;
    }
    CFRelease(val);
    return out;
}

static NSDictionary *copy_ax_bounds(AXUIElementRef elem) {
    CFTypeRef posRef = NULL;
    CFTypeRef sizeRef = NULL;
    CGPoint pos = CGPointZero;
    CGSize sz = CGSizeZero;
    BOOL okPos = (AXUIElementCopyAttributeValue(elem, kAXPositionAttribute, &posRef) == kAXErrorSuccess &&
                  posRef && CFGetTypeID(posRef) == AXValueGetTypeID() &&
                  AXValueGetValue((AXValueRef)posRef, kAXValueTypeCGPoint, &pos));
    BOOL okSize = (AXUIElementCopyAttributeValue(elem, kAXSizeAttribute, &sizeRef) == kAXErrorSuccess &&
                   sizeRef && CFGetTypeID(sizeRef) == AXValueGetTypeID() &&
                   AXValueGetValue((AXValueRef)sizeRef, kAXValueTypeCGSize, &sz));
    if (posRef) CFRelease(posRef);
    if (sizeRef) CFRelease(sizeRef);

    if (!okPos || !okSize || !isfinite(pos.x) || !isfinite(pos.y) ||
        !isfinite(sz.width) || !isfinite(sz.height) || sz.width <= 0.0 || sz.height <= 0.0) {
        return nil;
    }
    return @{
        @"x": @(pos.x),
        @"y": @(pos.y),
        @"width": @(sz.width),
        @"height": @(sz.height),
    };
}

// WindowServer can still report the old rect just after the target has
// moved its NSWindow. Check the owning app's live AX geometry independently,
// then require the exact CG binding again at the post boundary.
static BOOL input_geometry_matches(pid_t pid, CGWindowID wid) {
    if (cancelled() || pid != (pid_t)op.target.pid || wid != op.target.window_id) return NO;
    AXUIElementRef root = copy_ax_window_for_cg_window(pid, wid, CGRectZero, nil);
    if (!root) {
        return window_matches(pid, wid, YES);
    }
    AXUIElementSetMessagingTimeout(root, 0.25f);
    NSDictionary *bounds = copy_ax_bounds(root);
    CFRelease(root);
    if (!bounds) {
        return window_matches(pid, wid, YES);
    }
    // SwiftUI/Catalyst/shadowed windows can report minor AX-vs-CG rendering frame deltas;
    // authoritative window displacement is enforced by CG `window_matches` (< 1.0pt).
    return fabs([bounds[@"x"] doubleValue] - op.target.origin_x) <= 4.0 &&
        fabs([bounds[@"y"] doubleValue] - op.target.origin_y) <= 4.0 &&
        fabs([bounds[@"width"] doubleValue] - op.target.width) <= 4.0 &&
        fabs([bounds[@"height"] doubleValue] - op.target.height) <= 4.0;
}

static NSArray<NSString *> *copy_ax_actions(AXUIElementRef elem) {
    CFArrayRef actionsRef = NULL;
    if (AXUIElementCopyActionNames(elem, &actionsRef) != kAXErrorSuccess || !actionsRef) {
        return @[];
    }
    NSArray *actions = (__bridge_transfer NSArray *)actionsRef;
    NSMutableArray<NSString *> *out = [NSMutableArray arrayWithCapacity:actions.count];
    for (id item in actions) {
        if ([item isKindOfClass:[NSString class]]) {
            [out addObject:item];
        }
    }
    return out;
}

typedef struct {
    AXUIElementRef root;
    NSSet<NSString *> *blocked;
} AxScope;

typedef struct {
    AxScope scope;
    uint32_t max_depth;
    uint32_t max_nodes;
    uint32_t visited;
    uint64_t next_token;
    uint64_t attachment_deadline;
    __unsafe_unretained NSMutableDictionary<NSNumber *, id> *elements;
} AxWalkCtx;

// A remote AX proxy or a self-hosted element is not the approved receiver.
static BOOL owns_element(AXUIElementRef elem, pid_t pid, BOOL requireWindow) {
    return !cancelled() && (requireWindow ? exact_ax_window(elem,pid,op.target.window_id)
                                          : direct_ax_owner(elem,pid));
}

static BOOL valid_ax_action(AXUIElementRef elem) {
    if (!cypher_spi()->AXUIElementGetActualPid || !owns_element(elem, op.target.pid, YES) ||
        !window_matches(op.target.pid, op.target.window_id, YES)) return NO;
    NSDictionary *resolved = resolve_surface(op.target.pid, op.target.window_id);
    // Non-blocking popovers stay in `resolved[@"occlusions"]` for pointer coordinate
    // safety (`live_surface_point`), but must not block semantic AX actions on verified
    // controls; blocking sheets/dialogs and permission prompts still fail below.
    return surface_matches(resolved) && surface_member(resolved, elem, op.target.pid);
}

static NSArray *ax_copy_children_array(AXUIElementRef elem);

// Check the actual process image after launch. A prior check on the app
// bundle alone could race a replacement between validation and exec.
bool cypher_dc_is_google_chrome(uint32_t pid) {
    @autoreleasepool {
        if (!pid || pid > INT32_MAX || pid == (uint32_t)getpid()) return false;
        static SecRequirementRef requirement;
        static dispatch_once_t once;
        dispatch_once(&once, ^{
            SecRequirementCreateWithString(CFSTR("anchor apple generic and identifier \"com.google.Chrome\" and certificate leaf[subject.OU] = \"EQHXZ8M8AV\""),
                                           kSecCSDefaultFlags, &requirement);
        });
        SecCodeRef code = NULL;
        NSDictionary *guest = @{(__bridge id)kSecGuestAttributePid:@(pid)};
        if (!requirement || SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)guest,
            kSecCSDefaultFlags, &code) != errSecSuccess) return false;
        bool valid = SecCodeCheckValidity(code, kSecCSDefaultFlags, requirement) == errSecSuccess;
        CFRelease(code);
        return valid;
    }
}

// A process name, a parent PID or even a logical AX PID is NOT an embedding
// credential. Require an OS-signed rendering service, then prove its live AX
// edges to this exact window. Never use its PID as an event destination.
static BOOL trusted_renderer(pid_t pid, NSSet *blocked) {
    if (pid <= 0 || pid == getpid() || is_bundle_blocked(bundle_id_for_pid(pid), blocked)) return NO;
    static SecRequirementRef requirement;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        SecRequirementCreateWithString(CFSTR("anchor apple and entitlement[\"com.apple.private.webkit.use-xpc-endpoint\"] exists"),
                                       kSecCSDefaultFlags, &requirement);
    });
    SecCodeRef code = NULL;
    NSDictionary *guest = @{(__bridge id)kSecGuestAttributePid:@(pid)};
    if (!requirement || SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)guest,
        kSecCSDefaultFlags, &code) != errSecSuccess) return NO;
    CFDictionaryRef info = NULL;
    BOOL valid = SecCodeCheckValidity(code, kSecCSDefaultFlags, requirement) == errSecSuccess &&
        SecCodeCopySigningInformation(code, kSecCSSigningInformation, &info) == errSecSuccess;
    if (valid) {
        NSString *identifier = ((__bridge NSDictionary *)info)[(__bridge id)kSecCodeInfoIdentifier];
        valid = identifier.length && !is_bundle_blocked(identifier, blocked);
    }
    if (info) CFRelease(info);
    CFRelease(code);
    return valid;
}

static BOOL ax_link(AXUIElementRef elem, CFStringRef attribute, AXUIElementRef expected) {
    CFTypeRef value = NULL;
    BOOL matches = expected && AXUIElementCopyAttributeValue(elem, attribute, &value) == kAXErrorSuccess &&
        value && CFGetTypeID(value) == AXUIElementGetTypeID() && CFEqual(value, expected);
    if (value) CFRelease(value);
    return matches;
}

// A hit or focused element obtained independently of a tree traversal needs
// the reverse proof: walk live parent edges back to a real host element. Do
// not trust AXWindow alone. This is also the final check after a focus scan.
static CGRect ax_rect(NSDictionary *r) {
    return CGRectMake([r[@"x"] doubleValue],[r[@"y"] doubleValue],
                      [r[@"width"] doubleValue],[r[@"height"] doubleValue]);
}

static BOOL embedded_chain(AXUIElementRef elem, pid_t pid, CGWindowID wid, NSSet *blocked,
                           const CGRect *button, pid_t exclude) {
    const CypherSpiTable *spi = cypher_spi();
    pid_t logical = 0, renderer = 0;
    if (!elem || pid <= 0 || pid == getpid() || !spi->AXUIElementGetActualPid ||
        AXUIElementGetPid(elem,&logical) || logical != pid ||
        spi->AXUIElementGetActualPid(elem,&renderer) || renderer == pid || renderer == exclude ||
        !trusted_renderer(renderer,blocked)) return NO;
    uint64_t deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + 250000000ULL;
    CFTypeRef value = NULL;
    if (AXUIElementCopyAttributeValue(elem,kAXWindowAttribute,&value)) return NO;
    __attribute__((objc_precise_lifetime)) id window = CFBridgingRelease(value);
    AXUIElementRef root = (__bridge AXUIElementRef)window;
    if (!exact_ax_window(root,pid,wid)) return NO;
    id current = (__bridge id)elem;
    BOOL webArea = NO;
    for (unsigned depth = 0; depth < 24 && clock_gettime_nsec_np(CLOCK_UPTIME_RAW) < deadline; depth++) {
        AXUIElementRef child = (__bridge AXUIElementRef)current;
        if (!ax_link(child,kAXWindowAttribute,root)) return NO;
        CFTypeRef parentValue = NULL;
        if (AXUIElementCopyAttributeValue(child,kAXParentAttribute,&parentValue)) return NO;
        id next = CFBridgingRelease(parentValue);
        AXUIElementRef parent = (__bridge AXUIElementRef)next;
        pid_t actual = 0;
        if (!parent || CFGetTypeID(parent) != AXUIElementGetTypeID() ||
            AXUIElementGetPid(parent,&logical) || logical != pid ||
            spi->AXUIElementGetActualPid(parent,&actual) || (actual != pid && actual != renderer)) return NO;
        AXUIElementSetMessagingTimeout(parent,0.10f);
        if (actual == pid && !exact_ax_window(parent,pid,wid)) return NO;
        if (![ax_copy_children_array(parent) containsObject:current]) return NO;
        if (button && actual != pid && [copy_ax_string_attr(parent,kAXRoleAttribute) isEqual:@"AXWebArea"])
            webArea = YES;
        if (actual == pid) {
            if (button && (!webArea || !CGRectContainsRect(ax_rect(copy_ax_bounds(parent)),*button)))
                return NO;
            return clock_gettime_nsec_np(CLOCK_UPTIME_RAW) < deadline;
        }
        current = next;
    }
    return NO;
}

static BOOL embedded_in_window(AXUIElementRef elem, pid_t pid, CGWindowID wid, NSSet *blocked) {
    return embedded_chain(elem,pid,wid,blocked,NULL,0);
}

// Called only for a child enumerated by its verified parent. Crossing into
// another renderer mid-subtree or bouncing back through a proxy is forbidden.
static pid_t element_host(AxScope scope, AXUIElementRef elem, AXUIElementRef parent, pid_t parentHost) {
    pid_t pid = op.target.pid, logical = 0, actual = 0;
    const CypherSpiTable *spi = cypher_spi();
    if (cancelled() || pid <= 0 || pid == getpid() || !elem ||
        CFGetTypeID(elem) != AXUIElementGetTypeID() ||
        AXUIElementGetPid(elem,&logical) || logical != pid || !spi->AXUIElementGetActualPid ||
        spi->AXUIElementGetActualPid(elem,&actual) || actual <= 0 || actual == getpid()) return 0;
    if (!parent) return elem == scope.root && owns_element(elem,pid,YES) ? pid : 0;
    if (actual == pid) return parentHost == pid && owns_element(elem,pid,YES) ? pid : 0;
    if (parentHost == pid) {
        if (!trusted_renderer(actual,scope.blocked) || !owns_element(parent,pid,YES) ||
            ![ax_copy_children_array(parent) containsObject:(__bridge id)elem]) return 0;
    } else if (actual != parentHost) return 0;
    return ax_link(elem,kAXWindowAttribute,scope.root) && ax_link(elem,kAXParentAttribute,parent)
        ? actual : 0;
}

static BOOL secure_role(NSString *role, NSString *subrole) {
    return [role isEqual:@"AXSecureTextField"] || [subrole isEqual:@"AXSecureTextField"];
}

static BOOL text_role(NSString *role) {
    return [role isEqual:@"AXTextField"] || [role isEqual:@"AXTextArea"] ||
        [role isEqual:@"AXSearchField"] || [role isEqual:@"AXComboBox"];
}

// Missing subroles are normal for AppKit text views. An IPC failure while
// checking a subrole, on the other hand, must not be interpreted as "plain".
static BOOL unprotected_control(AXUIElementRef elem, NSString *role) {
    if (!role.length || [role isEqual:@"AXUnknown"] || [role isEqual:@"AXSecureTextField"]) return NO;
    CFTypeRef value = NULL;
    AXError err = AXUIElementCopyAttributeValue(elem,kAXSubroleAttribute,&value);
    id subrole = CFBridgingRelease(value);
    return err == kAXErrorAttributeUnsupported || err == kAXErrorNoValue ||
        (!err && [subrole isKindOfClass:NSString.class] && !secure_role(role,subrole));
}

// A host group may advertise children but return NoValue until a remote
// accessibility tree attaches, even after the page load event. Reconcile
// only that missing edge, never repeat the snapshot or issue any input.
// One budget shared by the entire walk, not one delay per empty group.
static CFTypeRef copy_inspection_children(AXUIElementRef elem, pid_t host, NSString *role,
                                          AxWalkCtx *ctx) CF_RETURNS_RETAINED {
    CFTypeRef children = NULL;
    AXError err = AXUIElementCopyAttributeValue(elem,kAXChildrenAttribute,&children);
    if (!err) {
        if (!ctx->attachment_deadline || ![role isEqual:@"AXGroup"] || !children ||
            CFGetTypeID(children) != CFArrayGetTypeID() || CFArrayGetCount(children)) return children;
        err = kAXErrorNoValue;
    }
    if (children) CFRelease(children);
    if (err != kAXErrorNoValue || host != (pid_t)op.target.pid || ![role isEqual:@"AXGroup"] ||
        NSThread.isMainThread || cancelled()) return NULL;
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    if (ctx->attachment_deadline && now >= ctx->attachment_deadline) return NULL;
    CFArrayRef names = NULL;
    if (AXUIElementCopyAttributeNames(elem,&names) || !names) return NULL;
    NSArray *attrs = CFBridgingRelease(names);
    if (![attrs containsObject:(__bridge NSString *)kAXChildrenAttribute] ||
        ![attrs containsObject:@"AXChildrenInNavigationOrder"]) return NULL;
    if (!ctx->attachment_deadline) ctx->attachment_deadline = now + 200000000ULL;
    AXUIElementSetMessagingTimeout(elem,0.10f);
    while (!cancelled() && clock_gettime_nsec_np(CLOCK_UPTIME_RAW) < ctx->attachment_deadline) {
        CFIndex count = 0;
        err = AXUIElementGetAttributeValueCount(elem,kAXChildrenAttribute,&count);
        if (err && err != kAXErrorNoValue) break;
        if (!err && count > 0) {
            if (!owns_element(elem,host,YES) || !window_matches(host,op.target.window_id,NO)) break;
            // The caller must still check every child's complete identity chain.
            children = NULL;
            if (!AXUIElementCopyAttributeValue(elem,kAXChildrenAttribute,&children)) return children;
            if (children) CFRelease(children);
            break;
        }
        usleep(3000);
    }
    return NULL;
}

// A nonempty first group can be only the host wrapper. Follow the verified
// group/scroll-area chain to its document, not arbitrary page controls.
// Reconcile only missing edges and an explicitly loading document within the
// original shared budget. Never repeat the user's launch, action or snapshot.
static void await_document_edge(AxWalkCtx *ctx, AXUIElementRef elem, pid_t host, unsigned depth) {
    if (depth > 5 || cancelled() || ++ctx->visited > 48 ||
        clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= ctx->attachment_deadline) return;
    AXUIElementSetMessagingTimeout(elem,0.10f);
    NSString *role = copy_ax_string_attr(elem,kAXRoleAttribute);
    if ([role isEqual:@"AXWebArea"]) {
        while (!cancelled() && clock_gettime_nsec_np(CLOCK_UPTIME_RAW) < ctx->attachment_deadline) {
            id loaded = surface_attr(elem,CFSTR("AXLoaded"));
            if (![loaded isEqual:@NO]) break;
            if (!window_matches(op.target.pid,op.target.window_id,YES) ||
                !embedded_in_window(elem,op.target.pid,op.target.window_id,ctx->scope.blocked)) break;
            usleep(3000);
        }
        return;
    }
    if (![role isEqual:@"AXGroup"] && ![role isEqual:@"AXScrollArea"]) return;
    NSArray *children = CFBridgingRelease(copy_inspection_children(elem,host,role,ctx));
    if (![children isKindOfClass:NSArray.class] || children.count > 48) return;
    for (id child in children) {
        if (cancelled() || clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= ctx->attachment_deadline) return;
        pid_t actual = element_host(ctx->scope,as_ax(child),elem,host);
        if (actual) await_document_edge(ctx,as_ax(child),actual,depth+1);
    }
}

void cypher_dc_await_window_content(uint64_t budget_ms, const char *const *deny, size_t count) {
    @autoreleasepool {
        pid_t pid = op.target.pid;
        if (!budget_ms || NSThread.isMainThread || !window_matches(pid,op.target.window_id,YES)) return;
        AxWalkCtx ctx = {.attachment_deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) +
            MIN(budget_ms,600) * 1000000ULL};
        AXUIElementRef window = copy_ax_window_for_cg_window(pid,op.target.window_id,CGRectZero,nil);
        if (!window) return;
        ctx.scope = (AxScope){window,build_blocked_set(deny,count)};
        NSArray *children = ax_copy_children_array(window);
        for (id child in children) {
            if (cancelled() || clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= ctx.attachment_deadline) break;
            AXUIElementRef elem = (__bridge AXUIElementRef)child;
            if (!owns_element(elem,pid,YES)) continue;
            await_document_edge(&ctx,elem,pid,0);
        }
        CFRelease(window);
    }
}

static NSDictionary *walk_ax_element(AXUIElementRef elem, AXUIElementRef parent,
                                     pid_t parentHost, uint32_t depth, AxWalkCtx *ctx) {
    if (cancelled()) {
        return nil;
    }
    pid_t host = element_host(ctx->scope,elem,parent,parentHost);
    if (!host || ctx->visited >= ctx->max_nodes) {
        return nil;
    }
    ctx->visited += 1;
    NSString *role = copy_ax_string_attr(elem, kAXRoleAttribute) ?: @"AXUnknown";
    NSString *subrole = copy_ax_string_attr(elem, kAXSubroleAttribute);
    BOOL secure = secure_role(role,subrole) || (text_role(role) && !unprotected_control(elem,role));
    uint64_t token = !secure && host == (pid_t)op.target.pid ? ctx->next_token++ : 0;
    if (token) ctx->elements[@(token)] = (__bridge id)elem;
    NSString *title = secure ? nil : copy_ax_string_attr(elem, kAXTitleAttribute);
    NSString *label = secure ? nil : copy_ax_string_attr(elem, kAXDescriptionAttribute);
    BOOL readable = !secure && ![role isEqual:@"AXUnknown"] &&
        (subrole.length || [role isEqual:@"AXStaticText"]);
    NSString *value = readable ? copy_ax_string_attr(elem, kAXValueAttribute) : nil;
    BOOL enabled = copy_ax_bool_attr(elem, kAXEnabledAttribute, YES);
    BOOL focused = copy_ax_bool_attr(elem, kAXFocusedAttribute, NO);
    NSDictionary *bounds = copy_ax_bounds(elem);
    NSArray<NSString *> *actions = token ? copy_ax_actions(elem) : @[];
    // Not a general renderer handle. Only a named, enabled button may
    // advertise a candidate for an explicit, one-shot semantic press.
    // Never use a coordinate as a substitute for this AX element identity.
    BOOL pressOnly = !secure && host != (pid_t)op.target.pid && [role isEqual:@"AXButton"] &&
        (title.length || label.length) && bounds && copy_ax_bool_attr(elem,kAXEnabledAttribute,NO) &&
        CGRectContainsRect(CGRectMake(op.target.origin_x,op.target.origin_y,op.target.width,op.target.height),
                           ax_rect(bounds)) && [copy_ax_actions(elem) containsObject:@"AXPress"];
    if (pressOnly) {
        token = ctx->next_token++;
        ctx->elements[@(token)] = @{@"button":(__bridge id)elem, @"renderer":@(host), @"bounds":bounds,
            @"title":title ?: @"", @"label":label ?: @"", @"window":(__bridge id)ctx->scope.root};
        actions = @[@"AXPress"];
    }

    NSMutableArray *children = [NSMutableArray array];
    if (!secure && depth < ctx->max_depth && ctx->visited < ctx->max_nodes) {
        CFTypeRef childrenRef = copy_inspection_children(elem,host,role,ctx);
        if (childrenRef && CFGetTypeID(childrenRef) == CFArrayGetTypeID()) {
            CFArrayRef arr = (CFArrayRef)childrenRef;
            CFIndex count = CFArrayGetCount(arr);
            for (CFIndex i = 0; i < count && ctx->visited < ctx->max_nodes; i++) {
                AXUIElementRef child = (AXUIElementRef)CFArrayGetValueAtIndex(arr, i);
                if (child && CFGetTypeID(child) == AXUIElementGetTypeID()) {
                    NSDictionary *childNode = walk_ax_element(child, elem, host, depth + 1, ctx);
                    if (childNode) {
                        [children addObject:childNode];
                    }
                }
            }
        }
        if (childrenRef) {
            CFRelease(childrenRef);
        }
    }

    NSMutableDictionary *node = [NSMutableDictionary dictionaryWithDictionary:@{
        @"role": role,
        @"enabled": enabled ? @YES : @NO,
        @"focused": focused ? @YES : @NO,
        @"actions": actions,
        @"nativeToken": @(token),
        @"children": children,
    }];
    if (pressOnly) node[@"pressOnly"] = @YES;
    if (subrole.length > 0) node[@"subrole"] = subrole;
    if (title.length > 0) node[@"title"] = title;
    if (label.length > 0) node[@"label"] = label;
    if (value.length > 0) node[@"value"] = value;
    if (bounds) node[@"bounds"] = bounds;
    return node;
}

static NSString *cf_value_to_string(CFTypeRef val) {
    if (!val) {
        return nil;
    }
    CFTypeID tid = CFGetTypeID(val);
    if (tid == CFStringGetTypeID()) {
        return [(__bridge NSString *)val copy];
    } else if (tid == CFNumberGetTypeID()) {
        return [(__bridge NSNumber *)val stringValue];
    } else if (tid == CFBooleanGetTypeID()) {
        return CFBooleanGetValue((CFBooleanRef)val) ? @"true" : @"false";
    }
    return nil;
}

static CFTypeRef bulk_attr_value(CFDictionaryRef snap, CFStringRef attrKey, CFStringRef valueKey) {
    if (!snap || !attrKey || !valueKey) {
        return NULL;
    }
    CFTypeRef wrapper = CFDictionaryGetValue(snap, attrKey);
    if (!wrapper || CFGetTypeID(wrapper) != CFDictionaryGetTypeID()) {
        return NULL;
    }
    return CFDictionaryGetValue((CFDictionaryRef)wrapper, valueKey);
}

static BOOL bulk_snapshot_is_incomplete(CFDictionaryRef snap, CFStringRef incompleteKey) {
    if (!snap) {
        return YES;
    }
    if (!incompleteKey) return YES;
    CFTypeRef flag = CFDictionaryGetValue(snap, incompleteKey);
    return flag && (CFGetTypeID(flag) != CFBooleanGetTypeID() || CFBooleanGetValue(flag));
}

// Reject truncated arrays and malformed result wrappers before interpreting a partial tree.
static BOOL valid_bulk_array(CFDictionaryRef snap, CFStringRef key, const CypherSpiTable *spi,
                             uint32_t limit) {
    CFTypeRef wrapper = CFDictionaryGetValue(snap, key);
    if (!wrapper) return !CFEqual(key, kAXChildrenAttribute);
    if (CFGetTypeID(wrapper) != CFDictionaryGetTypeID() ||
        bulk_snapshot_is_incomplete(wrapper, spi->kIncompleteResultKey)) return NO;
    CFTypeRef value = CFDictionaryGetValue(wrapper, spi->kResultValueKey);
    CFTypeRef count = CFDictionaryGetValue(wrapper, spi->kResultCountKey);
    if (!value) return !count;
    if (CFGetTypeID(value) != CFArrayGetTypeID() || CFArrayGetCount(value) > limit) return NO;
    CFTypeID expected = CFEqual(key, kAXChildrenAttribute) ? AXUIElementGetTypeID() : CFStringGetTypeID();
    for (CFIndex i = 0; i < CFArrayGetCount(value); i++) {
        if (CFGetTypeID(CFArrayGetValueAtIndex(value, i)) != expected) return NO;
    }
    CFIndex n = 0;
    return !count || (CFGetTypeID(count) == CFNumberGetTypeID() &&
        CFNumberGetValue(count, kCFNumberCFIndexType, &n) && n == CFArrayGetCount(value));
}

static NSDictionary *walk_bulk_ax_hierarchy(
    CFDictionaryRef hierarchy,
    AXUIElementRef elem,
    AXUIElementRef parent,
    uint32_t depth,
    AxWalkCtx *ctx,
    CFMutableSetRef seenElements,
    const CypherSpiTable *spi
) {
    if (!hierarchy || cancelled() || ctx->visited >= ctx->max_nodes) {
        return nil;
    }
    // Bulk snapshots aren't a proof of embedding. Re-read across the boundary.
    if (!owns_element(elem, op.target.pid, YES))
        return walk_ax_element(elem,parent,op.target.pid,depth,ctx);
    if (seenElements) {
        if (CFSetContainsValue(seenElements, elem)) {
            return nil;
        }
        CFSetAddValue(seenElements, elem);
    }

    CFTypeRef snapRef = CFDictionaryGetValue(hierarchy, elem);
    if (!snapRef || CFGetTypeID(snapRef) != CFDictionaryGetTypeID() ||
        bulk_snapshot_is_incomplete((CFDictionaryRef)snapRef, spi->kIncompleteResultKey)) {
        if (depth == 0) {
            return nil;
        }
        return walk_ax_element(elem,parent,op.target.pid,depth,ctx);
    }
    CFDictionaryRef snap = (CFDictionaryRef)snapRef;
    CFStringRef valKey = spi->kResultValueKey;
    CFTypeRef roleValue = bulk_attr_value(snap, kAXRoleAttribute, valKey);
    CFTypeRef subroleValue = bulk_attr_value(snap, kAXSubroleAttribute, valKey);
    if (!roleValue || CFGetTypeID(roleValue) != CFStringGetTypeID() || !CFStringGetLength(roleValue) ||
        (subroleValue && CFGetTypeID(subroleValue) != CFStringGetTypeID()) ||
        (depth < ctx->max_depth && !valid_bulk_array(snap, kAXChildrenAttribute, spi, ctx->max_nodes)) ||
        !valid_bulk_array(snap, CFSTR("AXActions"), spi, 128))
        return walk_ax_element(elem,parent,op.target.pid,depth,ctx);

    NSString *role = cf_value_to_string(bulk_attr_value(snap, kAXRoleAttribute, valKey)) ?: @"AXUnknown";
    NSString *subrole = cf_value_to_string(bulk_attr_value(snap, kAXSubroleAttribute, valKey));
    CFTypeRef groupChildren = bulk_attr_value(snap,kAXChildrenAttribute,valKey);
    if (secure_role(role,subrole) || (text_role(role) && !subrole.length) ||
        ([role isEqual:@"AXGroup"] && depth < ctx->max_depth &&
         (!groupChildren || CFGetTypeID(groupChildren) != CFArrayGetTypeID() ||
          !CFArrayGetCount(groupChildren)))) {
        return walk_ax_element(elem,parent,op.target.pid,depth,ctx);
    }
    ctx->visited += 1;
    uint64_t token = ctx->next_token++;
    ctx->elements[@(token)] = (__bridge id)elem;
    NSString *title = cf_value_to_string(bulk_attr_value(snap, kAXTitleAttribute, valKey));
    NSString *label = cf_value_to_string(bulk_attr_value(snap, kAXDescriptionAttribute, valKey));
    BOOL isSecure = (!subrole.length || [role isEqualToString:@"AXUnknown"] || [role isEqualToString:@"AXSecureTextField"] ||
                     [subrole isEqualToString:@"AXSecureTextField"]);
    NSString *value = isSecure ? nil : cf_value_to_string(bulk_attr_value(snap, kAXValueAttribute, valKey));

    BOOL enabled = YES;
    CFTypeRef enabledVal = bulk_attr_value(snap, kAXEnabledAttribute, valKey);
    if (enabledVal && CFGetTypeID(enabledVal) == CFBooleanGetTypeID()) {
        enabled = CFBooleanGetValue((CFBooleanRef)enabledVal) ? YES : NO;
    }
    BOOL focused = NO;
    CFTypeRef focusedVal = bulk_attr_value(snap, kAXFocusedAttribute, valKey);
    if (focusedVal && CFGetTypeID(focusedVal) == CFBooleanGetTypeID()) {
        focused = CFBooleanGetValue((CFBooleanRef)focusedVal) ? YES : NO;
    }

    NSDictionary *bounds = nil;
    CFTypeRef posVal = bulk_attr_value(snap, kAXPositionAttribute, valKey);
    CFTypeRef sizeVal = bulk_attr_value(snap, kAXSizeAttribute, valKey);
    CGPoint pos = CGPointZero;
    CGSize sz = CGSizeZero;
    BOOL okPos = (posVal && CFGetTypeID(posVal) == AXValueGetTypeID() &&
                  AXValueGetValue((AXValueRef)posVal, kAXValueTypeCGPoint, &pos));
    BOOL okSize = (sizeVal && CFGetTypeID(sizeVal) == AXValueGetTypeID() &&
                   AXValueGetValue((AXValueRef)sizeVal, kAXValueTypeCGSize, &sz));
    if (okPos && okSize && isfinite(pos.x) && isfinite(pos.y) &&
        isfinite(sz.width) && isfinite(sz.height) && sz.width > 0.0 && sz.height > 0.0) {
        bounds = @{
            @"x": @(pos.x),
            @"y": @(pos.y),
            @"width": @(sz.width),
            @"height": @(sz.height),
        };
    }

    NSMutableArray<NSString *> *actions = [NSMutableArray array];
    CFTypeRef actionsVal = bulk_attr_value(snap, CFSTR("AXActions"), valKey);
    if (actionsVal && CFGetTypeID(actionsVal) == CFArrayGetTypeID()) {
        CFArrayRef actArr = (CFArrayRef)actionsVal;
        CFIndex actCount = CFArrayGetCount(actArr);
        for (CFIndex i = 0; i < actCount; i++) {
            CFTypeRef item = CFArrayGetValueAtIndex(actArr, i);
            if (item && CFGetTypeID(item) == CFStringGetTypeID()) {
                [actions addObject:[(__bridge NSString *)item copy]];
            }
        }
    }

    NSMutableArray *children = [NSMutableArray array];
    if (depth < ctx->max_depth && ctx->visited < ctx->max_nodes) {
        CFTypeRef childrenVal = bulk_attr_value(snap, kAXChildrenAttribute, valKey);
        if (childrenVal && CFGetTypeID(childrenVal) == CFArrayGetTypeID()) {
            CFArrayRef arr = (CFArrayRef)childrenVal;
            CFIndex count = CFArrayGetCount(arr);
            for (CFIndex i = 0; i < count && ctx->visited < ctx->max_nodes; i++) {
                AXUIElementRef child = (AXUIElementRef)CFArrayGetValueAtIndex(arr, i);
                if (child && CFGetTypeID(child) == AXUIElementGetTypeID()) {
                    NSDictionary *childNode = walk_bulk_ax_hierarchy(
                        hierarchy, child, elem, depth + 1, ctx, seenElements, spi
                    );
                    if (childNode) {
                        [children addObject:childNode];
                    }
                }
            }
        }
    }

    NSMutableDictionary *node = [NSMutableDictionary dictionaryWithDictionary:@{
        @"role": role,
        @"enabled": enabled ? @YES : @NO,
        @"focused": focused ? @YES : @NO,
        @"actions": actions,
        @"nativeToken": @(token),
        @"children": children,
    }];
    if (subrole.length > 0) node[@"subrole"] = subrole;
    if (title.length > 0) node[@"title"] = title;
    if (label.length > 0) node[@"label"] = label;
    if (value.length > 0) node[@"value"] = value;
    if (bounds) node[@"bounds"] = bounds;
    return node;
}

static NSDictionary *try_bulk_inspect_ax_window(
    AXUIElementRef axWin,
    NSSet *blocked,
    uint32_t max_depth,
    uint32_t raw_limit,
    NSMutableDictionary<NSNumber *, id> *elements
) {
    const CypherSpiTable *spi = cypher_spi();
    if (!axWin || !spi->AXUIElementCopyHierarchy || !spi->kArrayAttributesKey ||
        !spi->kResultCountKey || !spi->kMaxArrayCountKey || !spi->kResultValueKey || !spi->kIncompleteResultKey) {
        return nil;
    }

    AXUIElementSetMessagingTimeout(axWin, 1.0f);

    NSArray<NSString *> *attributes = @[
        (__bridge NSString *)kAXRoleAttribute,
        (__bridge NSString *)kAXSubroleAttribute,
        (__bridge NSString *)kAXTitleAttribute,
        (__bridge NSString *)kAXDescriptionAttribute,
        (__bridge NSString *)kAXValueAttribute,
        (__bridge NSString *)kAXIdentifierAttribute,
        (__bridge NSString *)kAXEnabledAttribute,
        (__bridge NSString *)kAXFocusedAttribute,
        (__bridge NSString *)kAXPositionAttribute,
        (__bridge NSString *)kAXSizeAttribute,
        (__bridge NSString *)kAXChildrenAttribute,
        @"AXActions",
    ];

    NSMutableDictionary *options = [NSMutableDictionary dictionary];
    options[(__bridge NSString *)spi->kArrayAttributesKey] = @[
        (__bridge NSString *)kAXChildrenAttribute,
    ];
    if (spi->kTruncateStringsKey) {
        options[(__bridge NSString *)spi->kTruncateStringsKey] = @YES;
    }
    if (spi->kMaxArrayCountKey) {
        options[(__bridge NSString *)spi->kMaxArrayCountKey] = @((int)raw_limit);
    }
    options[@"AXCHMD"] = @((int)max_depth);

    CFTypeRef rawHierarchy = NULL;
    AXError err = spi->AXUIElementCopyHierarchy(
        axWin,
        (__bridge CFArrayRef)attributes,
        (__bridge CFDictionaryRef)options,
        &rawHierarchy
    );
    if (err != kAXErrorSuccess || !rawHierarchy) {
        if (rawHierarchy) CFRelease(rawHierarchy);
        return nil;
    }
    if (CFGetTypeID(rawHierarchy) != CFDictionaryGetTypeID()) {
        CFRelease(rawHierarchy);
        return nil;
    }

    CFDictionaryRef hierarchyDict = (CFDictionaryRef)rawHierarchy;
    if (bulk_snapshot_is_incomplete(hierarchyDict, spi->kIncompleteResultKey) ||
        CFDictionaryGetCount(hierarchyDict) > raw_limit) {
        CFRelease(rawHierarchy);
        return nil;
    }
    CFMutableSetRef seen = CFSetCreateMutable(kCFAllocatorDefault, 0, &kCFTypeSetCallBacks);
    AxWalkCtx ctx = {
        .scope = {axWin,blocked},
        .max_depth = max_depth,
        .max_nodes = raw_limit,
        .visited = 0,
        .next_token = 1,
        .elements = elements,
    };
    NSDictionary *rootNode = walk_bulk_ax_hierarchy(hierarchyDict, axWin, NULL, 0, &ctx, seen, spi);
    if (seen) {
        CFRelease(seen);
    }
    CFRelease(rawHierarchy);
    return rootNode;
}

CypherDcStatus cypher_dc_inspect_ui(
    uint32_t window_id,
    uint64_t generation,
    uint32_t max_depth,
    uint32_t max_nodes,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **json_out,
    char **err_out
) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }

        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        CFArrayRef rawList = CGWindowListCopyWindowInfo(
            kCGWindowListOptionIncludingWindow, window_id
        );
        if (!rawList) {
            set_error(err_out, @"CGWindowListCopyWindowInfo returned NULL");
            return CYPHER_DC_ERR_SYSTEM;
        }
        NSArray *windows = (__bridge_transfer NSArray *)rawList;

        NSDictionary *found = nil;
        for (NSDictionary *info in windows) {
            NSNumber *widNum = info[(__bridge NSString *)kCGWindowNumber];
            if (widNum && [widNum unsignedIntValue] == window_id) {
                found = info;
                break;
            }
        }
        if (!found) {
            set_error(err_out, [NSString stringWithFormat:@"window %u not found", window_id]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }

        pid_t pid = (pid_t)[found[(__bridge NSString *)kCGWindowOwnerPID] intValue];
        if (pid <= 0 || (uint32_t)pid == exclude_pid) {
            set_error(err_out, [NSString stringWithFormat:@"%u", (uint32_t)pid]);
            return CYPHER_DC_ERR_SELF_BLOCKED;
        }
        NSString *bundleId = bundle_id_for_pid(pid);
        if (is_bundle_blocked(bundleId, blocked)) {
            set_error(err_out, bundleId ?: @"");
            return CYPHER_DC_ERR_APP_BLOCKED;
        }

        if (!window_matches(pid, window_id, NO)) {
            set_error(err_out, [NSString stringWithFormat:@"window %u changed or no longer matches approved target", window_id]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }

        CGRect bounds = CGRectZero;
        NSDictionary *boundsDict = found[(__bridge NSString *)kCGWindowBounds];
        if (boundsDict) {
            CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)boundsDict, &bounds);
        }
        NSString *title = found[(__bridge NSString *)kCGWindowName];
        NSString *appName = found[(__bridge NSString *)kCGWindowOwnerName] ?: app_name_for_pid(pid) ?: @"";

        AXUIElementRef axWin = copy_ax_window_for_cg_window(pid, (CGWindowID)window_id, bounds, title);
        if (!axWin) {
            set_error(err_out, [NSString stringWithFormat:@"could not resolve AXUIElement for window %u", window_id]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }

        // Allow raw walk to inspect slightly more nodes than the pruned cap so collapsing
        // anonymous layout wrappers still surfaces deep controls, while keeping a hard cap.
        uint32_t rawLimit = max_nodes <= 1000 ? (max_nodes * 2) : 2000;
        if (rawLimit < 64) rawLimit = 64;
        if (rawLimit > 2000) rawLimit = 2000;

        NSMutableDictionary<NSNumber *, id> *elements = [NSMutableDictionary dictionaryWithCapacity:256];
        NSDictionary *rootNode = try_bulk_inspect_ax_window(axWin, blocked, max_depth, rawLimit, elements);
        if (!rootNode) {
            [elements removeAllObjects];
            AxWalkCtx ctx = {
                .scope = {axWin,blocked},
                .max_depth = max_depth,
                .max_nodes = rawLimit,
                .visited = 0,
                .next_token = 1,
                .elements = elements,
            };
            rootNode = walk_ax_element(axWin,NULL,0,0,&ctx);
        }
        CFRelease(axWin);

        if (!rootNode) {
            set_error(err_out, @"failed to read AX hierarchy");
            return CYPHER_DC_ERR_SYSTEM;
        }

        if (cancelled()) {
            set_error(err_out, @"AX UI inspection aborted by cancellation");
            return CYPHER_DC_ERR_ABORTED;
        }
        if (!window_matches(pid, window_id, NO)) {
            set_error(err_out, [NSString stringWithFormat:@"window %u changed or closed during UI inspection", window_id]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        if (op.target.surface && !live_input_surface()) {
            set_error(err_out, @"[surface.unverified] Window surface changed during UI inspection; inspect again.");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        ax_store_reset(generation, elements);

        NSMutableDictionary *payload = [NSMutableDictionary dictionaryWithDictionary:@{
            @"pid": @((uint32_t)pid),
            @"windowId": @(window_id),
            @"appName": appName,
            @"root": rootNode,
        }];
        if (bundleId.length > 0) {
            payload[@"bundleId"] = bundleId;
        }
        return serialize_json(payload, json_out, err_out);
    }
}

static CypherDcStatus validate_bg_target_policy(pid_t pid, uint32_t exclude_pid,
                                                NSSet<NSString *> *blocked, char **err_out);

static CypherDcStatus press_embedded_button(NSDictionary *ref, uint64_t generation, uint64_t token,
    pid_t exclude, NSSet *blocked, char **err_out) {
    pid_t pid = op.target.pid, renderer = 0;
    CGWindowID wid = op.target.window_id;
    AXUIElementRef elem = (__bridge AXUIElementRef)ref[@"button"];
    CGRect rect = ax_rect(ref[@"bounds"]);
    AXUIElementSetMessagingTimeout(elem,0.20f);
    if (!window_matches(pid,wid,YES) || !cypher_spi()->AXUIElementGetActualPid ||
        cypher_spi()->AXUIElementGetActualPid(elem,&renderer) || renderer != [ref[@"renderer"] intValue] ||
        !embedded_chain(elem,pid,wid,blocked,&rect,exclude) ||
        !ax_link(elem,kAXWindowAttribute,(__bridge AXUIElementRef)ref[@"window"]) ||
        ![copy_ax_string_attr(elem,kAXRoleAttribute) isEqual:@"AXButton"] ||
        !unprotected_control(elem,@"AXButton") || !copy_ax_bool_attr(elem,kAXEnabledAttribute,NO) ||
        ![copy_ax_actions(elem) containsObject:@"AXPress"] ||
        ![(copy_ax_string_attr(elem,kAXTitleAttribute) ?: @"") isEqual:ref[@"title"]] ||
        ![(copy_ax_string_attr(elem,kAXDescriptionAttribute) ?: @"") isEqual:ref[@"label"]] ||
        ![copy_ax_bounds(elem) isEqual:ref[@"bounds"]] ||
        !input_geometry_matches(pid,wid) || !window_matches(pid,wid,YES)) {
        set_error(err_out,@"Button identity, visibility or capability changed. No press sent; inspect again.");
        return CYPHER_DC_ERR_STALE_REF;
    }
    // Consume inside the cancellation gate, before the one potentially
    // asynchronous action. An IPC timeout is not permission to try again.
    __block BOOL current = NO;
    __block AXError err = kAXErrorFailure;
    if (!deliver(^{
        os_unfair_lock_lock(&g_ax_lock);
        current = generation && generation == g_ax_generation && g_ax_elements[@(token)] == ref;
        if (current) [g_ax_elements removeObjectForKey:@(token)];
        os_unfair_lock_unlock(&g_ax_lock);
        if (current) err = AXUIElementPerformAction(elem,kAXPressAction);
    })) {
        set_error(err_out, @"AXPress aborted");
        return CYPHER_DC_ERR_ABORTED;
    }
    if (!current) {
        set_error(err_out, @"AX embedded button handle was already consumed or invalidated; inspect again.");
        return CYPHER_DC_ERR_STALE_REF;
    }
    if (err) {
        set_error(err_out,@"[ax.press-unconfirmed] AXPress attempted; outcome unknown. "
            "Do not repeat or switch routes. Inspect the result or stop.");
        return CYPHER_DC_ERR_INVALID_ARGUMENT;
    }
    return CYPHER_DC_OK;
}

CypherDcStatus cypher_dc_ax_press(uint64_t generation, uint64_t native_token, uint32_t exclude_pid,
    const char *const *blocked_bundle_ids, size_t blocked_len, char **err_out) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        BOOL stale = NO;
        id obj = ax_store_lookup(generation, native_token, &stale);
        if (!obj) {
            set_error(err_out, @"AX element handle was invalidated");
            return CYPHER_DC_ERR_STALE_REF;
        }
        NSSet *blocked = build_blocked_set(blocked_bundle_ids,blocked_len);
        CypherDcStatus pol = validate_bg_target_policy(op.target.pid,exclude_pid,blocked,err_out);
        if (pol) return pol;
        if ([obj isKindOfClass:NSDictionary.class])
            return press_embedded_button(obj,generation,native_token,exclude_pid,blocked,err_out);
        AXUIElementRef elem = (__bridge AXUIElementRef)obj;
        // Prefer AXPick when advertised (common for tabs, pickers, sidebar rows),
        // transparently falling back to kAXPressAction.
        if (!valid_ax_action(elem)) {
            set_error(err_out, @"AX element is no longer valid or its target window changed; inspect again.");
            return CYPHER_DC_ERR_STALE_REF;
        }
        NSString *role = copy_ax_string_attr(elem, kAXRoleAttribute);
        if (!unprotected_control(elem, role)) {
            set_error(
                err_out,
                @"[ax.protected] AX element is a secure, unknown, or unreadable control and cannot be pressed via AX."
            );
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        if (!copy_ax_bool_attr(elem, kAXEnabledAttribute, NO)) {
            set_error(
                err_out,
                @"[ax.disabled] AX element is marked disabled (AXEnabled=false) and cannot be pressed via AX; click its visible coordinates instead if it is an interactive field/button."
            );
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        NSArray<NSString *> *actions = copy_ax_actions(elem);
        AXUIElementSetMessagingTimeout(elem, 0.5f);
        __block AXError err = kAXErrorActionUnsupported;
        if ([actions containsObject:@"AXPick"]) {
            if (!deliver(^{ err = AXUIElementPerformAction(elem, CFSTR("AXPick")); })) {
                if (cancelled()) {
                    set_error(err_out, @"AXPick aborted");
                    return CYPHER_DC_ERR_ABORTED;
                }
                set_error(err_out, @"[surface.unverified] Target window surface changed before AXPick could be delivered; inspect again.");
                return CYPHER_DC_ERR_STALE_REF;
            }
        }
        if (err == kAXErrorActionUnsupported) {
            if (!deliver(^{ err = AXUIElementPerformAction(elem, kAXPressAction); })) {
                if (cancelled()) {
                    set_error(err_out, @"AXPress aborted");
                    return CYPHER_DC_ERR_ABORTED;
                }
                set_error(err_out, @"[surface.unverified] Target window surface changed before AXPress could be delivered; inspect again.");
                return CYPHER_DC_ERR_STALE_REF;
            }
        }
        if (err == kAXErrorInvalidUIElement) {
            set_error(err_out, @"AXUIElement is no longer valid in target application");
            return CYPHER_DC_ERR_STALE_REF;
        }
        if (err == kAXErrorCannotComplete || err == kAXErrorActionUnsupported) {
            NSDictionary *bounds = copy_ax_bounds(elem);
            if (bounds) {
                double cx = [bounds[@"x"] doubleValue] + [bounds[@"width"] doubleValue] / 2.0;
                double cy = [bounds[@"y"] doubleValue] + [bounds[@"height"] doubleValue] / 2.0;
                set_error(err_out, [NSString stringWithFormat:
                    @"AXPress failed with AXError %d; try clicking this control's @(%.0f,%.0f) coordinates instead",
                    (int)err, cx, cy]);
            } else {
                set_error(err_out, [NSString stringWithFormat:
                    @"AXPress failed with AXError %d; try clicking this control's @(x,y) coordinates instead",
                    (int)err]);
            }
            return CYPHER_DC_ERR_SYSTEM;
        }
        if (err != kAXErrorSuccess) {
            set_error(err_out, [NSString stringWithFormat:@"AXPress failed with AXError %d", (int)err]);
            return CYPHER_DC_ERR_SYSTEM;
        }
        return CYPHER_DC_OK;
    }
}

CypherDcStatus cypher_dc_ax_set_value(
    uint64_t generation,
    uint64_t native_token,
    const char *value_utf8,
    char **err_out
) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        BOOL stale = NO;
        id obj = ax_store_lookup(generation, native_token, &stale);
        if (!obj) {
            set_error(err_out, @"AX element handle was invalidated");
            return CYPHER_DC_ERR_STALE_REF;
        }
        if ([obj isKindOfClass:NSDictionary.class]) {
            set_error(err_out, @"[ax.press-only] Embedded AX button supports ax_press only, not ax_set_value.");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        NSString *valStr = value_utf8 ? [NSString stringWithUTF8String:value_utf8] : @"";
        if (!valStr) {
            set_error(err_out, @"value is not valid UTF-8");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        AXUIElementRef elem = (__bridge AXUIElementRef)obj;
        if (!valid_ax_action(elem)) {
            set_error(err_out, @"AX element is no longer valid or its target window changed; inspect again.");
            return CYPHER_DC_ERR_STALE_REF;
        }
        NSString *role = copy_ax_string_attr(elem, kAXRoleAttribute);
        if (!unprotected_control(elem, role)) {
            set_error(
                err_out,
                @"[ax.protected] AX element is a secure, unknown, or unreadable control and cannot be modified via AX."
            );
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        if (!copy_ax_bool_attr(elem, kAXEnabledAttribute, YES)) {
            set_error(
                err_out,
                @"[ax.disabled] AX element is marked disabled (AXEnabled=false) and cannot be modified via AX; click its visible coordinates instead if it is an interactive field."
            );
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        AXUIElementSetMessagingTimeout(elem, 0.5f);
        __block AXError err;
        if (!deliver(^{ err = AXUIElementSetAttributeValue(
            elem,
            kAXValueAttribute,
            (__bridge CFStringRef)valStr
        ); })) {
            set_error(err_out, @"AXSetAttributeValue(AXValue) aborted");
            return CYPHER_DC_ERR_ABORTED;
        }
        if (err == kAXErrorInvalidUIElement) {
            set_error(err_out, @"AXUIElement is no longer valid in target application");
            return CYPHER_DC_ERR_STALE_REF;
        }
        if (err != kAXErrorSuccess) {
            set_error(err_out, [NSString stringWithFormat:@"AXSetAttributeValue(AXValue) failed with AXError %d", (int)err]);
            return CYPHER_DC_ERR_SYSTEM;
        }
        return CYPHER_DC_OK;
    }
}

static NSString *normalize_menu_title(NSString *raw) {
    if (!raw) {
        return @"";
    }
    NSCharacterSet *ws = [NSCharacterSet whitespaceAndNewlineCharacterSet];
    NSString *s = [raw stringByTrimmingCharactersInSet:ws];
    while (s.length > 0) {
        if ([s hasSuffix:@"\u2026"]) {
            s = [[s substringToIndex:(s.length - 1)] stringByTrimmingCharactersInSet:ws];
        } else if ([s hasSuffix:@"..."]) {
            s = [[s substringToIndex:(s.length - 3)] stringByTrimmingCharactersInSet:ws];
        } else {
            break;
        }
    }
    return s;
}

static NSString *ax_menu_item_title(AXUIElementRef item) {
    NSString *title = copy_ax_string_attr(item, kAXTitleAttribute);
    if (title.length > 0) {
        return title;
    }
    return copy_ax_string_attr(item, kAXDescriptionAttribute) ?: @"";
}

static NSArray *ax_copy_children_array(AXUIElementRef elem) {
    if (!elem) {
        return @[];
    }
    CFTypeRef childrenRef = NULL;
    if (AXUIElementCopyAttributeValue(elem, kAXChildrenAttribute, &childrenRef) != kAXErrorSuccess || !childrenRef) {
        return @[];
    }
    if (CFGetTypeID(childrenRef) != CFArrayGetTypeID()) {
        CFRelease(childrenRef);
        return @[];
    }
    return (__bridge_transfer NSArray *)childrenRef;
}

static id ax_find_child_menu(AXUIElementRef item) {
    NSArray *children = ax_copy_children_array(item);
    if (children.count != 1) return nil;
    for (id obj in children) {
        AXUIElementRef child = (__bridge AXUIElementRef)obj;
        if (!owns_element(child,op.target.pid,NO)) {
            continue;
        }
        NSString *role = copy_ax_string_attr(child, kAXRoleAttribute);
        if ([role isEqualToString:@"AXMenu"]) {
            return obj;
        }
    }
    return nil;
}

CypherDcStatus cypher_dc_ax_menu(
    uint32_t target_pid,
    const char *const *path,
    size_t path_len,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        if (!path || path_len == 0) {
            set_error(err_out, @"ax_menu path must contain at least one menu item title");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }

        NSMutableArray<NSString *> *components = [NSMutableArray arrayWithCapacity:path_len];
        for (size_t i = 0; i < path_len; i++) {
            if (!path[i]) {
                set_error(err_out, @"ax_menu path component must not be NULL");
                return CYPHER_DC_ERR_INVALID_ARGUMENT;
            }
            NSString *comp = [NSString stringWithUTF8String:path[i]];
            NSString *trimmed = [comp stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
            if (trimmed.length == 0) {
                set_error(err_out, @"ax_menu path component must not be empty");
                return CYPHER_DC_ERR_INVALID_ARGUMENT;
            }
            [components addObject:trimmed];
        }

        NSRunningApplication *app = nil;
        pid_t pid = 0;
        if (target_pid == 0) {
            app = live_frontmost_application();
            if (!app) {
                set_error(err_out, @"no frontmost application available for ax_menu");
                return CYPHER_DC_ERR_NOT_FOUND;
            }
            pid = app.processIdentifier;
        } else {
            pid = (pid_t)target_pid;
            app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        }

        if (pid <= 0) {
            set_error(err_out, @"target application PID for ax_menu is invalid");
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        if (pid == getpid() || (uint32_t)pid == exclude_pid) {
            set_error(err_out, [NSString stringWithFormat:@"%u", (uint32_t)pid]);
            return CYPHER_DC_ERR_SELF_BLOCKED;
        }
        NSSet<NSString *> *blockedSet = build_blocked_set(blocked_bundle_ids, blocked_len);
        NSString *bundleId = app.bundleIdentifier ?: bundle_id_for_pid(pid);
        if (is_bundle_blocked(bundleId, blockedSet)) {
            set_error(err_out, bundleId ?: @"blocked");
            return CYPHER_DC_ERR_APP_BLOCKED;
        }

        // A menu is app-wide, not a way to operate a sheet or dialog.
        if (![resolve_surface(pid,op.target.window_id)[@"kind"] isEqual:@"window"] ||
            !cypher_spi()->AXUIElementGetActualPid || !window_matches(pid, op.target.window_id, YES)) {
            set_error(err_out, @"menu bar action requires an active top-level window without a blocking sheet or dialog");
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        AXUIElementRef appElem = AXUIElementCreateApplication(pid);
        if (!appElem) {
            set_error(err_out, @"failed to create AXUIElement for target application");
            return CYPHER_DC_ERR_SYSTEM;
        }
        AXUIElementSetMessagingTimeout(appElem, 0.5f);

        CFTypeRef menuBarRef = NULL;
        AXError mbErr = AXUIElementCopyAttributeValue(appElem, kAXMenuBarAttribute, &menuBarRef);
        CFRelease(appElem);
        if (mbErr != kAXErrorSuccess || !menuBarRef || CFGetTypeID(menuBarRef) != AXUIElementGetTypeID()) {
            if (menuBarRef) {
                CFRelease(menuBarRef);
            }
            set_error(err_out, [NSString stringWithFormat:@"target application has no accessible menu bar (AXError %d)", (int)mbErr]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }

        id currentContainer = (__bridge_transfer id)menuBarRef;
        for (NSUInteger depth = 0; depth < components.count; depth++) {
            NSString *wanted = normalize_menu_title(components[depth]);
            if (!wanted.length || !owns_element((__bridge AXUIElementRef)currentContainer, pid, NO)) {
                set_error(err_out, @"Menu container element is not owned by the target application");
                return CYPHER_DC_ERR_INVALID_ARGUMENT;
            }
            id matched = nil;
            for (id obj in ax_copy_children_array((__bridge AXUIElementRef)currentContainer)) {
                AXUIElementRef child = (__bridge AXUIElementRef)obj;
                if (!owns_element(child, pid, NO)) {
                    set_error(err_out, @"Menu child element is not owned by the target application");
                    return CYPHER_DC_ERR_INVALID_ARGUMENT;
                }
                NSString *candidate = normalize_menu_title(ax_menu_item_title(child));
                if (!candidate.length || [candidate caseInsensitiveCompare:wanted] != NSOrderedSame) continue;
                if (matched) {
                    set_error(err_out, @"Ambiguous menu path");
                    return CYPHER_DC_ERR_INVALID_ARGUMENT;
                }
                matched = obj;
            }
            AXUIElementRef item = (__bridge AXUIElementRef)matched;
            if (!item || !copy_ax_bool_attr(item, kAXEnabledAttribute, NO)) {
                set_error(err_out, @"Menu item unavailable or disabled");
                return CYPHER_DC_ERR_NOT_FOUND;
            }
            id submenu = ax_find_child_menu(item);
            if (depth + 1 < components.count) {
                if (!submenu) {
                    set_error(err_out, @"Cannot verify submenu; no item pressed");
                    return CYPHER_DC_ERR_INVALID_ARGUMENT;
                }
                currentContainer = submenu;
            } else {
                if (submenu || ax_copy_children_array(item).count ||
                    ![copy_ax_string_attr(item, kAXRoleAttribute) isEqualToString:@"AXMenuItem"]) {
                    set_error(err_out, @"Menu target is not a leaf AXMenuItem");
                    return CYPHER_DC_ERR_INVALID_ARGUMENT;
                }
                CGWindowID focWid = focused_window_id_for_pid(pid);
                if (focWid != 0 && focWid != op.target.window_id) {
                    set_error(err_out, @"Another window of the target application currently holds focus");
                    return CYPHER_DC_ERR_INVALID_ARGUMENT;
                }
                if (!window_matches(pid, op.target.window_id, YES)) {
                    set_error(err_out, @"Target window changed or is no longer visible before menu action");
                    return CYPHER_DC_ERR_INVALID_ARGUMENT;
                }
                AXUIElementSetMessagingTimeout(item, 0.5f);
                __block AXError press;
                if (!deliver(^{ press = AXUIElementPerformAction(item, kAXPressAction); })) {
                    if (cancelled()) {
                        set_error(err_out, @"ax_menu action aborted by cancellation");
                        return CYPHER_DC_ERR_ABORTED;
                    }
                    set_error(err_out, @"[surface.unverified] Target window surface changed before menu action could be delivered");
                    return CYPHER_DC_ERR_INVALID_ARGUMENT;
                }
                if (press != kAXErrorSuccess) {
                    set_error(err_out, @"Menu action failed or outcome unknown; inspect before retry");
                    return CYPHER_DC_ERR_SYSTEM;
                }
                return CYPHER_DC_OK;
            }
        }
        set_error(err_out, @"ax_menu traversal ended without invoking a target item");
        return CYPHER_DC_ERR_SYSTEM;
    }
}

// ============================================================================
// ScreenCaptureKit Persistent SCStream Frame Cache & Screenshot (macOS 14+)
// ============================================================================

#define CYPHER_DC_FRAME_SIG_W 32
#define CYPHER_DC_FRAME_SIG_H 18
#define CYPHER_DC_FRAME_SIG_LEN (CYPHER_DC_FRAME_SIG_W * CYPHER_DC_FRAME_SIG_H)

static os_unfair_lock g_stream_lock = OS_UNFAIR_LOCK_INIT;
static uint64_t g_stream_generation = 0;
static bool g_stream_running = false;
static uint32_t g_stream_exclude_pid = 0;
static NSSet<NSString *> *g_stream_blocked_set = nil;
static NSSet<NSNumber *> *g_stream_excluded_pids = nil;
static CGDirectDisplayID g_stream_display_id = 0;
static CGRect g_stream_target_bounds = { { 0.0, 0.0 }, { 0.0, 0.0 } };
static double g_stream_backing_scale = 1.0;
static uint32_t g_stream_native_w = 0;
static uint32_t g_stream_native_h = 0;
static CVPixelBufferRef g_stream_latest_buffer = NULL;
static uint64_t g_stream_frame_seq = 0;
static uint64_t g_stream_sig_seq = 0;
static uint8_t g_stream_sig_luma[CYPHER_DC_FRAME_SIG_LEN];

static id g_stream_instance = nil; // SCStream * (weak-linked macOS 14+)
static id g_stream_delegate = nil; // CypherStreamDelegate *

static dispatch_queue_t stream_control_queue(void) {
    static dispatch_queue_t q = nil;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        q = dispatch_queue_create("ai.mvplab.cypher.dc.stream.control", DISPATCH_QUEUE_SERIAL);
    });
    return q;
}

static dispatch_queue_t stream_sample_queue(void) {
    static dispatch_queue_t q = nil;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        dispatch_queue_attr_t attr = dispatch_queue_attr_make_with_qos_class(
            DISPATCH_QUEUE_SERIAL,
            QOS_CLASS_USER_INITIATED,
            0
        );
        q = dispatch_queue_create("ai.mvplab.cypher.dc.stream.sample", attr);
    });
    return q;
}

API_AVAILABLE(macos(14.0))
@interface CypherStreamDelegate : NSObject <SCStreamOutput, SCStreamDelegate>
@property (nonatomic, assign) uint64_t generation;
@end

API_AVAILABLE(macos(14.0))
@implementation CypherStreamDelegate

- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
                   ofType:(SCStreamOutputType)type {
    (void)stream;
    if (type != SCStreamOutputTypeScreen || !sampleBuffer || !CMSampleBufferIsValid(sampleBuffer)) {
        return;
    }
    CFArrayRef attachmentsArray = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
    if (!attachmentsArray || CFArrayGetCount(attachmentsArray) == 0) {
        return;
    }
    CFDictionaryRef attachments = (CFDictionaryRef)CFArrayGetValueAtIndex(attachmentsArray, 0);
    if (!attachments) {
        return;
    }
    NSNumber *statusNum = (__bridge NSNumber *)CFDictionaryGetValue(
        attachments,
        (__bridge const void *)SCStreamFrameInfoStatus
    );
    if (!statusNum || [statusNum integerValue] != SCFrameStatusComplete) {
        return;
    }

    CVImageBufferRef pb = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pb) {
        return;
    }

    CVPixelBufferRef previous = NULL;
    os_unfair_lock_lock(&g_stream_lock);
    if (g_stream_running && g_stream_generation == self.generation) {
        previous = g_stream_latest_buffer;
        CVBufferRetain(pb);
        g_stream_latest_buffer = pb;
        g_stream_frame_seq += 1;
    }
    os_unfair_lock_unlock(&g_stream_lock);

    if (previous) {
        CVBufferRelease(previous);
    }
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    (void)stream;
    (void)error;
    CVPixelBufferRef previous = NULL;
    os_unfair_lock_lock(&g_stream_lock);
    if (g_stream_generation == self.generation) {
        g_stream_running = false;
        previous = g_stream_latest_buffer;
        g_stream_latest_buffer = NULL;
        g_stream_sig_seq = 0;
    }
    os_unfair_lock_unlock(&g_stream_lock);
    if (previous) {
        CVBufferRelease(previous);
    }
}

@end

static void stream_stop_current_on_control_queue(void) {
    if (@available(macOS 14.0, *)) {
        SCStream *existing = (SCStream *)g_stream_instance;
        CypherStreamDelegate *existingDelegate = (CypherStreamDelegate *)g_stream_delegate;
        g_stream_instance = nil;
        g_stream_delegate = nil;
        if (existing) {
            if (existingDelegate) {
                NSError *rmErr = nil;
                [existing removeStreamOutput:existingDelegate
                                        type:SCStreamOutputTypeScreen
                                       error:&rmErr];
            }
            [existing stopCaptureWithCompletionHandler:^(NSError *err) {
                (void)err;
            }];
        }
    }
}

static void stream_start_async(
    uint64_t generation,
    uint32_t exclude_pid,
    NSSet<NSString *> *blocked
) {
    if (@available(macOS 14.0, *)) {
        dispatch_async(stream_control_queue(), ^{
            @autoreleasepool {
                os_unfair_lock_lock(&g_stream_lock);
                bool stale = (g_stream_generation != generation);
                os_unfair_lock_unlock(&g_stream_lock);
                if (stale) {
                    return;
                }

                stream_stop_current_on_control_queue();

                [SCShareableContent
                    getShareableContentExcludingDesktopWindows:NO
                                           onScreenWindowsOnly:YES
                                             completionHandler:^(SCShareableContent *content,
                                                                 NSError *contentErr) {
                    (void)contentErr;
                    if (!content) {
                        return;
                    }
                    dispatch_async(stream_control_queue(), ^{
                        @autoreleasepool {
                            os_unfair_lock_lock(&g_stream_lock);
                            bool cancelled = (g_stream_generation != generation);
                            os_unfair_lock_unlock(&g_stream_lock);
                            if (cancelled) {
                                return;
                            }

                            SCDisplay *targetDisplay = nil;
                            CGDirectDisplayID mainId = CGMainDisplayID();
                            for (SCDisplay *disp in content.displays) {
                                if (disp.displayID == mainId) {
                                    targetDisplay = disp;
                                    break;
                                }
                            }
                            if (!targetDisplay) {
                                return;
                            }

                            // Exclude every running application matching self PID or the blocked
                            // bundle list so even dynamically created overlay/HUD windows owned by
                            // Cypher are automatically omitted by WindowServer.
                            NSMutableArray<SCRunningApplication *> *excludedApps = [NSMutableArray array];
                            NSMutableSet<NSNumber *> *excludedPids = [NSMutableSet set];
                            for (SCRunningApplication *app in content.applications) {
                                if ((uint32_t)app.processID == exclude_pid ||
                                    is_bundle_blocked(app.bundleIdentifier, blocked)) {
                                    [excludedApps addObject:app];
                                    [excludedPids addObject:@((uint32_t)app.processID)];
                                }
                            }
                            // Also ensure self PID is always recorded even if content.applications
                            // didn't include a background/headless process entry.
                            if (exclude_pid != 0) {
                                [excludedPids addObject:@(exclude_pid)];
                            }

                            SCContentFilter *filter = [[SCContentFilter alloc]
                                        initWithDisplay:targetDisplay
                                  excludingApplications:excludedApps
                                       exceptingWindows:@[]];
                            CGRect targetBounds = targetDisplay.frame;
                            double backingScale = filter.pointPixelScale > 0.0f
                                ? (double)filter.pointPixelScale
                                : display_backing_scale(targetDisplay.displayID);
                            if (!isfinite(backingScale) || backingScale <= 0.0) {
                                backingScale = 1.0;
                            }

                            uint32_t cap = 1280;
                            uint32_t nativeW = (uint32_t)fmax(1.0, round(targetBounds.size.width * backingScale));
                            uint32_t nativeH = (uint32_t)fmax(1.0, round(targetBounds.size.height * backingScale));
                            uint32_t longest = nativeW > nativeH ? nativeW : nativeH;
                            uint32_t outW = nativeW;
                            uint32_t outH = nativeH;
                            if (longest > cap) {
                                double ds = (double)cap / (double)longest;
                                outW = (uint32_t)fmax(1.0, round((double)nativeW * ds));
                                outH = (uint32_t)fmax(1.0, round((double)nativeH * ds));
                                if (outW > cap) outW = cap;
                                if (outH > cap) outH = cap;
                            }

                            SCStreamConfiguration *config = [[SCStreamConfiguration alloc] init];
                            config.width = outW;
                            config.height = outH;
                            config.minimumFrameInterval = CMTimeMake(1, 10); // 10 fps lightweight cache for Smart Settle
                            config.queueDepth = 3;
                            config.showsCursor = NO;
                            config.scalesToFit = YES;
                            config.pixelFormat = kCVPixelFormatType_32BGRA;
                            config.captureResolution = SCCaptureResolutionBest;

                            CypherStreamDelegate *delegate = [[CypherStreamDelegate alloc] init];
                            delegate.generation = generation;

                            SCStream *stream = [[SCStream alloc] initWithFilter:filter
                                                                  configuration:config
                                                                       delegate:delegate];
                            if (!stream) {
                                return;
                            }

                            NSError *addErr = nil;
                            BOOL added = [stream addStreamOutput:delegate
                                                            type:SCStreamOutputTypeScreen
                                              sampleHandlerQueue:stream_sample_queue()
                                                           error:&addErr];
                            if (!added) {
                                return;
                            }

                            os_unfair_lock_lock(&g_stream_lock);
                            if (g_stream_generation != generation) {
                                os_unfair_lock_unlock(&g_stream_lock);
                                return;
                            }
                            g_stream_running = true;
                            g_stream_exclude_pid = exclude_pid;
                            g_stream_blocked_set = blocked;
                            g_stream_excluded_pids = [excludedPids copy];
                            g_stream_display_id = targetDisplay.displayID;
                            g_stream_target_bounds = targetBounds;
                            g_stream_backing_scale = backingScale;
                            g_stream_native_w = nativeW;
                            g_stream_native_h = nativeH;
                            os_unfair_lock_unlock(&g_stream_lock);

                            g_stream_instance = stream;
                            g_stream_delegate = delegate;

                            [stream startCaptureWithCompletionHandler:^(NSError *startErr) {
                                if (startErr) {
                                    CVPixelBufferRef staleBuf = NULL;
                                    os_unfair_lock_lock(&g_stream_lock);
                                    if (g_stream_generation == generation) {
                                        g_stream_running = false;
                                        staleBuf = g_stream_latest_buffer;
                                        g_stream_latest_buffer = NULL;
                                        g_stream_sig_seq = 0;
                                    }
                                    os_unfair_lock_unlock(&g_stream_lock);
                                    if (staleBuf) {
                                        CVBufferRelease(staleBuf);
                                    }
                                    return;
                                }
                                dispatch_async(stream_control_queue(), ^{
                                    os_unfair_lock_lock(&g_stream_lock);
                                    bool obsolete = (g_stream_generation != generation);
                                    os_unfair_lock_unlock(&g_stream_lock);
                                    if (obsolete) {
                                        [stream stopCaptureWithCompletionHandler:^(NSError *stopErr) {
                                            (void)stopErr;
                                        }];
                                    }
                                });
                            }];
                        }
                    });
                }];
            }
        });
    }
}

CypherDcStatus cypher_dc_stream_start(
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
) {
    @autoreleasepool {
        if (@available(macOS 14.0, *)) {
            if ([SCStream class] == nil || [SCShareableContent class] == nil) {
                set_error(err_out, @"ScreenCaptureKit SCStream is unavailable");
                return CYPHER_DC_ERR_UNSUPPORTED;
            }
            if (!CGPreflightScreenCaptureAccess()) {
                set_error(err_out, @"Screen Recording permission is not granted");
                return CYPHER_DC_ERR_PERMISSION_SCREEN_RECORDING;
            }

            NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
            CVPixelBufferRef previous = NULL;
            uint64_t nextGen = 0;

            os_unfair_lock_lock(&g_stream_lock);
            g_stream_generation += 1;
            nextGen = g_stream_generation;
            g_stream_running = false;
            previous = g_stream_latest_buffer;
            g_stream_latest_buffer = NULL;
            g_stream_sig_seq = 0;
            os_unfair_lock_unlock(&g_stream_lock);

            if (previous) {
                CVBufferRelease(previous);
            }

            stream_start_async(nextGen, exclude_pid, blocked);
            return CYPHER_DC_OK;
        } else {
            set_error(err_out, @"Persistent SCStream requires macOS 14.0 or later");
            return CYPHER_DC_ERR_UNSUPPORTED;
        }
    }
}

void cypher_dc_stream_stop(void) {
    @autoreleasepool {
        sc_window_cache_clear();
        CVPixelBufferRef previous = NULL;
        os_unfair_lock_lock(&g_stream_lock);
        g_stream_generation += 1;
        g_stream_running = false;
        g_stream_excluded_pids = nil;
        g_stream_blocked_set = nil;
        previous = g_stream_latest_buffer;
        g_stream_latest_buffer = NULL;
        g_stream_sig_seq = 0;
        os_unfair_lock_unlock(&g_stream_lock);

        if (previous) {
            CVBufferRelease(previous);
        }

        if (@available(macOS 14.0, *)) {
            dispatch_async(stream_control_queue(), ^{
                @autoreleasepool {
                    stream_stop_current_on_control_queue();
                }
            });
        }
    }
}

static BOOL compute_luma_signature_from_pixelbuffer(
    CVPixelBufferRef pixelBuffer,
    uint8_t out_luma[CYPHER_DC_FRAME_SIG_LEN]
) {
    if (!pixelBuffer) {
        return NO;
    }
    if (CVPixelBufferLockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return NO;
    }
    const uint8_t *base = (const uint8_t *)CVPixelBufferGetBaseAddress(pixelBuffer);
    size_t width = CVPixelBufferGetWidth(pixelBuffer);
    size_t height = CVPixelBufferGetHeight(pixelBuffer);
    size_t bytesPerRow = CVPixelBufferGetBytesPerRow(pixelBuffer);
    if (!base || width == 0 || height == 0 || bytesPerRow < width * 4) {
        CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);
        return NO;
    }

    for (size_t gy = 0; gy < CYPHER_DC_FRAME_SIG_H; gy++) {
        size_t y0 = (gy * height) / CYPHER_DC_FRAME_SIG_H;
        size_t y1 = ((gy + 1) * height) / CYPHER_DC_FRAME_SIG_H;
        if (y1 <= y0) y1 = y0 + 1;
        if (y1 > height) y1 = height;
        size_t stepY = (y1 - y0) / 8;
        if (stepY == 0) stepY = 1;

        for (size_t gx = 0; gx < CYPHER_DC_FRAME_SIG_W; gx++) {
            size_t x0 = (gx * width) / CYPHER_DC_FRAME_SIG_W;
            size_t x1 = ((gx + 1) * width) / CYPHER_DC_FRAME_SIG_W;
            if (x1 <= x0) x1 = x0 + 1;
            if (x1 > width) x1 = width;
            size_t stepX = (x1 - x0) / 8;
            if (stepX == 0) stepX = 1;

            uint64_t sum = 0;
            uint64_t count = 0;
            for (size_t y = y0; y < y1; y += stepY) {
                const uint8_t *row = base + y * bytesPerRow;
                for (size_t x = x0; x < x1; x += stepX) {
                    const uint8_t *px = row + x * 4;
                    // 32BGRA: [B, G, R, A]
                    uint32_t luma = (29u * (uint32_t)px[0] +
                                     150u * (uint32_t)px[1] +
                                     77u * (uint32_t)px[2]) >> 8;
                    sum += luma;
                    count += 1;
                }
            }
            out_luma[gy * CYPHER_DC_FRAME_SIG_W + gx] =
                count > 0 ? (uint8_t)(sum / count) : 0;
        }
    }

    CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);
    return YES;
}

bool cypher_dc_stream_frame_signature(
    uint64_t *sequence_out,
    uint32_t *display_id_out,
    uint16_t *grid_w_out,
    uint16_t *grid_h_out,
    uint8_t *luma_out,
    size_t luma_cap
) {
    if (!sequence_out || !grid_w_out || !grid_h_out || !luma_out ||
        luma_cap < CYPHER_DC_FRAME_SIG_LEN) {
        return false;
    }

    CVPixelBufferRef pb = NULL;
    uint64_t seq = 0;
    uint64_t gen = 0;
    uint32_t dispId = 0;

    os_unfair_lock_lock(&g_stream_lock);
    if (!g_stream_running || g_stream_latest_buffer == NULL || g_stream_frame_seq == 0) {
        os_unfair_lock_unlock(&g_stream_lock);
        return false;
    }
    dispId = (uint32_t)g_stream_display_id;
    if (g_stream_sig_seq != 0 && g_stream_sig_seq == g_stream_frame_seq) {
        memcpy(luma_out, g_stream_sig_luma, CYPHER_DC_FRAME_SIG_LEN);
        seq = g_stream_sig_seq;
        os_unfair_lock_unlock(&g_stream_lock);
        *sequence_out = seq;
        if (display_id_out) *display_id_out = dispId;
        *grid_w_out = CYPHER_DC_FRAME_SIG_W;
        *grid_h_out = CYPHER_DC_FRAME_SIG_H;
        return true;
    }
    pb = g_stream_latest_buffer;
    CVBufferRetain(pb);
    seq = g_stream_frame_seq;
    gen = g_stream_generation;
    os_unfair_lock_unlock(&g_stream_lock);

    uint8_t computed[CYPHER_DC_FRAME_SIG_LEN];
    BOOL ok = compute_luma_signature_from_pixelbuffer(pb, computed);
    CVBufferRelease(pb);
    if (!ok) {
        return false;
    }

    os_unfair_lock_lock(&g_stream_lock);
    if (g_stream_generation == gen && g_stream_frame_seq == seq) {
        memcpy(g_stream_sig_luma, computed, CYPHER_DC_FRAME_SIG_LEN);
        g_stream_sig_seq = seq;
    }
    os_unfair_lock_unlock(&g_stream_lock);

    memcpy(luma_out, computed, CYPHER_DC_FRAME_SIG_LEN);
    *sequence_out = seq;
    if (display_id_out) *display_id_out = dispId;
    *grid_w_out = CYPHER_DC_FRAME_SIG_W;
    *grid_h_out = CYPHER_DC_FRAME_SIG_H;
    return true;
}

// Verify every currently on-screen window belonging to self PID or a blocked bundle
// is owned by a PID excluded in the active SCStream filter. If any newly launched
// sensitive app appeared after stream creation, returns NO so capture falls back to
// fresh SCScreenshotManager and refreshes the stream filter.
static BOOL all_sensitive_windows_excluded_by_pids(
    uint32_t exclude_pid,
    NSSet<NSString *> *blocked,
    NSSet<NSNumber *> *excludedPids,
    size_t *excluded_count_out
) {
    if (excluded_count_out) {
        *excluded_count_out = 0;
    }
    CFArrayRef rawList = CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID
    );
    if (!rawList) {
        return NO;
    }
    NSArray *windows = (__bridge_transfer NSArray *)rawList;
    size_t excludedCount = 0;
    for (NSDictionary *info in windows) {
        NSNumber *pidNum = info[(__bridge NSString *)kCGWindowOwnerPID];
        if (!pidNum) {
            continue;
        }
        uint32_t pid = (uint32_t)[pidNum intValue];
        if (pid == 0) {
            continue;
        }
        BOOL isSelf = (pid == exclude_pid);
        BOOL isBlocked = !isSelf && is_bundle_blocked(bundle_id_for_pid((pid_t)pid), blocked);
        if (isSelf || isBlocked) {
            if (![excludedPids containsObject:@(pid)]) {
                return NO;
            }
            excludedCount += 1;
        }
    }
    if (excluded_count_out) {
        *excluded_count_out = excludedCount;
    }
    return YES;
}

static CGImageRef cgimage_from_cvpixelbuffer(CVPixelBufferRef pixelBuffer) {
    if (!pixelBuffer) {
        return NULL;
    }
    if (CVPixelBufferLockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return NULL;
    }
    void *baseAddress = CVPixelBufferGetBaseAddress(pixelBuffer);
    size_t width = CVPixelBufferGetWidth(pixelBuffer);
    size_t height = CVPixelBufferGetHeight(pixelBuffer);
    size_t bytesPerRow = CVPixelBufferGetBytesPerRow(pixelBuffer);
    if (!baseAddress || width == 0 || height == 0 || bytesPerRow < width * 4) {
        CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);
        return NULL;
    }

    CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
    if (!cs) {
        CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);
        return NULL;
    }
    // Display captures are opaque BGRA: NoneSkipFirst + 32Little reads [B, G, R, X] cleanly
    // and avoids JPEG alpha-channel warnings in ImageIO.
    CGContextRef ctx = CGBitmapContextCreate(
        NULL,
        width,
        height,
        8,
        width * 4,
        cs,
        (CGBitmapInfo)kCGImageAlphaNoneSkipFirst | (CGBitmapInfo)kCGBitmapByteOrder32Little
    );
    CGColorSpaceRelease(cs);
    if (!ctx) {
        CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);
        return NULL;
    }
    void *dst = CGBitmapContextGetData(ctx);
    if (dst) {
        size_t rowBytes = width * 4;
        const uint8_t *srcRow = (const uint8_t *)baseAddress;
        uint8_t *dstRow = (uint8_t *)dst;
        for (size_t y = 0; y < height; y++) {
            memcpy(dstRow, srcRow, rowBytes);
            srcRow += bytesPerRow;
            dstRow += rowBytes;
        }
    }
    CVPixelBufferUnlockBaseAddress(pixelBuffer, kCVPixelBufferLock_ReadOnly);

    CGImageRef image = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    return image;
}

static CGImageRef resize_cgimage_if_needed(CGImageRef image, size_t max_w, size_t max_h);
static NSData *encode_cgimage(CGImageRef image, bool is_jpeg, float jpeg_quality);

static BOOL try_capture_from_stream_cache(
    uint32_t target_id,
    uint32_t max_dimension,
    bool is_jpeg,
    float jpeg_quality,
    uint32_t exclude_pid,
    NSSet<NSString *> *blocked,
    CypherDcScreenshotResult *result_out
) {
    CVPixelBufferRef pb = NULL;
    NSSet<NSNumber *> *excludedPids = nil;
    CGDirectDisplayID displayId = 0;
    CGRect targetBounds = CGRectZero;
    double backingScale = 1.0;
    uint32_t nativeW = 0;
    uint32_t nativeH = 0;
    uint64_t currentGen = 0;

    os_unfair_lock_lock(&g_stream_lock);
    bool match = g_stream_running &&
                 g_stream_latest_buffer != NULL &&
                 g_stream_exclude_pid == exclude_pid &&
                 ((g_stream_blocked_set == nil && blocked.count == 0) ||
                  [g_stream_blocked_set isEqualToSet:blocked]) &&
                 (target_id == 0 || (CGDirectDisplayID)target_id == g_stream_display_id);
    if (match) {
        pb = g_stream_latest_buffer;
        CVBufferRetain(pb);
        excludedPids = g_stream_excluded_pids;
        displayId = g_stream_display_id;
        targetBounds = g_stream_target_bounds;
        backingScale = g_stream_backing_scale;
        nativeW = g_stream_native_w;
        nativeH = g_stream_native_h;
        currentGen = g_stream_generation;
    }
    os_unfair_lock_unlock(&g_stream_lock);

    if (!pb) {
        return NO;
    }

    size_t excludedCount = 0;
    BOOL displayBoundsChanged = !CGRectEqualToRect(CGDisplayBounds(displayId), targetBounds);
    if (displayBoundsChanged ||
        !all_sensitive_windows_excluded_by_pids(exclude_pid, blocked, excludedPids, &excludedCount)) {
        CVBufferRelease(pb);
        // Display geometry changed or a newly opened blocked application appeared; refresh
        // stream filter asynchronously and fall back to fresh SCScreenshotManager now.
        os_unfair_lock_lock(&g_stream_lock);
        if (g_stream_generation == currentGen && g_stream_running) {
            g_stream_generation += 1;
            uint64_t refreshGen = g_stream_generation;
            g_stream_running = false;
            CVPixelBufferRef old = g_stream_latest_buffer;
            g_stream_latest_buffer = NULL;
            g_stream_sig_seq = 0;
            os_unfair_lock_unlock(&g_stream_lock);
            if (old) {
                CVBufferRelease(old);
            }
            stream_start_async(refreshGen, exclude_pid, blocked);
        } else {
            os_unfair_lock_unlock(&g_stream_lock);
        }
        return NO;
    }

    CGImageRef rawImage = cgimage_from_cvpixelbuffer(pb);
    CVBufferRelease(pb);
    if (!rawImage) {
        return NO;
    }

    uint32_t cap = (max_dimension == 0 || max_dimension > 1280) ? 1280 : max_dimension;
    uint32_t longest = nativeW > nativeH ? nativeW : nativeH;
    double downscale = 1.0;
    uint32_t outW = nativeW;
    uint32_t outH = nativeH;
    if (longest > cap) {
        downscale = (double)cap / (double)longest;
        outW = (uint32_t)fmax(1.0, round((double)nativeW * downscale));
        outH = (uint32_t)fmax(1.0, round((double)nativeH * downscale));
        if (outW > cap) outW = cap;
        if (outH > cap) outH = cap;
    }

    CGImageRef finalImage = resize_cgimage_if_needed(rawImage, outW, outH);
    CGImageRelease(rawImage);
    if (!finalImage) {
        return NO;
    }

    uint32_t actualW = (uint32_t)CGImageGetWidth(finalImage);
    uint32_t actualH = (uint32_t)CGImageGetHeight(finalImage);
    NSData *encoded = encode_cgimage(finalImage, is_jpeg, jpeg_quality);
    CGImageRelease(finalImage);
    if (!encoded || encoded.length == 0) {
        return NO;
    }

    uint8_t *buf = (uint8_t *)malloc(encoded.length);
    if (!buf) {
        return NO;
    }
    memcpy(buf, encoded.bytes, encoded.length);

    result_out->bytes = buf;
    result_out->len = encoded.length;
    result_out->origin_x = targetBounds.origin.x;
    result_out->origin_y = targetBounds.origin.y;
    result_out->logical_width = targetBounds.size.width;
    result_out->logical_height = targetBounds.size.height;
    result_out->backing_scale = backingScale;
    result_out->native_pixel_width = nativeW;
    result_out->native_pixel_height = nativeH;
    result_out->image_width = actualW;
    result_out->image_height = actualH;
    result_out->downscale_factor = downscale;
    result_out->display_id = (uint32_t)displayId;
    result_out->window_id = 0;
    result_out->excluded_window_count = excludedCount;
    return YES;
}

static CGImageRef resize_cgimage_if_needed(CGImageRef image, size_t max_w, size_t max_h) {
    size_t w = CGImageGetWidth(image);
    size_t h = CGImageGetHeight(image);
    if (w == 0 || h == 0 || max_w == 0 || max_h == 0) {
        return NULL;
    }
    if (w <= max_w && h <= max_h) {
        return CGImageRetain(image);
    }
    double scaleW = (double)max_w / (double)w;
    double scaleH = (double)max_h / (double)h;
    double scale = scaleW < scaleH ? scaleW : scaleH;
    size_t targetW = (size_t)fmax(1.0, round((double)w * scale));
    size_t targetH = (size_t)fmax(1.0, round((double)h * scale));
    if (targetW > max_w) targetW = max_w;
    if (targetH > max_h) targetH = max_h;

    CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
    if (!cs) {
        return NULL;
    }
    CGContextRef ctx = CGBitmapContextCreate(
        NULL,
        targetW,
        targetH,
        8,
        0,
        cs,
        (CGBitmapInfo)kCGImageAlphaPremultipliedLast | (CGBitmapInfo)kCGBitmapByteOrder32Big
    );
    CGColorSpaceRelease(cs);
    if (!ctx) {
        return NULL;
    }
    CGContextSetInterpolationQuality(ctx, kCGInterpolationHigh);
    CGContextDrawImage(ctx, CGRectMake(0, 0, (CGFloat)targetW, (CGFloat)targetH), image);
    CGImageRef scaled = CGBitmapContextCreateImage(ctx);
    CGContextRelease(ctx);
    return scaled;
}

static NSData *encode_cgimage(CGImageRef image, bool is_jpeg, float jpeg_quality) {
    NSMutableData *data = [NSMutableData data];
    CFStringRef uti = is_jpeg ? CFSTR("public.jpeg") : CFSTR("public.png");
    CGImageDestinationRef dest = CGImageDestinationCreateWithData(
        (__bridge CFMutableDataRef)data,
        uti,
        1,
        NULL
    );
    if (!dest) {
        return nil;
    }
    NSDictionary *props = nil;
    if (is_jpeg) {
        props = @{
            (__bridge NSString *)kCGImageDestinationLossyCompressionQuality: @(jpeg_quality),
        };
    }
    CGImageDestinationAddImage(dest, image, (__bridge CFDictionaryRef)props);
    BOOL ok = CGImageDestinationFinalize(dest);
    CFRelease(dest);
    return ok ? data : nil;
}

// A failed crop is never a request for the entire image. Round inward so
// fractional coordinates cannot reveal a neighboring pixel.
static CGImageRef copy_region(CGImageRef source, CGRect frame, CGRect *region, double sx, double sy) {
    if (!source || !region || !isfinite(sx) || !isfinite(sy) || sx <= 0 || sy <= 0 ||
        !CGRectContainsRect(frame, *region)) return NULL;
    double left = ceil((CGRectGetMinX(*region) - frame.origin.x) * sx);
    double top = ceil((CGRectGetMinY(*region) - frame.origin.y) * sy);
    double width = floor((CGRectGetMaxX(*region) - frame.origin.x) * sx) - left;
    double height = floor((CGRectGetMaxY(*region) - frame.origin.y) * sy) - top;
    if (width <= 0 || height <= 0 || left < 0 || top < 0 ||
        left + width > CGImageGetWidth(source) || top + height > CGImageGetHeight(source)) return NULL;
    CGImageRef result = CGImageCreateWithImageInRect(source, CGRectMake(left, top, width, height));
    if (!result || CGImageGetWidth(result) != width || CGImageGetHeight(result) != height) {
        if (result) CGImageRelease(result);
        return NULL;
    }
    *region = CGRectMake(frame.origin.x + left / sx, frame.origin.y + top / sy, width / sx, height / sy);
    return result;
}

static BOOL complete_capture(NSMutableDictionary *box, CGImageRef image) {
    @synchronized(box) {
        if (box[@"done"]) return NO;
        box[@"done"] = @YES;
        if (image) box[@"image"] = (__bridge id)image;
        return YES;
    }
}

static CGImageRef take_capture(NSMutableDictionary *box, BOOL ready) {
    @synchronized(box) {
        box[@"done"] = @YES;
        CGImageRef result = ready && box[@"image"] ? CGImageRetain((__bridge CGImageRef)box[@"image"]) : NULL;
        [box removeObjectForKey:@"image"];
        return result;
    }
}

// No WindowServer, AX request, application, or TCC interaction. Exercise the
// production validators and both ownership orders using a synthetic bitmap.
bool cypher_dc_test_offline_contracts(void) {
    @autoreleasepool {
        // Positive permission/consent signals
        if (![decision_signal(@"Enable Notifications") isEqual:@"notifications"] ||
            ![decision_signal(@"开启通知") isEqual:@"notifications"] ||
            ![decision_signal(@"Maps would like to send you notifications") isEqual:@"notifications"] ||
            ![decision_signal(@"位置情報を許可") isEqual:@"location"] ||
            ![decision_signal(@"Allow Maps to use your current location?") isEqual:@"location"] ||
            ![decision_signal(@"Autoriser la caméra") isEqual:@"sensitive"] ||
            ![decision_signal(@"Standort verwenden") isEqual:@"location"] ||
            ![decision_signal(@"Screen Recording permission required") isEqual:@"sensitive"] ||
            ![decision_signal(@"Grant Full Disk Access") isEqual:@"sensitive"] ||
            ![decision_signal(@"Allow Bluetooth access") isEqual:@"sensitive"] ||
            ![decision_signal(@"Touch ID to authenticate") isEqual:@"sensitive"] ||
            ![decision_signal(@"Enter your password to unlock") isEqual:@"sensitive"]) {
            return false;
        }
        // Negative ordinary-UI cases (must NEVER false-positive)
        if (decision_signal(@"Confirm quantity") ||
            decision_signal(@"保存副本") ||
            decision_signal(@"Save Location") ||
            decision_signal(@"Choose download location") ||
            decision_signal(@"Search location") ||
            decision_signal(@"Allow line wrapping") ||
            decision_signal(@"Allow") ||
            decision_signal(@"Notification count: 3") ||
            decision_signal(@"Location")) {
            return false;
        }
        // Multi-signal attached surface classification + redacted prompt summary
        NSDictionary *prompt = nil;
        NSString *mapsNotif = classify_surface_decision(
            @[@"Notifications", @"Maps would like to send you notifications."],
            @[@"Not Now", @"Enable Notifications"],
            @[],
            NO,
            NO,
            &prompt
        );
        if (![mapsNotif isEqual:@"notifications"] ||
            ![prompt[@"title"] isEqual:@"Notifications"] ||
            ![prompt[@"summary"] isEqual:@"Notifications (Not Now / Enable Notifications)"]) {
            return false;
        }
        // Ordinary Save dialog returns nil
        prompt = nil;
        if (classify_surface_decision(
                @[@"Save Document", @"Choose save location"],
                @[@"Don't Save", @"Cancel", @"Save"],
                @[],
                NO,
                NO,
                &prompt) != nil || prompt != nil) {
            return false;
        }
        // Unnamed non-modal overlay returns nil (never "uncertain")
        if (classify_surface_decision(@[], @[], @[], NO, NO, &prompt) != nil) {
            return false;
        }
        // AXSecureTextField inside attached sheet always triggers "sensitive"
        prompt = nil;
        if (![classify_surface_decision(@[@"Unlock Settings"], @[@"Cancel", @"Unlock"], @[], YES, NO, &prompt) isEqual:@"sensitive"] ||
            ![prompt[@"summary"] isEqual:@"Unlock Settings (Cancel / Unlock)"]) {
            return false;
        }
        // Prompt summary strips control characters and caps length
        NSDictionary *sanitized = build_decision_prompt(
            @"notifications",
            @"Enable\n\tNotifications\r\nPlease",
            @[@"Not\nNow", @"Enable Notifications", @"Not Now"] // deduplicates buttons
        );
        if (![sanitized[@"title"] isEqual:@"Enable Notifications Please"] ||
            [(NSArray *)sanitized[@"buttons"] count] != 2) {
            return false;
        }
        NSArray *visible = @[@{(__bridge id)kCGWindowOwnerPID: @42, (__bridge id)kCGWindowLayer: @0}];
        AXError (^empty)(CFIndex *) = ^AXError(CFIndex *n) { *n = 0; return kAXErrorSuccess; };
        AXError (^minimized)(CFIndex *) = ^AXError(CFIndex *n) { *n = 1; return kAXErrorSuccess; };
        AXError (^unavailable)(CFIndex *) = ^AXError(CFIndex *n) { *n = 0; return kAXErrorCannotComplete; };
        if (!needs_reopen(42, NO, YES, @[], empty) ||
            !needs_reopen(43, NO, YES, visible, empty) || // unrelated PID
            needs_reopen(42, NO, YES, visible, empty) ||
            needs_reopen(42, YES, YES, @[], empty) ||
            needs_reopen(42, NO, NO, @[], empty) ||
            needs_reopen(42, NO, YES, nil, empty) ||
            needs_reopen(42, NO, YES, @[], minimized) ||
            needs_reopen(42, NO, YES, @[], unavailable)) return false;

        CypherSpiTable spi = {0};
        spi.kResultValueKey = CFSTR("v");
        spi.kResultCountKey = CFSTR("n");
        spi.kIncompleteResultKey = CFSTR("bad");
        NSDictionary *partial = @{@"v": @[], @"bad": @YES};
        NSDictionary *mismatch = @{@"AXActions": @{@"v": @[@"AXPress"], @"n": @2}};
        NSDictionary *good = @{@"AXActions": @{@"v": @[@"AXPress"], @"n": @1}};
        if (!bulk_snapshot_is_incomplete((__bridge CFDictionaryRef)partial, spi.kIncompleteResultKey) ||
            valid_bulk_array((__bridge CFDictionaryRef)mismatch, CFSTR("AXActions"), &spi, 2) ||
            valid_bulk_array((__bridge CFDictionaryRef)good, CFSTR("AXActions"), &spi, 0) ||
            !valid_bulk_array((__bridge CFDictionaryRef)good, CFSTR("AXActions"), &spi, 2)) return false;
        CGColorSpaceRef space = CGColorSpaceCreateDeviceRGB();
        CGContextRef context = CGBitmapContextCreate(NULL, 16, 16, 8, 64, space,
                                                     (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
        CGColorSpaceRelease(space);
        if (!context) return false;
        CGImageRef source = CGBitmapContextCreateImage(context);
        CGContextRelease(context);
        if (!source) return false;
        CGRect frame = CGRectMake(-20, 10, 8, 8);
        CGRect region = CGRectMake(-19.9, 10.1, 2, 2);
        CGImageRef cropped = copy_region(source, frame, &region, 2, 2);
        BOOL ok = cropped && CGImageGetWidth(cropped) == 3 && CGImageGetHeight(cropped) == 3 &&
            CGRectEqualToRect(region, CGRectMake(-19.5, 10.5, 1.5, 1.5));
        if (cropped) CGImageRelease(cropped);
        region = CGRectMake(-19.9, 10.1, 0.1, 0.1);
        CGImageRef invalid = copy_region(source, frame, &region, 2, 2);
        if (invalid) { ok = NO; CGImageRelease(invalid); }
        NSMutableDictionary *late = [NSMutableDictionary dictionary];
        NSMutableDictionary *ready = [NSMutableDictionary dictionary];
        ok = ok && !take_capture(late, NO) && !complete_capture(late, source) &&
             complete_capture(ready, source) && !complete_capture(ready, source);
        CGImageRelease(source);
        CGImageRef first = take_capture(ready, YES);
        ok = ok && first && !take_capture(ready, YES);
        if (first) CGImageRelease(first);

        // Surface stamp contract: non-blocking, non-decision AXPopover appears/resizes ->
        // still recorded in `occlusions` for pointer safety, MUST NOT change host stamp.
        // Blocking sheet or decision popover MUST change host stamp.
        NSDictionary *hostFrame = @{@"x": @0, @"y": @0, @"width": @800, @"height": @600};
        NSDictionary *hostNode = @{
            @"element": @"host-ax",
            @"rootId": @10001,
            @"windowId": @10001,
            @"kind": @"window",
            @"frame": hostFrame,
            @"blocking": @NO,
        };
        NSDictionary *popSmall = @{
            @"element": @"pop-ax",
            @"rootId": @10001,
            @"windowId": @10002,
            @"kind": @"popover",
            @"frame": @{@"x": @40, @"y": @80, @"width": @200, @"height": @120},
            @"blocking": @NO,
        };
        NSDictionary *popLarge = @{
            @"element": @"pop-ax",
            @"rootId": @10001,
            @"windowId": @10002,
            @"kind": @"popover",
            @"frame": @{@"x": @40, @"y": @80, @"width": @260, @"height": @320},
            @"blocking": @NO,
        };
        NSDictionary *blockingSheet = @{
            @"element": @"sheet-ax",
            @"rootId": @10001,
            @"windowId": @10003,
            @"kind": @"sheet",
            @"frame": @{@"x": @100, @"y": @100, @"width": @400, @"height": @220},
            @"blocking": @YES,
        };
        NSMutableArray *occBase = [NSMutableArray array], *idBase = [NSMutableArray array];
        build_surface_identity_and_occlusions(
            @{@10001: hostNode}, @[@10001], hostNode, hostNode, 777, occBase, idBase);
        uint64_t stampBase = surface_stamp(0xF0010001ULL, idBase);

        NSMutableArray *occPop1 = [NSMutableArray array], *idPop1 = [NSMutableArray array];
        build_surface_identity_and_occlusions(
            @{@10001: hostNode, @10002: popSmall}, @[@10001, @10002], hostNode, hostNode, 777, occPop1, idPop1);
        uint64_t stampPop1 = surface_stamp(0xF0010001ULL, idPop1);

        NSMutableArray *occPop2 = [NSMutableArray array], *idPop2 = [NSMutableArray array];
        build_surface_identity_and_occlusions(
            @{@10001: hostNode, @10002: popLarge}, @[@10001, @10002], hostNode, hostNode, 777, occPop2, idPop2);
        uint64_t stampPop2 = surface_stamp(0xF0010001ULL, idPop2);

        NSMutableArray *occSheet = [NSMutableArray array], *idSheet = [NSMutableArray array];
        build_surface_identity_and_occlusions(
            @{@10001: hostNode, @10003: blockingSheet}, @[@10001, @10003], hostNode, hostNode, 777, occSheet, idSheet);
        uint64_t stampSheet = surface_stamp(0xF0010001ULL, idSheet);

        ok = ok && occBase.count == 0 && occPop1.count == 1 && occPop2.count == 1 &&
             [occPop2.firstObject isEqual:popLarge[@"frame"]] &&
             stampBase == stampPop1 && stampPop1 == stampPop2 &&
             stampSheet != stampBase;
        return ok;
    }
}

// Offline unit-test hook to verify session-scoped SCWindow cache contracts
// (hit across >2.5s LLM gaps up to 60s, bounds/TTL/pid/bundle/onScreen invalidation,
// session cleanup hooks, and single retry on capture error).
bool cypher_dc_test_sc_window_cache_contracts(void) {
    @autoreleasepool {
        sc_window_cache_clear();
        NSObject *dummy = [[NSObject alloc] init];
        CGRect frame = CGRectMake(100.0, 200.0, 800.0, 600.0);
        uint64_t t0 = 10000000000ULL;

        sc_window_cache_store(dummy, 42, 777, @"com.apple.Safari", frame, YES, t0);

        // 1. Exact hit across >2.5s LLM turn gap (3.5s and 59.0s) with case-insensitive bundle
        //    and sub-pixel frame jitter < 1.0pt.
        id hitAfter3500ms = sc_window_cache_lookup(
            42, 777, @"COM.APPLE.SAFARI", CGRectMake(100.4, 199.6, 800.2, 599.7), YES, t0 + 3500000000ULL);
        if (hitAfter3500ms != dummy) {
            sc_window_cache_clear();
            return false;
        }
        id hitAfter59s = sc_window_cache_lookup(
            42, 777, @"com.apple.Safari", frame, YES, t0 + 59000000000ULL);
        if (hitAfter59s != dummy) {
            sc_window_cache_clear();
            return false;
        }

        // 2. Bounds change >= 1.0 invalidates and evicts the cache.
        if (sc_window_cache_lookup(42, 777, @"com.apple.Safari",
                CGRectMake(101.0, 200.0, 800.0, 600.0), YES, t0 + 100000000ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }
        // Evicted entry stays empty even for the original frame.
        if (sc_window_cache_lookup(42, 777, @"com.apple.Safari", frame, YES, t0 + 100000000ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }

        // 3. Backstop TTL expiry (> 60s) invalidates and evicts.
        sc_window_cache_store(dummy, 42, 777, @"com.apple.Safari", frame, YES, t0);
        if (sc_window_cache_lookup(42, 777, @"com.apple.Safari", frame, YES, t0 + kScWindowCacheTtlNs + 1ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }

        // 4. Non-monotonic timestamp invalidates.
        sc_window_cache_store(dummy, 42, 777, @"com.apple.Safari", frame, YES, t0);
        if (sc_window_cache_lookup(42, 777, @"com.apple.Safari", frame, YES, t0 - 1ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }

        // 5. PID / bundle / windowId / off-screen mismatch invalidates.
        sc_window_cache_store(dummy, 42, 777, @"com.apple.Safari", frame, YES, t0);
        if (sc_window_cache_lookup(42, 778, @"com.apple.Safari", frame, YES, t0 + 1000ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }
        sc_window_cache_store(dummy, 42, 777, @"com.apple.Safari", frame, YES, t0);
        if (sc_window_cache_lookup(42, 777, @"com.apple.Notes", frame, YES, t0 + 1000ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }
        sc_window_cache_store(dummy, 42, 777, @"com.apple.Safari", frame, YES, t0);
        if (sc_window_cache_lookup(43, 777, @"com.apple.Safari", frame, YES, t0 + 1000ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }
        sc_window_cache_store(dummy, 42, 777, @"com.apple.Safari", frame, YES, t0);
        if (sc_window_cache_lookup(42, 777, @"com.apple.Safari", frame, NO, t0 + 1000ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }

        // 6. Storing off-screen window clears cache instead of caching.
        sc_window_cache_store(dummy, 42, 777, @"com.apple.Safari", frame, NO, t0);
        if (sc_window_cache_lookup(42, 777, @"com.apple.Safari", frame, YES, t0 + 1000ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }

        // 7. Stream stop, HUD hide, and bg focus release clear cached SCWindow reference.
        sc_window_cache_store(dummy, 42, 777, @"com.apple.Safari", frame, YES, t0);
        cypher_dc_stream_stop();
        if (sc_window_cache_lookup(42, 777, @"com.apple.Safari", frame, YES, t0 + 1000ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }
        sc_window_cache_store(dummy, 42, 777, @"com.apple.Safari", frame, YES, t0);
        cypher_dc_release_bg_focus();
        if (sc_window_cache_lookup(42, 777, @"com.apple.Safari", frame, YES, t0 + 1000ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }
        sc_window_cache_store(dummy, 42, 777, @"com.apple.Safari", frame, YES, t0);
        cypher_dc_hud_hide();
        if (sc_window_cache_lookup(42, 777, @"com.apple.Safari", frame, YES, t0 + 1000ULL) != nil) {
            sc_window_cache_clear();
            return false;
        }

        // 8. Capture error retry runs ONCE on a cached SCWindow, never twice, never when cancelled or uncached.
        if (!sc_window_cache_should_retry(YES, 0, NO) ||
            sc_window_cache_should_retry(YES, 1, NO) ||
            sc_window_cache_should_retry(YES, 0, YES) ||
            sc_window_cache_should_retry(NO, 0, NO)) {
            return false;
        }

        sc_window_cache_clear();
        return true;
    }
}

// Offline unit-test hook to verify Obj-C decision classification & summary extraction directly from Rust.
CypherDcStatus cypher_dc_test_classify_decision(
    const char *const *texts,
    size_t texts_len,
    const char *const *buttons,
    size_t buttons_len,
    bool has_secure_field,
    bool is_system_dialog,
    char **json_out,
    char **err_out
) {
    @autoreleasepool {
        NSMutableArray<NSString *> *nsTexts = [NSMutableArray arrayWithCapacity:texts_len];
        for (size_t i = 0; i < texts_len; i++) {
            if (texts[i]) {
                NSString *s = [NSString stringWithUTF8String:texts[i]];
                if (s) [nsTexts addObject:s];
            }
        }
        NSMutableArray<NSString *> *nsButtons = [NSMutableArray arrayWithCapacity:buttons_len];
        for (size_t i = 0; i < buttons_len; i++) {
            if (buttons[i]) {
                NSString *s = [NSString stringWithUTF8String:buttons[i]];
                if (s) [nsButtons addObject:s];
            }
        }
        NSDictionary *prompt = nil;
        NSString *decision = classify_surface_decision(
            nsTexts, nsButtons, @[], has_secure_field ? YES : NO, is_system_dialog ? YES : NO, &prompt);
        NSMutableDictionary *result = [NSMutableDictionary dictionary];
        if (decision) result[@"decision"] = decision;
        if (prompt) result[@"decisionPrompt"] = prompt;
        return serialize_json(result, json_out, err_out);
    }
}

CypherDcStatus cypher_dc_capture_screenshot(
    bool is_window,
    uint32_t target_id,
    bool has_region,
    double region_x,
    double region_y,
    double region_w,
    double region_h,
    uint32_t max_dimension,
    bool is_jpeg,
    float jpeg_quality,
    bool include_cursor,
    bool include_child_windows,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    CypherDcScreenshotResult *result_out,
    char **err_out
) {
    @autoreleasepool {
        if (!result_out) {
            set_error(err_out, @"result_out is NULL");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        memset(result_out, 0, sizeof(*result_out));

        if (@available(macOS 14.0, *)) {
            if ([SCShareableContent class] == nil || [SCScreenshotManager class] == nil) {
                set_error(err_out, @"ScreenCaptureKit framework is unavailable");
                return CYPHER_DC_ERR_UNSUPPORTED;
            }
            if (!CGPreflightScreenCaptureAccess()) {
                set_error(err_out, @"Screen Recording permission is not granted");
                return CYPHER_DC_ERR_PERMISSION_SCREEN_RECORDING;
            }

            if (cancelled()) {
                set_error(err_out, @"screenshot capture aborted by cancellation");
                return CYPHER_DC_ERR_ABORTED;
            }
            if (is_window && !window_matches(op.target.pid, target_id, NO)) {
                set_error(err_out, [NSString stringWithFormat:@"window %u changed or closed before screenshot capture", target_id]);
                return CYPHER_DC_ERR_NOT_FOUND;
            }
            NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);

            // Fast path: serve full-display captures from the persistent SCStream frame cache
            // when available, redacted, and matching target display & cursor settings.
            // Single-window captures, zoomed regions, and include_cursor=true always fall through
            // to SCScreenshotManager to preserve window independence and Retina zoom clarity.
            if (!is_window && !has_region && !include_cursor) {
                if (try_capture_from_stream_cache(
                        target_id,
                        max_dimension,
                        is_jpeg,
                        jpeg_quality,
                        exclude_pid,
                        blocked,
                        result_out)) {
                    return CYPHER_DC_OK;
                }
            }

            for (int attempt = 0; attempt < 2; ++attempt) {
                SCContentFilter *filter = nil;
                CGRect targetBounds = CGRectZero;
                CGDirectDisplayID displayId = CGMainDisplayID();
                uint32_t capturedWindowId = 0;
                size_t excludedCount = 0;
                BOOL useOffscreenSlsFallback = NO;
                BOOL usedCachedWindow = NO;

                // Single-window short-TTL SCWindow cache (never used for full-display captures).
                // On a cache hit, all live identity, bounds, policy, blocklist, and cancellation
                // checks still run before capture; on capture failure we invalidate and retry ONCE.
                if (is_window && attempt == 0) {
                    NSDictionary *liveInfo = window_info((CGWindowID)target_id);
                    if (liveInfo) {
                        uint32_t livePid = (uint32_t)[liveInfo[@"pid"] unsignedIntValue];
                        NSString *liveBundle = liveInfo[@"bundleId"];
                        BOOL liveOnScreen = [liveInfo[@"isOnScreen"] boolValue];
                        NSDictionary *lb = liveInfo[@"bounds"];
                        CGRect liveFrame = CGRectMake(
                            [lb[@"x"] doubleValue],
                            [lb[@"y"] doubleValue],
                            [lb[@"width"] doubleValue],
                            [lb[@"height"] doubleValue]
                        );
                        if (livePid == op.target.pid && approved_bundle(liveBundle) && liveOnScreen &&
                            fabs(liveFrame.origin.x - op.target.origin_x) < 1.0 &&
                            fabs(liveFrame.origin.y - op.target.origin_y) < 1.0 &&
                            fabs(liveFrame.size.width - op.target.width) < 1.0 &&
                            fabs(liveFrame.size.height - op.target.height) < 1.0) {
                            uint64_t nowNs = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
                            SCWindow *cachedWin = (SCWindow *)sc_window_cache_lookup(
                                target_id,
                                op.target.pid,
                                liveBundle,
                                liveFrame,
                                liveOnScreen,
                                nowNs
                            );
                            if (cachedWin) {
                                SCRunningApplication *owner = cachedWin.owningApplication;
                                CGRect cachedFrame = cachedWin.frame;
                                if (!owner) {
                                    sc_window_cache_clear();
                                } else if ((uint32_t)owner.processID == exclude_pid) {
                                    sc_window_cache_clear();
                                    set_error(err_out, [NSString stringWithFormat:@"%u", (uint32_t)owner.processID]);
                                    return CYPHER_DC_ERR_SELF_BLOCKED;
                                } else if (is_bundle_blocked(owner.bundleIdentifier, blocked)) {
                                    sc_window_cache_clear();
                                    set_error(err_out, owner.bundleIdentifier ?: @"");
                                    return CYPHER_DC_ERR_APP_BLOCKED;
                                } else if ((uint32_t)owner.processID == op.target.pid &&
                                           approved_bundle(owner.bundleIdentifier) &&
                                           cachedWin.isOnScreen &&
                                           window_matches(owner.processID, target_id, NO) &&
                                           fabs(cachedFrame.origin.x - op.target.origin_x) < 1.0 &&
                                           fabs(cachedFrame.origin.y - op.target.origin_y) < 1.0 &&
                                           fabs(cachedFrame.size.width - op.target.width) < 1.0 &&
                                           fabs(cachedFrame.size.height - op.target.height) < 1.0) {
                                    usedCachedWindow = YES;
                                    targetBounds = cachedFrame;
                                    displayId = display_for_point(CGPointMake(CGRectGetMidX(targetBounds), CGRectGetMidY(targetBounds)));
                                    capturedWindowId = target_id;
                                    excludedCount = 0;
                                    filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:cachedWin];
                                } else {
                                    sc_window_cache_clear();
                                }
                            }
                        } else {
                            sc_window_cache_clear();
                        }
                    } else {
                        sc_window_cache_clear();
                    }
                }

                if (!usedCachedWindow) {
                    __block SCShareableContent *content = nil;
                    __block NSError *contentErr = nil;
                    dispatch_semaphore_t contentSem = dispatch_semaphore_create(0);
                    // For single-window captures, include off-screen / minimized windows so we can
                    // inspect `isOnScreen` and cleanly fall back to SLSHWCaptureWindowListInRect.
                    [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                               onScreenWindowsOnly:is_window ? NO : YES
                                                                 completionHandler:^(SCShareableContent *sc, NSError *err) {
                        content = sc;
                        contentErr = err;
                        dispatch_semaphore_signal(contentSem);
                    }];
                    BOOL contentReady = NO;
                    for (int i = 0; i < 300 && !cancelled(); ++i) {
                        if (!dispatch_semaphore_wait(contentSem,dispatch_time(DISPATCH_TIME_NOW,50 * NSEC_PER_MSEC))) {
                            contentReady = YES;
                            break;
                        }
                    }
                    if (cancelled()) {
                        set_error(err_out, @"screenshot shareable content enumeration aborted by cancellation");
                        return CYPHER_DC_ERR_ABORTED;
                    }
                    if (!contentReady) {
                        set_error(err_out, @"timed out querying ScreenCaptureKit shareable content");
                        return CYPHER_DC_ERR_SYSTEM;
                    }
                    if (!content || contentErr || cancelled()) {
                        set_error(err_out, @"failed to fetch shareable content");
                        return CYPHER_DC_ERR_SYSTEM;
                    }

                    NSMutableArray<SCWindow *> *excludedWindows = [NSMutableArray array];
                    for (SCWindow *win in content.windows) {
                        SCRunningApplication *owner = win.owningApplication;
                        if (!owner || !owner.bundleIdentifier.length) {
                            [excludedWindows addObject:win];
                            continue;
                        }
                        if ((uint32_t)owner.processID == exclude_pid ||
                            is_bundle_blocked(owner.bundleIdentifier, blocked)) {
                            [excludedWindows addObject:win];
                        }
                    }

                    if (is_window) {
                        SCWindow *targetWin = nil;
                        for (SCWindow *win in content.windows) {
                            if (win.windowID == target_id) {
                                targetWin = win;
                                break;
                            }
                        }
                        if (targetWin) {
                            SCRunningApplication *owner = targetWin.owningApplication;
                            if (!owner || (uint32_t)owner.processID != op.target.pid ||
                                !approved_bundle(owner.bundleIdentifier) || !window_matches(owner.processID, target_id, NO)) {
                                set_error(err_out, [NSString stringWithFormat:@"window %u owner or visibility changed before capture", target_id]);
                                return CYPHER_DC_ERR_NOT_FOUND;
                            }
                            if ((uint32_t)owner.processID == exclude_pid) {
                                set_error(err_out, [NSString stringWithFormat:@"%u", (uint32_t)owner.processID]);
                                return CYPHER_DC_ERR_SELF_BLOCKED;
                            }
                            if (owner && is_bundle_blocked(owner.bundleIdentifier, blocked)) {
                                set_error(err_out, owner.bundleIdentifier ?: @"");
                                return CYPHER_DC_ERR_APP_BLOCKED;
                            }
                            targetBounds = targetWin.frame;
                            if (fabs(targetBounds.origin.x-op.target.origin_x) >= 1 ||
                                fabs(targetBounds.origin.y-op.target.origin_y) >= 1 ||
                                fabs(targetBounds.size.width-op.target.width) >= 1 ||
                                fabs(targetBounds.size.height-op.target.height) >= 1) {
                                set_error(err_out, [NSString stringWithFormat:@"window %u geometry changed before capture", target_id]);
                                return CYPHER_DC_ERR_NOT_FOUND;
                            }
                            displayId = display_for_point(CGPointMake(CGRectGetMidX(targetBounds), CGRectGetMidY(targetBounds)));
                            capturedWindowId = target_id;
                            excludedCount = 0;
                            if (targetWin.isOnScreen) {
                                sc_window_cache_store(
                                    targetWin,
                                    target_id,
                                    (uint32_t)owner.processID,
                                    owner.bundleIdentifier,
                                    targetBounds,
                                    YES,
                                    clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
                                );
                                filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:targetWin];
                            } else {
                                sc_window_cache_clear();
                                useOffscreenSlsFallback = YES;
                            }
                        } else {
                            sc_window_cache_clear();
                            // Window not in SCShareableContent: check CGWindowListOptionAll for minimized/
                            // off-screen windows while strictly enforcing exclude_pid and blocked_bundle_ids.
                            CFArrayRef allList = CGWindowListCopyWindowInfo(
                                kCGWindowListOptionIncludingWindow,
                                (CGWindowID)target_id
                            );
                            NSDictionary *cgFound = nil;
                            if (allList) {
                                NSArray *arr = (__bridge_transfer NSArray *)allList;
                                if (arr.count > 0 && [arr[0] isKindOfClass:[NSDictionary class]]) {
                                    cgFound = arr[0];
                                }
                            }
                            if (!cgFound) {
                                set_error(err_out, [NSString stringWithFormat:@"window %u not found in ScreenCaptureKit", target_id]);
                                return CYPHER_DC_ERR_NOT_FOUND;
                            }
                            pid_t ownerPid = (pid_t)[cgFound[(__bridge NSString *)kCGWindowOwnerPID] intValue];
                            if (ownerPid <= 0 || (uint32_t)ownerPid == exclude_pid) {
                                set_error(err_out, [NSString stringWithFormat:@"%u", (uint32_t)ownerPid]);
                                return CYPHER_DC_ERR_SELF_BLOCKED;
                            }
                            NSString *ownerBundle = bundle_id_for_pid(ownerPid);
                            if (is_bundle_blocked(ownerBundle, blocked)) {
                                set_error(err_out, ownerBundle ?: @"");
                                return CYPHER_DC_ERR_APP_BLOCKED;
                            }
                            NSDictionary *boundsDict = cgFound[(__bridge NSString *)kCGWindowBounds];
                            if (boundsDict) {
                                CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)boundsDict, &targetBounds);
                            }
                            displayId = display_for_point(CGPointMake(CGRectGetMidX(targetBounds), CGRectGetMidY(targetBounds)));
                            capturedWindowId = target_id;
                            excludedCount = 0;
                            useOffscreenSlsFallback = YES;
                        }
                    } else {
                        SCDisplay *targetDisplay = nil;
                        CGDirectDisplayID wanted = (target_id == 0) ? CGMainDisplayID() : (CGDirectDisplayID)target_id;
                        for (SCDisplay *disp in content.displays) {
                            if (disp.displayID == wanted) {
                                targetDisplay = disp;
                                break;
                            }
                        }
                        if (!targetDisplay) {
                            set_error(err_out, [NSString stringWithFormat:@"display %u not found", target_id]);
                            return CYPHER_DC_ERR_NOT_FOUND;
                        }
                        filter = [[SCContentFilter alloc] initWithDisplay:targetDisplay
                                                         excludingWindows:excludedWindows];
                        targetBounds = targetDisplay.frame;
                        displayId = targetDisplay.displayID;
                        capturedWindowId = 0;
                        excludedCount = excludedWindows.count;
                    }
                }

                if (cancelled() || !isfinite(targetBounds.size.width) || !isfinite(targetBounds.size.height) ||
                    targetBounds.size.width < 1 || targetBounds.size.height < 1 ||
                    targetBounds.size.width > 65536 || targetBounds.size.height > 65536 ||
                    (is_window &&
                     (fabs(targetBounds.origin.x - op.target.origin_x) >= 1.0 ||
                      fabs(targetBounds.origin.y - op.target.origin_y) >= 1.0 ||
                      fabs(targetBounds.size.width - op.target.width) >= 1.0 ||
                      fabs(targetBounds.size.height - op.target.height) >= 1.0))) {
                    set_error(err_out, [NSString stringWithFormat:@"target %u geometry invalid or changed before capture", target_id]);
                    return CYPHER_DC_ERR_NOT_FOUND;
                }
                CGRect captureBounds = targetBounds;
                if (has_region) {
                    CGRect region = CGRectMake(region_x, region_y, region_w, region_h);
                    CGRect inter = CGRectIntersection(targetBounds, region);
                    if (CGRectIsNull(inter) || CGRectIsEmpty(inter) || inter.size.width <= 0.0 || inter.size.height <= 0.0) {
                        set_error(err_out, @"screenshot zoom region does not intersect target bounds");
                        return CYPHER_DC_ERR_INVALID_ARGUMENT;
                    }
                    captureBounds = inter;
                }

                double backingScale = (filter && filter.pointPixelScale > 0.0f)
                    ? (double)filter.pointPixelScale
                    : display_backing_scale(displayId);
                if (!isfinite(backingScale) || backingScale <= 0.0) {
                    backingScale = 1.0;
                }

                uint32_t cap = (max_dimension == 0 || max_dimension > 1280) ? 1280 : max_dimension;
                uint32_t nativeW = (uint32_t)fmax(1.0, round(captureBounds.size.width * backingScale));
                uint32_t nativeH = (uint32_t)fmax(1.0, round(captureBounds.size.height * backingScale));
                uint32_t longest = nativeW > nativeH ? nativeW : nativeH;
                double downscale = 1.0;
                uint32_t outW = nativeW;
                uint32_t outH = nativeH;
                if (longest > cap) {
                    downscale = (double)cap / (double)longest;
                    outW = (uint32_t)fmax(1.0, round((double)nativeW * downscale));
                    outH = (uint32_t)fmax(1.0, round((double)nativeH * downscale));
                    if (outW > cap) outW = cap;
                    if (outH > cap) outH = cap;
                }

                CGImageRef capturedImage = NULL;
                if (useOffscreenSlsFallback) {
                    const CypherSpiTable *spi = cypher_spi();
                    if (!spi->SLSHWCaptureWindowListInRect || !spi->CGSMainConnectionID) {
                        set_error(err_out, [NSString stringWithFormat:
                            @"window %u is off-screen or minimized and SkyLight off-screen capture SPI is unavailable; restore the window and retry",
                            target_id]);
                        return CYPHER_DC_ERR_NOT_FOUND;
                    }
                    CypherCGSConnectionID cid = spi->CGSMainConnectionID();
                    CGWindowID wid = (CGWindowID)target_id;
                    // kCGSWindowCaptureIgnoreGlobalClipShape (1<<11) | BestResolution (1<<8) | FullSize (1<<19)
                    uint32_t slsOpts = (1u << 11) | (1u << 8) | (1u << 19);
                    if (!cid || !window_matches(op.target.pid, wid, NO)) {
                        set_error(err_out, [NSString stringWithFormat:@"window %u changed before offscreen capture", target_id]);
                        return CYPHER_DC_ERR_NOT_FOUND;
                    }
                    CFArrayRef images = spi->SLSHWCaptureWindowListInRect(cid, &wid, 1, CGRectNull, slsOpts);
                    if (images && CFGetTypeID(images) == CFArrayGetTypeID() && CFArrayGetCount(images) == 1) {
                        CFTypeRef first = CFArrayGetValueAtIndex(images, 0);
                        if (first && CFGetTypeID(first) == CGImageGetTypeID()) {
                            capturedImage = CGImageRetain((CGImageRef)first);
                        }
                    }
                    if (images) {
                        CFRelease(images);
                    }
                    if (!capturedImage) {
                        set_error(err_out, [NSString stringWithFormat:
                            @"window %u is off-screen or minimized and its backing store could not be captured; unminimize or restore the window and retry",
                            target_id]);
                        return CYPHER_DC_ERR_NOT_FOUND;
                    }
                    double sx = CGImageGetWidth(capturedImage) / targetBounds.size.width;
                    double sy = CGImageGetHeight(capturedImage) / targetBounds.size.height;
                    if (!isfinite(sx) || !isfinite(sy) || sx < 1 || sx > 4 || fabs(sx - sy) > 0.001) {
                        CGImageRelease(capturedImage);
                        set_error(err_out, @"offscreen window capture produced invalid backing scale");
                        return CYPHER_DC_ERR_SYSTEM;
                    }
                    if (has_region) {
                        CGImageRef cropped = copy_region(capturedImage, targetBounds, &captureBounds, sx, sy);
                        CGImageRelease(capturedImage);
                        if (!cropped) {
                            set_error(err_out, @"Cannot safely crop offscreen region");
                            return CYPHER_DC_ERR_SYSTEM;
                        }
                        capturedImage = cropped;
                    }
                    backingScale = sx;
                    nativeW = (uint32_t)CGImageGetWidth(capturedImage);
                    nativeH = (uint32_t)CGImageGetHeight(capturedImage);
                    downscale = fmin(1.0, (double)cap / fmax(nativeW, nativeH));
                    outW = (uint32_t)fmax(1.0, round(nativeW * downscale));
                    outH = (uint32_t)fmax(1.0, round(nativeH * downscale));
                } else {
                    SCStreamConfiguration *config = [[SCStreamConfiguration alloc] init];
                    config.width = outW;
                    config.height = outH;
                    config.showsCursor = include_cursor ? YES : NO;
                    config.scalesToFit = YES;
                    config.pixelFormat = (OSType)0x42475241; // 'BGRA'
                    config.captureResolution = SCCaptureResolutionBest;
                    if (is_window) {
                        // Image zero must be the bound frame origin, not the
                        // WindowServer shadow or a screen-clipped margin.
                        config.ignoreShadowsSingleWindow = YES;
                        config.ignoreGlobalClipSingleWindow = YES;
                        if (@available(macOS 14.2, *)) {
                            // Include same-process non-sensitive child windows/sheets/popovers
                            // when requested and no foreign system security broker is active.
                            BOOL safeChildren = include_child_windows && !system_decision_active();
                            config.includeChildWindows = safeChildren ? YES : NO;
                        }
                        if (!has_region) {
                            config.sourceRect = CGRectMake(
                                0.0, 0.0, targetBounds.size.width, targetBounds.size.height);
                        }
                    }
                    if (has_region) {
                        config.sourceRect = CGRectMake(
                            captureBounds.origin.x - targetBounds.origin.x,
                            captureBounds.origin.y - targetBounds.origin.y,
                            captureBounds.size.width,
                            captureBounds.size.height
                        );
                    }

                    // ARC owns even a late callback's image. The waiter never touches the
                    // result after timeout; a single synchronized handoff wins.
                    NSMutableDictionary *box = [NSMutableDictionary dictionary];
                    dispatch_semaphore_t capSem = dispatch_semaphore_create(0);
                    if (cancelled()) {
                        set_error(err_out, @"screenshot capture aborted by cancellation");
                        return CYPHER_DC_ERR_ABORTED;
                    }
                    if (is_window && !window_matches(op.target.pid, target_id, NO)) {
                        set_error(err_out, [NSString stringWithFormat:@"window %u changed or closed before ScreenCaptureKit capture", target_id]);
                        return CYPHER_DC_ERR_NOT_FOUND;
                    }
                    [SCScreenshotManager captureImageWithFilter:filter configuration:config
                        completionHandler:^(CGImageRef image, NSError *err) {
                            if (complete_capture(box, err ? NULL : image)) dispatch_semaphore_signal(capSem);
                        }];
                    BOOL ready = NO;
                    for (int i = 0; i < 300 && !cancelled(); ++i) {
                        if (!dispatch_semaphore_wait(capSem, dispatch_time(DISPATCH_TIME_NOW, 50 * NSEC_PER_MSEC))) {
                            ready = YES; break;
                        }
                    }
                    capturedImage = take_capture(box, ready);
                    if (!capturedImage) {
                        if (sc_window_cache_should_retry(usedCachedWindow, attempt, cancelled())) {
                            sc_window_cache_clear();
                            continue;
                        }
                        set_error(err_out, @"ScreenCaptureKit capture failed or timed out");
                        return CYPHER_DC_ERR_SYSTEM;
                    }
                }

                if (cancelled()) {
                    CGImageRelease(capturedImage);
                    set_error(err_out, @"screenshot capture aborted by cancellation");
                    return CYPHER_DC_ERR_ABORTED;
                }
                if (is_window && !window_matches(op.target.pid, target_id, NO)) {
                    CGImageRelease(capturedImage);
                    set_error(err_out, [NSString stringWithFormat:@"window %u changed or closed during screenshot capture", target_id]);
                    return CYPHER_DC_ERR_NOT_FOUND;
                }
                CGImageRef finalImage = resize_cgimage_if_needed(capturedImage, outW, outH);
                CGImageRelease(capturedImage);
                if (!finalImage) {
                    set_error(err_out, @"failed to finalize captured CGImage");
                    return CYPHER_DC_ERR_SYSTEM;
                }

                uint32_t actualW = (uint32_t)CGImageGetWidth(finalImage);
                uint32_t actualH = (uint32_t)CGImageGetHeight(finalImage);
                NSData *encoded = encode_cgimage(finalImage, is_jpeg, jpeg_quality);
                CGImageRelease(finalImage);
                if (!encoded || encoded.length == 0) {
                    set_error(err_out, @"ImageIO failed to encode screenshot");
                    return CYPHER_DC_ERR_SYSTEM;
                }

                uint8_t *buf = (uint8_t *)malloc(encoded.length);
                if (!buf) {
                    set_error(err_out, @"failed to allocate screenshot output buffer");
                    return CYPHER_DC_ERR_SYSTEM;
                }
                memcpy(buf, encoded.bytes, encoded.length);

                result_out->bytes = buf;
                result_out->len = encoded.length;
                result_out->origin_x = captureBounds.origin.x;
                result_out->origin_y = captureBounds.origin.y;
                result_out->logical_width = captureBounds.size.width;
                result_out->logical_height = captureBounds.size.height;
                result_out->backing_scale = backingScale;
                result_out->native_pixel_width = nativeW;
                result_out->native_pixel_height = nativeH;
                result_out->image_width = actualW;
                result_out->image_height = actualH;
                result_out->downscale_factor = downscale;
                result_out->display_id = (uint32_t)displayId;
                result_out->window_id = capturedWindowId;
                result_out->excluded_window_count = excludedCount;
                return CYPHER_DC_OK;
            }
            set_error(err_out, @"ScreenCaptureKit capture failed or timed out");
            return CYPHER_DC_ERR_SYSTEM;
        } else {
            set_error(err_out, @"Computer Use screenshots require macOS 14.0 or later");
            return CYPHER_DC_ERR_UNSUPPORTED;
        }
    }
}

// ============================================================================
// Tagged CGEvent Input Synthesis
// ============================================================================

static CGEventSourceRef create_tagged_source(void) {
    // Use an isolated private event source so synthetic hotkeys never leak modifier
    // flags into subsequent type_text or mouse events (or inherit physical HID flags).
    CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStatePrivate);
    if (source) {
        CGEventSourceSetUserData(source, CYPHER_DC_SYNTHETIC_EVENT_TAG);
    }
    return source;
}

static _Atomic int64_t g_bg_event_number = 1000;

static int64_t next_bg_event_number(void) {
    return atomic_fetch_add(&g_bg_event_number, 1);
}

static BOOL is_chromium_family_bundle(NSString *bundleId) {
    if (bundleId.length == 0) {
        return NO;
    }
    NSString *lower = [bundleId lowercaseString];
    static NSSet<NSString *> *known = nil;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        known = [NSSet setWithArray:@[
            @"com.google.chrome",
            @"com.google.chrome.canary",
            @"com.google.chrome.beta",
            @"com.google.chrome.dev",
            @"org.chromium.chromium",
            @"com.brave.browser",
            @"com.brave.browser.beta",
            @"com.brave.browser.nightly",
            @"com.microsoft.edgemac",
            @"com.microsoft.edgemac.beta",
            @"com.microsoft.edgemac.dev",
            @"company.thebrowser.browser",
            @"company.thebrowser.dia",
            @"com.vivaldi.vivaldi",
            @"com.operasoftware.opera",
            @"com.github.electron",
            @"com.hnc.discord",
            @"com.tinyspeck.slackmacgap",
            @"com.microsoft.vscode",
            @"com.microsoft.vscodeinsiders",
            @"com.todesktop.230313mzl4w4u92",
            @"notion.id",
            @"com.linear",
            @"md.obsidian",
            @"com.figma.desktop",
            @"com.spotify.client",
        ]];
    });
    if ([known containsObject:lower]) {
        return YES;
    }
    return ([lower containsString:@".chromium"] || [lower containsString:@".electron"]);
}

static CypherDcStatus validate_bg_target_policy(
    pid_t pid,
    uint32_t exclude_pid,
    NSSet<NSString *> *blocked,
    char **err_out
) {
    if (pid <= 0) {
        set_error(err_out, @"background target PID must be > 0");
        return CYPHER_DC_ERR_INVALID_ARGUMENT;
    }
    if (pid == getpid() || (exclude_pid != 0 && (uint32_t)pid == exclude_pid)) {
        set_error(err_out, [NSString stringWithFormat:@"%u", (uint32_t)pid]);
        return CYPHER_DC_ERR_SELF_BLOCKED;
    }
    NSString *bundleId = bundle_id_for_pid(pid);
    if (is_bundle_blocked(bundleId, blocked)) {
        set_error(err_out, bundleId ?: @"blocked");
        return CYPHER_DC_ERR_APP_BLOCKED;
    }
    return CYPHER_DC_OK;
}

static void ns_mouse_event_types_for_button(
    int32_t button,
    NSEventType *downType,
    NSEventType *upType,
    NSEventType *dragType,
    int64_t *buttonNum
) {
    switch (button) {
        case CYPHER_DC_MOUSE_RIGHT:
            *downType = NSEventTypeRightMouseDown;
            *upType = NSEventTypeRightMouseUp;
            *dragType = NSEventTypeRightMouseDragged;
            *buttonNum = 1;
            break;
        case CYPHER_DC_MOUSE_MIDDLE:
            *downType = NSEventTypeOtherMouseDown;
            *upType = NSEventTypeOtherMouseUp;
            *dragType = NSEventTypeOtherMouseDragged;
            *buttonNum = 2;
            break;
        default:
            *downType = NSEventTypeLeftMouseDown;
            *upType = NSEventTypeLeftMouseUp;
            *dragType = NSEventTypeLeftMouseDragged;
            *buttonNum = 0;
            break;
    }
}

static BOOL post_bg_mouse_event_raw(
    pid_t targetPid,
    CGWindowID wid,
    CGRect winBounds,
    NSEventType nsType,
    double screenX,
    double screenY,
    int64_t buttonNumber,
    int64_t eventNumber,
    NSInteger clickCount,
    float pressure
) {
    // Window-local CG coordinates (top-left origin, +Y down) for CGEventSetWindowLocation,
    // and AppKit bottom-left window-local coordinates for NSEvent creation.
    double localX = screenX - winBounds.origin.x;
    double localCgY = screenY - winBounds.origin.y;
    double localAppKitY = winBounds.size.height - localCgY;

    NSEvent *nsEv = [NSEvent mouseEventWithType:nsType
                                       location:NSMakePoint((CGFloat)localX, (CGFloat)localAppKitY)
                                  modifierFlags:0
                                      timestamp:0
                                   windowNumber:(NSInteger)wid
                                        context:nil
                                    eventNumber:(NSInteger)eventNumber
                                     clickCount:clickCount
                                       pressure:pressure];
    if (!nsEv) {
        return NO;
    }
    CGEventRef raw = [nsEv CGEvent];
    if (!raw) {
        return NO;
    }
    CGEventRef ev = CGEventCreateCopy(raw);
    if (!ev) {
        return NO;
    }

    const CypherSpiTable *spi = cypher_spi();
    CGEventSetLocation(ev, CGPointMake(screenX, screenY));
    CGEventSetIntegerValueField(ev, (CGEventField)3, buttonNumber);     // kCGMouseEventButtonNumber
    CGEventSetIntegerValueField(ev, (CGEventField)7, 3);                // kCGMouseEventSubtype
    CGEventSetIntegerValueField(ev, (CGEventField)91, (int64_t)wid);    // window under mouse pointer
    CGEventSetIntegerValueField(ev, (CGEventField)92, (int64_t)wid);    // window handling mouse event
    CGEventSetIntegerValueField(ev, kCGMouseEventClickState, (int64_t)clickCount);
    CGEventSetIntegerValueField(ev, kCGMouseEventNumber, eventNumber);
    CGEventSetIntegerValueField(ev, kCGEventSourceUserData, CYPHER_DC_SYNTHETIC_EVENT_TAG);
    if (spi->CGEventSetWindowLocation != NULL) {
        spi->CGEventSetWindowLocation(ev, CGPointMake(localX, localCgY));
    }
    CGEventSetTimestamp(ev, clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
    BOOL cleanup = nsType == NSEventTypeLeftMouseUp || nsType == NSEventTypeRightMouseUp ||
                   nsType == NSEventTypeOtherMouseUp;
    if (!cleanup && (CGEventGetIntegerValueField(ev,kCGMouseEventWindowUnderMousePointerThatCanHandleThisEvent) != wid ||
                     !pointer_matches(targetPid, wid, CGPointMake(screenX, screenY)))) {
        CFRelease(ev);
        return NO;
    }
    BOOL posted = NO;
    if (cleanup) {
        // An up may bypass cancellation, never PID/CG ownership. Don't
        // redirect the release to a replacement app or newly focused sheet.
        NSDictionary *win = window_info(wid);
        if ([win[@"pid"] intValue] == targetPid && approved_bundle(win[@"bundleId"]) &&
            (!op.target.epoch || cypher_dc_process_epoch(targetPid) == op.target.epoch)) {
            CGEventPostToPid(targetPid,ev);
            posted = YES;
        }
    } else {
        posted = deliver(^{ CGEventPostToPid(targetPid, ev); });
    }
    CFRelease(ev);
    return posted;
}

static BOOL post_bg_mouse_click_raw(
    pid_t targetPid,
    CGWindowID wid,
    CGRect winBounds,
    double screenX,
    double screenY,
    int32_t button,
    uint32_t clicks
) {
    NSEventType downType, upType, dragType;
    int64_t btnNum = 0;
    ns_mouse_event_types_for_button(button, &downType, &upType, &dragType, &btnNum);
    uint32_t count = clicks == 0 ? 1 : (clicks > 3 ? 3 : clicks);
    for (uint32_t i = 1; i <= count; i++) {
        int64_t evNum = next_bg_event_number();
        if (!post_bg_mouse_event_raw(
                targetPid, wid, winBounds, downType, screenX, screenY, btnNum, evNum, (NSInteger)i, 1.0f)) {
            return NO;
        }
        if (!post_bg_mouse_event_raw(
                targetPid, wid, winBounds, upType, screenX, screenY, btnNum, evNum, (NSInteger)i, 0.0f)) {
            return NO;
        }
    }
    return YES;
}

// ============================================================================
// Sky-Style Synthetic Background Focus & WindowOrderingObserver (Event 808)
// ============================================================================

static os_unfair_lock g_bg_focus_lock = OS_UNFAIR_LOCK_INIT;
static _Atomic bool g_bg_enforcing_focus = false;
static pid_t g_bg_user_front_pid = 0;
static CGWindowID g_bg_user_focused_wid = 0;
static NSMutableSet<NSNumber *> *g_bg_activated_pids = nil;
static NSMutableDictionary<NSNumber *, NSNumber *> *g_bg_activated_win_by_pid = nil;
static NSMutableSet<NSNumber *> *g_bg_watched_wids = nil;
static BOOL g_bg_ordering_observer_registered = NO;
static CypherCGSConnectionID g_bg_observer_cid = 0;

static dispatch_queue_t bg_ordering_queue(void) {
    static dispatch_queue_t q = nil;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        q = dispatch_queue_create("ai.mvplab.cypher.dc.window-ordering", DISPATCH_QUEUE_SERIAL);
    });
    return q;
}

static CGRect resolve_live_window_bounds(CGWindowID wid, CGRect fallbackBounds) {
    const CypherSpiTable *spi = cypher_spi();
    if (wid != 0 && spi->CGSMainConnectionID && spi->CGSGetWindowBounds) {
        CypherCGSConnectionID cid = spi->CGSMainConnectionID();
        CGRect cgsRect = CGRectZero;
        if (cid != 0 && spi->CGSGetWindowBounds(cid, wid, &cgsRect) == kCGErrorSuccess &&
            isfinite(cgsRect.origin.x) && isfinite(cgsRect.origin.y) &&
            cgsRect.size.width > 0.0 && cgsRect.size.height > 0.0) {
            return cgsRect;
        }
    }
    if (wid != 0) {
        CFArrayRef rawList = CGWindowListCopyWindowInfo(kCGWindowListOptionIncludingWindow, wid);
        if (rawList) {
            NSArray *arr = (__bridge_transfer NSArray *)rawList;
            if (arr.count > 0 && [arr[0] isKindOfClass:[NSDictionary class]]) {
                NSDictionary *boundsDict = arr[0][(__bridge NSString *)kCGWindowBounds];
                CGRect cgBounds = CGRectZero;
                if (boundsDict &&
                    CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)boundsDict, &cgBounds) &&
                    cgBounds.size.width > 0.0 && cgBounds.size.height > 0.0) {
                    return cgBounds;
                }
            }
        }
    }
    return fallbackBounds;
}

static BOOL copy_window_ax_activation_point(
    pid_t pid,
    CGWindowID wid,
    CGPoint *outPt
) {
    if (!outPt || pid <= 0 || pid == getpid() || wid == 0 || !AXIsProcessTrusted()) {
        return NO;
    }
    AXUIElementRef axWin = copy_ax_window_for_cg_window_unscoped(pid, wid);
    if (!axWin) {
        return NO;
    }
    AXUIElementSetMessagingTimeout(axWin, 0.2f);
    CFTypeRef ptRef = NULL;
    CGPoint pt = CGPointZero;
    BOOL ok = (AXUIElementCopyAttributeValue(axWin, CFSTR("AXActivationPoint"), &ptRef) == kAXErrorSuccess &&
               ptRef && CFGetTypeID(ptRef) == AXValueGetTypeID() &&
               AXValueGetValue((AXValueRef)ptRef, kAXValueTypeCGPoint, &pt) &&
               isfinite(pt.x) && isfinite(pt.y));
    if (ptRef) CFRelease(ptRef);
    CFRelease(axWin);
    if (ok) {
        *outPt = pt;
    }
    return ok;
}

static BOOL is_window_above_targets(CGWindowID userWid, NSSet<NSNumber *> *watchedWids) {
    if (userWid == 0 || watchedWids.count == 0) {
        return YES;
    }
    CFArrayRef rawList = CGWindowListCopyWindowInfo(
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
        kCGNullWindowID
    );
    if (!rawList) {
        return YES;
    }
    NSArray *windows = (__bridge_transfer NSArray *)rawList;
    for (NSDictionary *info in windows) {
        NSNumber *widNum = info[(__bridge NSString *)kCGWindowNumber];
        if (!widNum) continue;
        CGWindowID wid = (CGWindowID)[widNum unsignedIntValue];
        if (wid == userWid) {
            return YES;
        }
        if ([watchedWids containsObject:@(wid)]) {
            return NO;
        }
    }
    return YES;
}

static void restore_user_front_window_order(pid_t userPid, CGWindowID userWid) {
    if (userPid <= 0) {
        return;
    }
    NSRunningApplication *userApp =
        [NSRunningApplication runningApplicationWithProcessIdentifier:userPid];
    if (!userApp || userApp.isTerminated) {
        return;
    }
    NSSet<NSNumber *> *watchedCopy = nil;
    os_unfair_lock_lock(&g_bg_focus_lock);
    watchedCopy = g_bg_watched_wids ? [g_bg_watched_wids copy] : [NSSet set];
    os_unfair_lock_unlock(&g_bg_focus_lock);

    for (int i = 0; i < 20; i++) {
        if (!atomic_load(&g_bg_enforcing_focus)) {
            break;
        }
        NSRunningApplication *front = live_frontmost_application();
        BOOL frontOk = (front != nil && front.processIdentifier == userPid);
        BOOL orderOk = is_window_above_targets(userWid, watchedCopy);
        if (frontOk && orderOk) {
            break;
        }
        if (!frontOk) {
            restore_activate_app_safely(userApp);
        }
        if (userWid != 0 && !orderOk) {
            raise_window_by_ax(userPid, userWid);
        }
        usleep(5000);
    }
}

static void bg_window_ordering_notify_proc(
    uint32_t type,
    void *data,
    size_t dataLength,
    void *userParameter,
    CypherCGSConnectionID cid
) {
    (void)userParameter;
    (void)cid;
    // WindowServer event 808 = window ordered. Keep callback minimal on _NSEventThread.
    if (type != 808 || !atomic_load(&g_bg_enforcing_focus)) {
        return;
    }
    CGWindowID orderedWid = 0;
    if (data != NULL && dataLength >= sizeof(CGWindowID)) {
        memcpy(&orderedWid, data, sizeof(CGWindowID));
    }
    pid_t userPid = 0;
    CGWindowID userWid = 0;
    BOOL match = NO;
    os_unfair_lock_lock(&g_bg_focus_lock);
    if (g_bg_user_front_pid > 0 &&
        (orderedWid == 0 || [g_bg_watched_wids containsObject:@(orderedWid)])) {
        match = YES;
        userPid = g_bg_user_front_pid;
        userWid = g_bg_user_focused_wid;
    }
    os_unfair_lock_unlock(&g_bg_focus_lock);
    if (!match || userPid <= 0) {
        return;
    }
    dispatch_async(bg_ordering_queue(), ^{
        @autoreleasepool {
            if (!atomic_load(&g_bg_enforcing_focus)) {
                return;
            }
            restore_user_front_window_order(userPid, userWid);
        }
    });
}

static void start_or_update_window_ordering_observer_locked(CGWindowID wid) {
    const CypherSpiTable *spi = cypher_spi();
    if (!spi->CGSMainConnectionID || !spi->CGSRegisterConnectionNotifyProc ||
        !spi->CGSRequestNotificationsForWindows) {
        return;
    }
    if (!g_bg_watched_wids) {
        g_bg_watched_wids = [NSMutableSet set];
    }
    if (wid != 0) {
        [g_bg_watched_wids addObject:@(wid)];
    }
    CypherCGSConnectionID cid = g_bg_observer_cid != 0 ? g_bg_observer_cid : spi->CGSMainConnectionID();
    if (cid == 0) {
        return;
    }
    g_bg_observer_cid = cid;
    if (!g_bg_ordering_observer_registered) {
        if (spi->CGSRegisterConnectionNotifyProc(cid, bg_window_ordering_notify_proc, 808, NULL) == kCGErrorSuccess) {
            g_bg_ordering_observer_registered = YES;
        }
    }
    NSUInteger count = g_bg_watched_wids.count;
    if (count > 0) {
        CGWindowID *wids = (CGWindowID *)calloc(count, sizeof(CGWindowID));
        if (wids) {
            NSUInteger idx = 0;
            for (NSNumber *n in g_bg_watched_wids) {
                wids[idx++] = (CGWindowID)[n unsignedIntValue];
            }
            (void)spi->CGSRequestNotificationsForWindows(cid, wids, (int32_t)count);
            free(wids);
        }
    }
    atomic_store(&g_bg_enforcing_focus, true);
}

static void post_bg_appkit_activation_event(pid_t targetPid, CGWindowID wid, short subtype) {
    if (targetPid <= 0 || targetPid == getpid()) {
        return;
    }
    NSEvent *nsEv = [NSEvent otherEventWithType:NSEventTypeAppKitDefined
                                       location:NSZeroPoint
                                  modifierFlags:0xC0000
                                      timestamp:0
                                   windowNumber:(NSInteger)wid
                                        context:nil
                                        subtype:subtype
                                          data1:0
                                          data2:0];
    if (!nsEv) {
        return;
    }
    CGEventRef raw = [nsEv CGEvent];
    if (!raw) {
        return;
    }
    CGEventRef ev = CGEventCreateCopy(raw);
    if (!ev) {
        return;
    }
    CGEventSetIntegerValueField(ev, kCGEventSourceUserData, CYPHER_DC_SYNTHETIC_EVENT_TAG);
    CGEventSetTimestamp(ev, clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
    CGEventPostToPid(targetPid, ev);
    CFRelease(ev);
}

CypherDcStatus cypher_dc_enforce_bg_focus(
    uint32_t target_pid,
    uint32_t window_id,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
) {
    @autoreleasepool {
        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        CypherDcStatus pol = validate_bg_target_policy((pid_t)target_pid, exclude_pid, blocked, err_out);
        if (pol != CYPHER_DC_OK) {
            return pol;
        }
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        if (op.check && cancelled()) {
            return CYPHER_DC_ERR_ABORTED;
        }

        // If target is already genuinely frontmost, no synthetic activation is needed.
        NSRunningApplication *userFront = live_frontmost_application();
        pid_t userFrontPid = userFront ? userFront.processIdentifier : 0;
        if (userFrontPid == (pid_t)target_pid) {
            return CYPHER_DC_OK;
        }

        CGWindowID userFocusedWid = (userFrontPid > 0) ? focused_window_id_for_pid(userFrontPid) : 0;

        BOOL alreadyActivatedSameWindow = NO;
        NSMutableArray<NSNumber *> *pidsToDeactivate = [NSMutableArray array];
        os_unfair_lock_lock(&g_bg_focus_lock);
        if (!g_bg_activated_pids) {
            g_bg_activated_pids = [NSMutableSet set];
        }
        if (!g_bg_activated_win_by_pid) {
            g_bg_activated_win_by_pid = [NSMutableDictionary dictionary];
        }
        if (userFrontPid > 0 && userFrontPid != (pid_t)target_pid) {
            g_bg_user_front_pid = userFrontPid;
            g_bg_user_focused_wid = userFocusedWid;
        }
        for (NSNumber *oldPidNum in g_bg_activated_pids) {
            if ([oldPidNum unsignedIntValue] != target_pid) {
                [pidsToDeactivate addObject:oldPidNum];
            }
        }
        for (NSNumber *oldPidNum in pidsToDeactivate) {
            [g_bg_activated_pids removeObject:oldPidNum];
            [g_bg_activated_win_by_pid removeObjectForKey:oldPidNum];
        }
        NSNumber *prevWid = g_bg_activated_win_by_pid[@(target_pid)];
        if ([g_bg_activated_pids containsObject:@(target_pid)] &&
            prevWid != nil && [prevWid unsignedIntValue] == window_id) {
            alreadyActivatedSameWindow = YES;
        }
        [g_bg_activated_pids addObject:@(target_pid)];
        g_bg_activated_win_by_pid[@(target_pid)] = @(window_id);
        start_or_update_window_ordering_observer_locked((CGWindowID)window_id);
        os_unfair_lock_unlock(&g_bg_focus_lock);

        for (NSNumber *oldPidNum in pidsToDeactivate) {
            pid_t oldPid = (pid_t)[oldPidNum unsignedIntValue];
            if (oldPid > 0 && oldPid != userFrontPid && oldPid != getpid()) {
                post_bg_appkit_activation_event(oldPid, 0, 2);
            }
        }

        if (alreadyActivatedSameWindow) {
            // Keep target app's AppKit active flag fresh without re-clicking AXActivationPoint
            // (which could drop first-responder status on text controls).
            post_bg_appkit_activation_event((pid_t)target_pid, (CGWindowID)window_id, 1);
            return CYPHER_DC_OK;
        }

        const CypherSpiTable *spi = cypher_spi();
        CypherCGSConnectionID cid = spi->CGSMainConnectionID ? spi->CGSMainConnectionID() : 0;
        BOOL updatesDisabled = NO;
        @try {
            if (cid != 0 && spi->SLSDisableUpdate && spi->SLSReenableUpdate) {
                if (spi->SLSDisableUpdate(cid) == kCGErrorSuccess) {
                    updatesDisabled = YES;
                }
            }
            // 1. Tell target AppKit process it is active (NSEventTypeAppKitDefined subtype 1).
            post_bg_appkit_activation_event((pid_t)target_pid, (CGWindowID)window_id, 1);

            // 2. If AXActivationPoint lies inside the live window frame, post a targeted
            //    left click there so AppKit makes the window key & main without orderFront.
            CGRect winBounds = resolve_live_window_bounds((CGWindowID)window_id, CGRectZero);
            CGPoint actPt = CGPointZero;
            if ((!op.check || !cancelled()) &&
                winBounds.size.width > 0.0 && winBounds.size.height > 0.0 &&
                copy_window_ax_activation_point((pid_t)target_pid, (CGWindowID)window_id, &actPt) &&
                CGRectContainsPoint(winBounds, actPt)) {
                (void)post_bg_mouse_click_raw(
                    (pid_t)target_pid,
                    (CGWindowID)window_id,
                    winBounds,
                    actPt.x,
                    actPt.y,
                    CYPHER_DC_MOUSE_LEFT,
                    1
                );
            }
        } @finally {
            if (updatesDisabled && spi->SLSReenableUpdate) {
                (void)spi->SLSReenableUpdate(cid);
            }
        }

        // Brief bounded verification poll (up to 150ms, 10ms interval) that userFrontPid
        // stayed frontmost; immediately restore safely if displaced.
        if (userFront != nil && userFrontPid > 0) {
            BOOL displaced = NO;
            for (int tick = 0; tick < 15; tick++) {
                if (op.check && cancelled()) break;
                NSRunningApplication *nowFront = live_frontmost_application();
                if (nowFront && nowFront.processIdentifier != userFrontPid) {
                    displaced = YES;
                    restore_activate_app_safely(userFront);
                    if (userFocusedWid != 0) {
                        raise_window_by_ax(userFrontPid, userFocusedWid);
                    }
                } else if (!displaced && tick >= 3) {
                    break;
                } else if (displaced && nowFront && nowFront.processIdentifier == userFrontPid) {
                    break;
                }
                usleep(10000);
            }
        }
        return CYPHER_DC_OK;
    }
}

void cypher_dc_release_bg_focus(void) {
    @autoreleasepool {
        sc_window_cache_clear();
        atomic_store(&g_bg_enforcing_focus, false);

        NSSet<NSNumber *> *pidsToDeactivate = nil;
        CypherCGSConnectionID cid = 0;
        BOOL wasRegistered = NO;

        os_unfair_lock_lock(&g_bg_focus_lock);
        pidsToDeactivate = g_bg_activated_pids ? [g_bg_activated_pids copy] : [NSSet set];
        [g_bg_activated_pids removeAllObjects];
        [g_bg_activated_win_by_pid removeAllObjects];
        [g_bg_watched_wids removeAllObjects];
        g_bg_user_front_pid = 0;
        g_bg_user_focused_wid = 0;
        cid = g_bg_observer_cid;
        wasRegistered = g_bg_ordering_observer_registered;
        g_bg_ordering_observer_registered = NO;
        os_unfair_lock_unlock(&g_bg_focus_lock);

        const CypherSpiTable *spi = cypher_spi();
        if (cid != 0) {
            if (spi->CGSRequestNotificationsForWindows) {
                (void)spi->CGSRequestNotificationsForWindows(cid, NULL, 0);
            }
            if (wasRegistered && spi->CGSRemoveConnectionNotifyProc) {
                (void)spi->CGSRemoveConnectionNotifyProc(cid, bg_window_ordering_notify_proc, 808, NULL);
            }
        }

        NSRunningApplication *front = live_frontmost_application();
        pid_t frontPid = front ? front.processIdentifier : 0;
        for (NSNumber *pidNum in pidsToDeactivate) {
            pid_t pid = (pid_t)[pidNum unsignedIntValue];
            if (pid > 0 && pid != frontPid && pid != getpid()) {
                NSRunningApplication *app =
                    [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
                if (app && !app.isTerminated) {
                    post_bg_appkit_activation_event(pid, 0, 2);
                }
            }
        }
    }
}

// ============================================================================
// Lightweight O(1) Target Safety Verification (Replaces 400-Node scan_window)
// ============================================================================

static BOOL ax_element_is_secure(AXUIElementRef elem) {
    if (!elem) return NO;
    id cursor = (__bridge id)elem;
    for (unsigned hop = 0; hop < 3 && cursor; hop++) {
        AXUIElementRef ax = as_ax(cursor);
        if (!ax) break;
        AXUIElementSetMessagingTimeout(ax, 0.15f);
        NSString *role = copy_ax_string_attr(ax, kAXRoleAttribute);
        NSString *subrole = copy_ax_string_attr(ax, kAXSubroleAttribute);
        if (secure_role(role, subrole)) {
            return YES;
        }
        if ([role isEqual:@"AXWindow"] || [role isEqual:@"AXApplication"]) {
            break;
        }
        cursor = surface_attr(ax, kAXParentAttribute);
    }
    return NO;
}

static BOOL ax_element_is_embedded_or_web(AXUIElementRef elem, pid_t hostPid) {
    if (!elem || hostPid <= 0) return NO;
    const CypherSpiTable *spi = cypher_spi();
    if (spi->AXUIElementGetActualPid) {
        pid_t actual = 0;
        if (spi->AXUIElementGetActualPid(elem, &actual) == kAXErrorSuccess &&
            actual > 0 && actual != hostPid) {
            return YES;
        }
    }
    id cursor = (__bridge id)elem;
    for (unsigned hop = 0; hop < 6 && cursor; hop++) {
        AXUIElementRef ax = as_ax(cursor);
        if (!ax) break;
        AXUIElementSetMessagingTimeout(ax, 0.12f);
        NSString *role = copy_ax_string_attr(ax, kAXRoleAttribute);
        if ([role isEqual:@"AXWebArea"]) {
            return YES;
        }
        if ([role isEqual:@"AXWindow"] || [role isEqual:@"AXApplication"]) {
            break;
        }
        cursor = surface_attr(ax, kAXParentAttribute);
    }
    return NO;
}

// Lightweight O(1) pre-action target verification: checks PID, process epoch,
// bundle ID, window bounds & on-screen status, self-PID & sensitive apps,
// shallow surface safety, and bounded O(1) hit-element AXSecureTextField check.
// Never walks the window AX tree and never rejects complex apps (>400 nodes).
static CypherDcStatus verify_target_point_safety(
    pid_t pid,
    CGWindowID wid,
    CGPoint pt,
    uint32_t exclude_pid,
    NSSet<NSString *> *blocked,
    id *hitElemOut,
    BOOL *isEmbeddedOut,
    char **err_out
) {
    if (hitElemOut) *hitElemOut = nil;
    if (isEmbeddedOut) *isEmbeddedOut = NO;

    CypherDcStatus pol = validate_bg_target_policy(pid, exclude_pid, blocked, err_out);
    if (pol != CYPHER_DC_OK) {
        return pol;
    }
    if (!window_matches(pid, wid, YES)) {
        set_error(err_out, @"target window is no longer visible or its binding changed");
        return CYPHER_DC_ERR_INVALID_ARGUMENT;
    }
    if (!CGRectContainsPoint(CGRectMake(op.target.origin_x, op.target.origin_y,
                                        op.target.width, op.target.height), pt)) {
        set_error(err_out, @"target coordinates lie outside bound window bounds");
        return CYPHER_DC_ERR_INVALID_ARGUMENT;
    }
    if (!live_surface_point(pt)) {
        set_error(err_out, @"[surface.blocked] Target point is blocked by an active prompt or overlay");
        return CYPHER_DC_ERR_INVALID_ARGUMENT;
    }
    if (op.foreground && (!op.hit || !op.policy || !op.hit(op.policy, pt.x, pt.y, (uint32_t)pid, wid))) {
        set_error(err_out, @"target point is occluded by another window");
        return CYPHER_DC_ERR_INVALID_ARGUMENT;
    }

    // O(1) hit check on the target app (works even when the app is behind another window).
    AXUIElementRef appElem = AXUIElementCreateApplication(pid);
    if (appElem) {
        AXUIElementSetMessagingTimeout(appElem, 0.20f);
        AXUIElementRef hit = NULL;
        AXError hitErr = AXUIElementCopyElementAtPosition(appElem, (float)pt.x, (float)pt.y, &hit);
        CFRelease(appElem);
        if (hitErr == kAXErrorSuccess && hit) {
            id hitObj = CFBridgingRelease(hit);
            AXUIElementRef hitAx = as_ax(hitObj);
            // Enforce self-PID and blocked-bundle on actual hit owner.
            pid_t actualPid = 0;
            const CypherSpiTable *spi = cypher_spi();
            if (spi->AXUIElementGetActualPid &&
                spi->AXUIElementGetActualPid(hitAx, &actualPid) == kAXErrorSuccess &&
                actualPid > 0) {
                if (actualPid == getpid() || (exclude_pid != 0 && (uint32_t)actualPid == exclude_pid)) {
                    set_error(err_out, [NSString stringWithFormat:@"%u", (uint32_t)actualPid]);
                    return CYPHER_DC_ERR_SELF_BLOCKED;
                }
                NSString *actualBundle = bundle_id_for_pid(actualPid);
                if (is_bundle_blocked(actualBundle, blocked)) {
                    set_error(err_out, actualBundle ?: @"blocked");
                    return CYPHER_DC_ERR_APP_BLOCKED;
                }
            }
            if (ax_element_is_secure(hitAx)) {
                set_error(err_out, @"[pointer.protected-target] Target is a secure password field (AXSecureTextField). No input sent.");
                return CYPHER_DC_ERR_INVALID_ARGUMENT;
            }
            if (isEmbeddedOut) {
                *isEmbeddedOut = ax_element_is_embedded_or_web(hitAx, pid);
            }
            if (hitElemOut) {
                *hitElemOut = hitObj;
            }
        } else if (hit) {
            CFRelease(hit);
        }
    }
    return CYPHER_DC_OK;
}

static CypherDcStatus keyboard_denied(char **err_out, NSString *reason) {
    set_error(err_out, [NSString stringWithFormat:
        @"[keyboard.%@] No key sent. Inspect the bound window; use a verified AX control or stop.", reason]);
    return CYPHER_DC_ERR_INVALID_ARGUMENT;
}

typedef enum { KeyboardText, KeyboardNavigation, KeyboardShortcut } KeyboardIntent;

static CypherDcStatus resolve_keyboard_target_pid(
    const CypherDcTargetWindow *target,
    uint32_t exclude_pid,
    NSSet<NSString *> *blocked,
    KeyboardIntent intent,
    AXUIElementRef expected,
    pid_t *resolved_pid_out,
    char **err_out
) {
    (void)intent;
    (void)expected;
    if (!target || target->pid == 0 || !resolved_pid_out) {
        set_error(err_out, @"background target window is missing PID");
        return CYPHER_DC_ERR_INVALID_ARGUMENT;
    }
    pid_t basePid = (pid_t)target->pid;
    CypherDcStatus pol = validate_bg_target_policy(basePid, exclude_pid, blocked, err_out);
    if (pol != CYPHER_DC_OK) {
        return pol;
    }
    if (cancelled()) {
        set_error(err_out, @"keyboard input aborted by cancellation");
        return CYPHER_DC_ERR_ABORTED;
    }
    if (!window_matches(basePid, target->window_id, YES)) {
        return keyboard_denied(err_out, @"binding-changed");
    }
    if (!live_input_surface()) {
        return keyboard_denied(err_out, @"surface-blocked");
    }

    // O(1) focused-element safety check: strictly block AXSecureTextField, self-PID,
    // and blocked apps, while ALLOWING shortcuts without a focused AXTextField AND
    // allowing text typing into custom / Canvas / WKWebView / MapKit / Electron inputs.
    AXUIElementRef app = AXUIElementCreateApplication(basePid);
    if (app) {
        AXUIElementSetMessagingTimeout(app, 0.15f);
        CFTypeRef focused = NULL;
        AXError status = AXUIElementCopyAttributeValue(app, kAXFocusedUIElementAttribute, &focused);
        CFRelease(app);
        if (status == kAXErrorSuccess && focused) {
            id focusedObj = CFBridgingRelease(focused);
            AXUIElementRef elem = as_ax(focusedObj);
            if (elem) {
                pid_t actualPid = 0;
                const CypherSpiTable *spi = cypher_spi();
                if (spi->AXUIElementGetActualPid &&
                    spi->AXUIElementGetActualPid(elem, &actualPid) == kAXErrorSuccess &&
                    actualPid > 0) {
                    if (actualPid == getpid() || (exclude_pid != 0 && (uint32_t)actualPid == exclude_pid)) {
                        set_error(err_out, [NSString stringWithFormat:@"%u", (uint32_t)actualPid]);
                        return CYPHER_DC_ERR_SELF_BLOCKED;
                    }
                    NSString *actualBundle = bundle_id_for_pid(actualPid);
                    if (is_bundle_blocked(actualBundle, blocked)) {
                        set_error(err_out, actualBundle ?: @"blocked");
                        return CYPHER_DC_ERR_APP_BLOCKED;
                    }
                }
                if (ax_element_is_secure(elem)) {
                    return keyboard_denied(err_out, @"protected-receiver");
                }
            }
        } else if (focused) {
            CFRelease(focused);
        }
    }

    *resolved_pid_out = basePid;
    return CYPHER_DC_OK;
}

CypherDcStatus cypher_dc_mouse_click_bg(
    const CypherDcTargetWindow *target,
    double x,
    double y,
    int32_t button,
    uint32_t clicks,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    CypherDcCancelCheck cancel_check,
    void *cancel_ctx,
    int32_t *route_out,
    bool *editor_focus_out,
    char **err_out
) {
    @autoreleasepool {
        if (editor_focus_out) *editor_focus_out = false;
        if (route_out) {
            *route_out = CYPHER_DC_ROUTE_BACKGROUND_PID;
        }
        if (!target || target->pid == 0 || target->window_id == 0) {
            set_error(err_out, @"background mouse click requires valid target pid and window_id");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }

        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        CypherDcStatus pol = validate_bg_target_policy((pid_t)target->pid, exclude_pid, blocked, err_out);
        if (pol != CYPHER_DC_OK) {
            return pol;
        }
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        if (!cypher_spi()->CGEventSetWindowLocation) {
            set_error(err_out, @"CGEventSetWindowLocation SPI unavailable");
            return CYPHER_DC_ERR_UNSUPPORTED;
        }
        if (!op.foreground && is_chromium_family_bundle(bundle_id_for_pid(target->pid))) {
            set_error(err_out, @"Background first-mouse is unreliable; use AX or explicitly focus and use foreground mode");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }

        CGPoint point = CGPointMake(x, y);
        id hitElem = nil;
        CypherDcStatus safeStatus = verify_target_point_safety(
            (pid_t)target->pid,
            (CGWindowID)target->window_id,
            point,
            exclude_pid,
            blocked,
            &hitElem,
            NULL,
            err_out
        );
        if (safeStatus != CYPHER_DC_OK) {
            return safeStatus;
        }

        if (!op.foreground) {
            CypherDcStatus focStatus = cypher_dc_enforce_bg_focus(
                target->pid,
                target->window_id,
                exclude_pid,
                blocked_bundle_ids,
                blocked_len,
                err_out
            );
            if (focStatus != CYPHER_DC_OK) {
                return focStatus;
            }
        }

        CGRect winBounds = CGRectMake(target->origin_x, target->origin_y, target->width, target->height);
        if (!post_bg_mouse_click_raw(
                (pid_t)target->pid,
                (CGWindowID)target->window_id,
                winBounds,
                x,
                y,
                button,
                clicks)) {
            set_error(err_out, @"failed to synthesize PID-targeted background mouse click");
            return CYPHER_DC_ERR_SYSTEM;
        }

        // Report actual focus confirmation honestly without failing or unbinding the window
        // when a background click does not result in AXFocused=true within 150ms.
        BOOL focusConfirmed = op.foreground ? YES : NO;
        if (!op.foreground && button == CYPHER_DC_MOUSE_LEFT) {
            AXUIElementRef hitAx = as_ax(hitElem);
            NSString *hitRole = hitAx ? copy_ax_string_attr(hitAx, kAXRoleAttribute) : nil;
            BOOL clickedEditor = hitAx && text_role(hitRole);
            uint64_t deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + 150000000ULL;
            while (!cancelled() && !(cancel_check && cancel_check(cancel_ctx))) {
                if (clickedEditor && copy_ax_bool_attr(hitAx, kAXFocusedAttribute, NO)) {
                    focusConfirmed = YES;
                    break;
                }
                if (!clickedEditor && focused_window_id_for_pid((pid_t)target->pid) == (CGWindowID)target->window_id) {
                    focusConfirmed = YES;
                    break;
                }
                if (clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= deadline) {
                    break;
                }
                usleep(10000);
            }
            if (cancelled() || (cancel_check && cancel_check(cancel_ctx))) {
                set_error(err_out, @"background click focus wait aborted by cancellation");
                return CYPHER_DC_ERR_ABORTED;
            }
        }
        if (editor_focus_out) {
            *editor_focus_out = focusConfirmed ? true : false;
        }
        return CYPHER_DC_OK;
    }
}

CypherDcStatus cypher_dc_mouse_move_bg(
    const CypherDcTargetWindow *target,
    double x,
    double y,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
) {
    @autoreleasepool {
        if (!target || target->pid == 0 || target->window_id == 0) {
            set_error(err_out, @"background mouse move requires valid target pid and window_id");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        CypherDcStatus pol = validate_bg_target_policy((pid_t)target->pid, exclude_pid, blocked, err_out);
        if (pol != CYPHER_DC_OK) {
            return pol;
        }
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        if (!cypher_spi()->CGEventSetWindowLocation) {
            set_error(err_out, @"CGEventSetWindowLocation SPI unavailable");
            return CYPHER_DC_ERR_UNSUPPORTED;
        }

        CypherDcStatus safeStatus = verify_target_point_safety(
            (pid_t)target->pid,
            (CGWindowID)target->window_id,
            CGPointMake(x, y),
            exclude_pid,
            blocked,
            NULL,
            NULL,
            err_out
        );
        if (safeStatus != CYPHER_DC_OK) {
            return safeStatus;
        }

        CGRect winBounds = CGRectMake(target->origin_x, target->origin_y, target->width, target->height);
        int64_t evNum = next_bg_event_number();
        if (!post_bg_mouse_event_raw(
                (pid_t)target->pid,
                (CGWindowID)target->window_id,
                winBounds,
                NSEventTypeMouseMoved,
                x,
                y,
                0,
                evNum,
                0,
                0.0f)) {
            set_error(err_out, @"failed to synthesize PID-targeted background mouse move");
            return CYPHER_DC_ERR_SYSTEM;
        }
        return CYPHER_DC_OK;
    }
}

CypherDcStatus cypher_dc_mouse_drag_bg(
    const CypherDcTargetWindow *target,
    double from_x,
    double from_y,
    double to_x,
    double to_y,
    int32_t button,
    uint64_t duration_ms,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    CypherDcCancelCheck cancel_check,
    void *cancel_ctx,
    char **err_out
) {
    @autoreleasepool {
        if (!target || target->pid == 0 || target->window_id == 0) {
            set_error(err_out, @"background mouse drag requires valid target pid and window_id");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        CypherDcStatus pol = validate_bg_target_policy((pid_t)target->pid, exclude_pid, blocked, err_out);
        if (pol != CYPHER_DC_OK) {
            return pol;
        }
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        if (!cypher_spi()->CGEventSetWindowLocation) {
            set_error(err_out, @"CGEventSetWindowLocation SPI unavailable");
            return CYPHER_DC_ERR_UNSUPPORTED;
        }
        if (!op.foreground && is_chromium_family_bundle(bundle_id_for_pid(target->pid))) {
            set_error(err_out, @"Cannot safely deliver background drag on Chromium; use system fallback");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }

        BOOL fromEmbedded = NO;
        BOOL toEmbedded = NO;
        CypherDcStatus s1 = verify_target_point_safety(
            (pid_t)target->pid, (CGWindowID)target->window_id,
            CGPointMake(from_x, from_y), exclude_pid, blocked, NULL, &fromEmbedded, err_out);
        if (s1 != CYPHER_DC_OK) return s1;
        CypherDcStatus s2 = verify_target_point_safety(
            (pid_t)target->pid, (CGWindowID)target->window_id,
            CGPointMake(to_x, to_y), exclude_pid, blocked, NULL, &toEmbedded, err_out);
        if (s2 != CYPHER_DC_OK) return s2;

        if (!op.foreground) {
            CypherDcStatus focStatus = cypher_dc_enforce_bg_focus(
                target->pid,
                target->window_id,
                exclude_pid,
                blocked_bundle_ids,
                blocked_len,
                err_out
            );
            if (focStatus != CYPHER_DC_OK) {
                return focStatus;
            }
        }

        CGRect winBounds = CGRectMake(target->origin_x, target->origin_y, target->width, target->height);
        NSEventType downType, upType, dragType;
        int64_t btnNum = 0;
        ns_mouse_event_types_for_button(button, &downType, &upType, &dragType, &btnNum);

        int64_t downUpEventNum = next_bg_event_number();
        int64_t dragEventNum = next_bg_event_number(); // N + 1 shared across all drag events

        if (!post_bg_mouse_event_raw(
                (pid_t)target->pid, (CGWindowID)target->window_id, winBounds,
                downType, from_x, from_y, btnNum, downUpEventNum, 1, 1.0f)) {
            set_error(err_out, @"failed to synthesize background drag mouseDown");
            return CYPHER_DC_ERR_SYSTEM;
        }
        BOOL failed = !post_bg_mouse_event_raw(
            (pid_t)target->pid, (CGWindowID)target->window_id, winBounds,
            dragType, from_x, from_y, btnNum, dragEventNum, 1, 1.0f);
        uint32_t steps = (uint32_t)(duration_ms / 16);
        if (steps < 2) steps = 2; // At least mid + end
        if (steps > 60) steps = 60;
        useconds_t stepUs = (useconds_t)((duration_ms * 1000ULL) / steps);

        double curX = from_x;
        double curY = from_y;
        bool aborted = false;
        for (uint32_t i = 1; !failed && i <= steps; i++) {
            if (cancel_check && cancel_check(cancel_ctx)) {
                aborted = true;
                break;
            }
            double t = (double)i / (double)steps;
            double nextX = from_x + (to_x - from_x) * t;
            double nextY = from_y + (to_y - from_y) * t;
            if (!post_bg_mouse_event_raw(target->pid, target->window_id, winBounds,
                    dragType, nextX, nextY, btnNum, dragEventNum, 1, 1.0f)) {
                failed = YES;
                break;
            }
            curX = nextX;
            curY = nextY;
            if (stepUs > 0 && i < steps) {
                usleep(stepUs);
            }
        }

        // Always release mouseUp at the last reached coordinate so target app is never stuck.
        if (!post_bg_mouse_event_raw(target->pid, target->window_id, winBounds,
                upType, curX, curY, btnNum, downUpEventNum, 1, 0.0f) || failed) {
            set_error(err_out, @"failed to complete background drag mouse events");
            return CYPHER_DC_ERR_SYSTEM;
        }

        if (aborted) {
            set_error(err_out, @"background drag aborted by cancellation");
            return CYPHER_DC_ERR_ABORTED;
        }
        return CYPHER_DC_OK;
    }
}

CypherDcStatus cypher_dc_mouse_scroll_bg(
    const CypherDcTargetWindow *target,
    double x,
    double y,
    int32_t delta_x,
    int32_t delta_y,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
) {
    @autoreleasepool {
        if (!target || target->pid == 0 || target->window_id == 0) {
            set_error(err_out, @"background scroll requires valid target pid and window_id");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        CypherDcStatus pol = validate_bg_target_policy((pid_t)target->pid, exclude_pid, blocked, err_out);
        if (pol != CYPHER_DC_OK) {
            return pol;
        }
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        if (!cypher_spi()->CGEventSetWindowLocation) {
            set_error(err_out, @"CGEventSetWindowLocation SPI unavailable");
            return CYPHER_DC_ERR_UNSUPPORTED;
        }

        CypherDcStatus safeStatus = verify_target_point_safety(
            (pid_t)target->pid,
            (CGWindowID)target->window_id,
            CGPointMake(x, y),
            exclude_pid,
            blocked,
            NULL,
            NULL,
            err_out
        );
        if (safeStatus != CYPHER_DC_OK) {
            return safeStatus;
        }

        CGRect winBounds = CGRectMake(target->origin_x, target->origin_y, target->width, target->height);
        CGPoint localPt = CGPointMake(x - winBounds.origin.x, y - winBounds.origin.y);

        CGEventSourceRef source = create_tagged_source();
        uint32_t wheelCount = (delta_x != 0) ? 2u : 1u;
        CGEventRef scroll = CGEventCreateScrollWheelEvent2(
            source,
            kCGScrollEventUnitPixel,
            wheelCount,
            delta_y,
            delta_x,
            0
        );
        if (!scroll) {
            if (source) CFRelease(source);
            set_error(err_out, @"CGEventCreateScrollWheelEvent2 failed");
            return CYPHER_DC_ERR_SYSTEM;
        }

        const CypherSpiTable *spi = cypher_spi();
        CGEventSetLocation(scroll, CGPointMake(x, y));
        CGEventSetIntegerValueField(scroll, (CGEventField)51, (int64_t)target->window_id);
        CGEventSetIntegerValueField(scroll, (CGEventField)91, (int64_t)target->window_id);
        CGEventSetIntegerValueField(scroll, (CGEventField)92, (int64_t)target->window_id);
        CGEventSetIntegerValueField(scroll, kCGEventSourceUserData, CYPHER_DC_SYNTHETIC_EVENT_TAG);
        if (spi->CGEventSetWindowLocation != NULL) {
            spi->CGEventSetWindowLocation(scroll, localPt);
        }
        CGEventSetTimestamp(scroll, clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
        // Fields 91/92 are mouse-only. A real scroll event must preserve the
        // window-number field independently; never degrade to PID-only scroll.
        BOOL scrollTargetOk = CGEventGetIntegerValueField(scroll, (CGEventField)51) == target->window_id &&
            pointer_matches(target->pid, target->window_id, CGPointMake(x, y));
        BOOL posted = NO;
        if (scrollTargetOk) {
            posted = deliver(^{ CGEventPostToPid((pid_t)target->pid, scroll); });
        }

        CFRelease(scroll);
        if (source) CFRelease(source);
        if (posted) {
            return CYPHER_DC_OK;
        }
        if (cancelled()) {
            set_error(err_out, @"background scroll aborted by cancellation");
            return CYPHER_DC_ERR_ABORTED;
        }
        set_error(err_out, @"[pointer.unverified-target] Background scroll target window or surface changed; retry via system input.");
        return CYPHER_DC_ERR_INVALID_ARGUMENT;
    }
}

CypherDcStatus cypher_dc_type_utf16_chunk_bg(
    const CypherDcTargetWindow *target,
    const uint16_t *units,
    size_t len,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
) {
    @autoreleasepool {
        if (!units || len == 0) {
            return CYPHER_DC_OK;
        }
        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        pid_t resolvedPid = 0;
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }

        CypherDcStatus res = resolve_keyboard_target_pid(
            target, exclude_pid, blocked, KeyboardText, NULL, &resolvedPid, err_out);
        if (res != CYPHER_DC_OK) {
            return res;
        }
        if (!op.foreground) {
            CypherDcStatus focStatus = cypher_dc_enforce_bg_focus(
                target->pid,
                target->window_id,
                exclude_pid,
                blocked_bundle_ids,
                blocked_len,
                err_out
            );
            if (focStatus != CYPHER_DC_OK) {
                return focStatus;
            }
        }

        CGEventSourceRef source = create_tagged_source();
        CGEventRef down = CGEventCreateKeyboardEvent(source, (CGKeyCode)0, true);
        CGEventRef up = CGEventCreateKeyboardEvent(source, (CGKeyCode)0, false);
        if (!down || !up) {
            if (down) CFRelease(down);
            if (up) CFRelease(up);
            if (source) CFRelease(source);
            set_error(err_out, @"CGEventCreateKeyboardEvent(bg unicode) failed");
            return CYPHER_DC_ERR_SYSTEM;
        }
        CGEventSetFlags(down, (CGEventFlags)0);
        CGEventSetFlags(up, (CGEventFlags)0);
        CGEventKeyboardSetUnicodeString(down, (UniCharCount)len, (const UniChar *)units);
        CGEventKeyboardSetUnicodeString(up, (UniCharCount)len, (const UniChar *)units);
        CGEventSetIntegerValueField(down, kCGEventSourceUserData, CYPHER_DC_SYNTHETIC_EVENT_TAG);
        CGEventSetIntegerValueField(up, kCGEventSourceUserData, CYPHER_DC_SYNTHETIC_EVENT_TAG);
        uint64_t ts = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        CGEventSetTimestamp(down, ts);
        CGEventSetTimestamp(up, ts + 1000ULL);
        BOOL posted = deliver(^{
            CGEventPostToPid(resolvedPid, down);
            CGEventPostToPid(resolvedPid, up);
        });
        CFRelease(down);
        CFRelease(up);
        if (source) CFRelease(source);
        if (posted) {
            return CYPHER_DC_OK;
        }
        if (cancelled()) {
            set_error(err_out, @"background text input aborted by cancellation");
            return CYPHER_DC_ERR_ABORTED;
        }
        set_error(err_out, @"[keyboard.surface-blocked] Background text input blocked because window surface changed; retry via system input.");
        return CYPHER_DC_ERR_INVALID_ARGUMENT;
    }
}

CypherDcStatus cypher_dc_press_hotkey_bg(
    const CypherDcTargetWindow *target,
    uint16_t key_code,
    uint64_t modifier_flags,
    uint32_t exclude_pid,
    const char *const *blocked_bundle_ids,
    size_t blocked_len,
    char **err_out
) {
    @autoreleasepool {
        NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);
        pid_t resolvedPid = 0;
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }

        BOOL buttonNavigation = (key_code == 49 && !modifier_flags) ||
            (key_code == 48 && !(modifier_flags & ~(kCGEventFlagMaskShift | kCGEventFlagMaskAlternate)));
        CypherDcStatus res = resolve_keyboard_target_pid(
            target, exclude_pid, blocked,
            buttonNavigation ? KeyboardNavigation : KeyboardShortcut,
            NULL, &resolvedPid, err_out);
        if (res != CYPHER_DC_OK) {
            return res;
        }
        if (!op.foreground) {
            CypherDcStatus focStatus = cypher_dc_enforce_bg_focus(
                target->pid,
                target->window_id,
                exclude_pid,
                blocked_bundle_ids,
                blocked_len,
                err_out
            );
            if (focStatus != CYPHER_DC_OK) {
                return focStatus;
            }
        }

        CGEventSourceRef source = create_tagged_source();
        CGEventRef down = CGEventCreateKeyboardEvent(source, (CGKeyCode)key_code, true);
        CGEventRef up = CGEventCreateKeyboardEvent(source, (CGKeyCode)key_code, false);
        if (!down || !up) {
            if (down) CFRelease(down);
            if (up) CFRelease(up);
            if (source) CFRelease(source);
            set_error(err_out, @"CGEventCreateKeyboardEvent(bg hotkey) failed");
            return CYPHER_DC_ERR_SYSTEM;
        }
        CGEventSetFlags(down, (CGEventFlags)modifier_flags);
        CGEventSetFlags(up, (CGEventFlags)modifier_flags);
        CGEventSetIntegerValueField(down, kCGEventSourceUserData, CYPHER_DC_SYNTHETIC_EVENT_TAG);
        CGEventSetIntegerValueField(up, kCGEventSourceUserData, CYPHER_DC_SYNTHETIC_EVENT_TAG);
        uint64_t ts = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        CGEventSetTimestamp(down, ts);
        CGEventSetTimestamp(up, ts + 1000ULL);
        BOOL posted = deliver(^{
            CGEventPostToPid(resolvedPid, down);
            CGEventPostToPid(resolvedPid, up);
        });
        CFRelease(down);
        CFRelease(up);
        if (source) CFRelease(source);
        if (posted) {
            return CYPHER_DC_OK;
        }
        if (cancelled()) {
            set_error(err_out, @"background hotkey aborted by cancellation");
            return CYPHER_DC_ERR_ABORTED;
        }
        set_error(err_out, @"[keyboard.surface-blocked] Background hotkey blocked because window surface changed; retry via system input.");
        return CYPHER_DC_ERR_INVALID_ARGUMENT;
    }
}

// ============================================================================
// Physical Esc CGEventTap on Background CFRunLoop
// ============================================================================

typedef struct {
    CypherDcEscCallback callback;
    void *ctx;
    pthread_t thread;
    pthread_mutex_t ready_mu;
    pthread_cond_t ready_cv;
    bool ready;
    os_unfair_lock lock;
    CFRunLoopRef run_loop;
    CFMachPortRef tap;
    CFRunLoopSourceRef source;
    _Atomic bool stopping;
    _Atomic bool started_ok;
    _Atomic bool fired;
    char *start_error;
} EscMonitorState;

static void esc_signal_ready(EscMonitorState *state, bool ok) {
    atomic_store(&state->started_ok, ok);
    pthread_mutex_lock(&state->ready_mu);
    state->ready = true;
    pthread_cond_signal(&state->ready_cv);
    pthread_mutex_unlock(&state->ready_mu);
}

// The listen-only Esc tap also supplies an activity fence. No characters,
// key identities (other than the existing Esc comparison), or coordinates.
static _Atomic uint64_t g_input_activity = 1;
static _Atomic uint64_t g_input_time = 0;
static _Atomic unsigned g_keys_held = 0;
static _Atomic unsigned g_esc_monitors = 0;

static CGEventRef esc_event_tap_callback(
    CGEventTapProxy proxy,
    CGEventType type,
    CGEventRef event,
    void *user_info
) {
    (void)proxy;
    EscMonitorState *state = (EscMonitorState *)user_info;
    if (!state || atomic_load(&state->stopping)) {
        return event;
    }

    if (type == kCGEventTapDisabledByTimeout) {
        BOOL reenabled = NO;
        os_unfair_lock_lock(&state->lock);
        if (state->tap && !atomic_load(&state->stopping)) {
            CGEventTapEnable(state->tap, true);
            reenabled = CGEventTapIsEnabled(state->tap);
        }
        os_unfair_lock_unlock(&state->lock);
        if (!reenabled) {
            atomic_fetch_add(&g_input_activity, 1);
            bool expected = false;
            if (atomic_compare_exchange_strong(&state->fired, &expected, true) && state->callback) {
                state->callback(state->ctx);
            }
        }
        return event;
    }
    if (type == kCGEventTapDisabledByUserInput) {
        atomic_fetch_add(&g_input_activity, 1);
        bool expected = false;
        if (atomic_compare_exchange_strong(&state->fired, &expected, true) && state->callback) {
            state->callback(state->ctx);
        }
        return event;
    }

    // Ignore agent-synthesized Escape keystrokes tagged with CYPHER_DC_SYNTHETIC_EVENT_TAG.
    int64_t userData = CGEventGetIntegerValueField(event, kCGEventSourceUserData);
    if (userData == CYPHER_DC_SYNTHETIC_EVENT_TAG) {
        return event;
    }
    atomic_store(&g_input_time,clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
    atomic_fetch_add(&g_input_activity,1);
    if (type == kCGEventKeyUp && atomic_load(&g_keys_held)) atomic_fetch_sub(&g_keys_held,1);
    if (type != kCGEventKeyDown) return event;
    if (!CGEventGetIntegerValueField(event,kCGKeyboardEventAutorepeat)) atomic_fetch_add(&g_keys_held,1);

    // Physical kVK_Escape == 53 (0x35).
    int64_t keycode = CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
    if (keycode != 53) {
        return event;
    }

    bool expected = false;
    if (atomic_compare_exchange_strong(&state->fired, &expected, true)) {
        if (state->callback) {
            state->callback(state->ctx);
        }
    }
    return event;
}

static void *esc_monitor_thread_main(void *arg) {
    @autoreleasepool {
        EscMonitorState *state = (EscMonitorState *)arg;
        CFMachPortRef tap = CGEventTapCreate(
            kCGSessionEventTap,
            kCGHeadInsertEventTap,
            kCGEventTapOptionListenOnly,
            CGEventMaskBit(kCGEventKeyDown) | CGEventMaskBit(kCGEventKeyUp) |
            CGEventMaskBit(kCGEventFlagsChanged) | CGEventMaskBit(kCGEventMouseMoved) |
            CGEventMaskBit(kCGEventLeftMouseDown) | CGEventMaskBit(kCGEventLeftMouseUp) |
            CGEventMaskBit(kCGEventLeftMouseDragged) | CGEventMaskBit(kCGEventScrollWheel) |
            CGEventMaskBit(kCGEventRightMouseDown) | CGEventMaskBit(kCGEventRightMouseUp) |
            CGEventMaskBit(kCGEventRightMouseDragged) | CGEventMaskBit(kCGEventOtherMouseDown) |
            CGEventMaskBit(kCGEventOtherMouseUp) | CGEventMaskBit(kCGEventOtherMouseDragged),
            esc_event_tap_callback,
            state
        );
        if (!tap) {
            state->start_error = strdup("CGEventTapCreate failed (Accessibility permission may be missing)");
            esc_signal_ready(state, false);
            return NULL;
        }

        CFRunLoopSourceRef source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0);
        if (!source) {
            CFMachPortInvalidate(tap);
            CFRelease(tap);
            state->start_error = strdup("CFMachPortCreateRunLoopSource failed");
            esc_signal_ready(state, false);
            return NULL;
        }

        CFRunLoopRef rl = CFRunLoopGetCurrent();
        CFRetain(rl);

        os_unfair_lock_lock(&state->lock);
        state->run_loop = rl;
        state->tap = tap;
        state->source = source;
        os_unfair_lock_unlock(&state->lock);

        CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);

        bool enabled = CGEventTapIsEnabled(tap);
        if (!enabled) {
            state->start_error = strdup("Esc listener not enabled");
            atomic_store(&state->stopping, true);
        }
        if (enabled) {
            atomic_store(&g_keys_held,0);
            atomic_fetch_add(&g_esc_monitors,1);
        }
        esc_signal_ready(state, enabled);

        while (!atomic_load(&state->stopping)) {
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.25, false);
        }

        os_unfair_lock_lock(&state->lock);
        CFMachPortRef cleanupTap = state->tap;
        CFRunLoopSourceRef cleanupSource = state->source;
        CFRunLoopRef cleanupRl = state->run_loop;
        state->tap = NULL;
        state->source = NULL;
        state->run_loop = NULL;
        os_unfair_lock_unlock(&state->lock);

        if (cleanupTap) {
            CGEventTapEnable(cleanupTap, false);
            CFMachPortInvalidate(cleanupTap);
        }
        if (cleanupRl && cleanupSource) {
            CFRunLoopRemoveSource(cleanupRl, cleanupSource, kCFRunLoopCommonModes);
            CFRunLoopSourceInvalidate(cleanupSource);
        }
        if (cleanupSource) CFRelease(cleanupSource);
        if (cleanupTap) CFRelease(cleanupTap);
        if (enabled) atomic_fetch_sub(&g_esc_monitors,1);
        if (cleanupRl) CFRelease(cleanupRl);
        return NULL;
    }
}

CypherDcStatus cypher_dc_esc_monitor_start(
    CypherDcEscCallback callback,
    void *ctx,
    void **handle_out,
    char **err_out
) {
    @autoreleasepool {
        if (!handle_out) {
            set_error(err_out, @"handle_out is NULL");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        *handle_out = NULL;

        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is required for Esc monitor");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }

        EscMonitorState *state = (EscMonitorState *)calloc(1, sizeof(EscMonitorState));
        if (!state) {
            set_error(err_out, @"failed to allocate EscMonitorState");
            return CYPHER_DC_ERR_SYSTEM;
        }
        state->callback = callback;
        state->ctx = ctx;
        state->lock = OS_UNFAIR_LOCK_INIT;
        pthread_mutex_init(&state->ready_mu, NULL);
        pthread_cond_init(&state->ready_cv, NULL);
        state->ready = false;
        atomic_init(&state->stopping, false);
        atomic_init(&state->started_ok, false);
        atomic_init(&state->fired, false);

        int rc = pthread_create(&state->thread, NULL, esc_monitor_thread_main, state);
        if (rc != 0) {
            pthread_cond_destroy(&state->ready_cv);
            pthread_mutex_destroy(&state->ready_mu);
            free(state);
            set_error(err_out, @"pthread_create failed for Esc monitor");
            return CYPHER_DC_ERR_SYSTEM;
        }

        pthread_mutex_lock(&state->ready_mu);
        while (!state->ready) {
            pthread_cond_wait(&state->ready_cv, &state->ready_mu);
        }
        pthread_mutex_unlock(&state->ready_mu);

        if (!atomic_load(&state->started_ok)) {
            pthread_join(state->thread, NULL);
            NSString *msg = state->start_error
                ? [NSString stringWithUTF8String:state->start_error]
                : @"failed to start Esc CGEventTap";
            free(state->start_error);
            pthread_cond_destroy(&state->ready_cv);
            pthread_mutex_destroy(&state->ready_mu);
            free(state);
            set_error(err_out, msg);
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }

        *handle_out = state;
        return CYPHER_DC_OK;
    }
}

void cypher_dc_esc_monitor_stop(void *handle) {
    if (!handle) {
        return;
    }
    EscMonitorState *state = (EscMonitorState *)handle;
    atomic_store(&state->stopping, true);

    os_unfair_lock_lock(&state->lock);
    if (state->tap) {
        CGEventTapEnable(state->tap, false);
    }
    if (state->run_loop) {
        CFRunLoopStop(state->run_loop);
    }
    os_unfair_lock_unlock(&state->lock);

    pthread_join(state->thread, NULL);
    free(state->start_error);
    pthread_cond_destroy(&state->ready_cv);
    pthread_mutex_destroy(&state->ready_mu);
    free(state);
}

// ============================================================================
// Main-Queue-Safe Click-Through HUD NSPanel (Top-Center Capsule, Plan 1)
// ============================================================================

static const CGFloat kHudPillHeight = 34.0;
static const CGFloat kHudPillMinWidth = 240.0;
static const CGFloat kHudPillMaxWidth = 560.0;
static const CGFloat kHudTopMargin = 10.0;
static const CGFloat kHudLeftPad = 14.0;
static const CGFloat kHudRightPad = 12.0;
static const CGFloat kHudDotSize = 8.0;
static const CGFloat kHudSepWidth = 1.0;
static const CGFloat kHudSepHeight = 12.0;
static const CGFloat kHudEscCapHeight = 20.0;

static NSPanel *g_hud_panel = nil;
static NSView *g_hud_content_view = nil;
static CALayer *g_hud_dot_layer = nil;
static NSTextField *g_hud_brand_label = nil;
static CALayer *g_hud_sep_layer = nil;
static NSTextField *g_hud_action_label = nil;
static NSView *g_hud_esc_cap = nil;
static NSTextField *g_hud_esc_label = nil;
static NSTextField *g_hud_stop_label = nil;
static uint32_t g_hud_rendered_dot_mode = UINT32_MAX;

typedef struct {
    NSRect panel_frame;
    CGFloat middle_width;
} HudLayoutMetrics;

static HudLayoutMetrics hud_compute_layout(
    NSRect visible,
    CGFloat leftFixedW,
    CGFloat middleTextW,
    CGFloat rightFixedW
) {
    CGFloat screenCap = visible.size.width > 48.0 ? (visible.size.width - 48.0) : kHudPillMaxWidth;
    CGFloat maxW = fmax(kHudPillMinWidth, fmin(kHudPillMaxWidth, screenCap));
    CGFloat desiredW = leftFixedW + ceil(middleTextW) + rightFixedW;
    CGFloat pillW = fmin(fmax(desiredW, kHudPillMinWidth), maxW);
    CGFloat middleW = fmax(40.0, pillW - leftFixedW - rightFixedW);
    CGFloat x = visible.origin.x + floor((visible.size.width - pillW) / 2.0);
    CGFloat y = NSMaxY(visible) - kHudPillHeight - kHudTopMargin;
    HudLayoutMetrics out;
    out.panel_frame = NSMakeRect(x, y, pillW, kHudPillHeight);
    out.middle_width = middleW;
    return out;
}

static uint32_t hud_normalize_mode(uint32_t mode) {
    if (mode == CYPHER_DC_HUD_MODE_SYSTEM_INPUT || mode == CYPHER_DC_HUD_MODE_WAITING) {
        return mode;
    }
    return CYPHER_DC_HUD_MODE_BACKGROUND;
}

static void hud_apply_dot_style(uint32_t mode) {
    if (!g_hud_dot_layer) {
        return;
    }
    NSColor *dotColor = nil;
    CFTimeInterval pulseDuration = 0.0;
    double pulseMinOpacity = 1.0;
    switch (mode) {
        case CYPHER_DC_HUD_MODE_SYSTEM_INPUT:
            // Amber (#f59e0b), quicker pulse.
            dotColor = [NSColor colorWithCalibratedRed:0.961 green:0.620 blue:0.043 alpha:1.0];
            pulseDuration = 1.1;
            pulseMinOpacity = 0.35;
            break;
        case CYPHER_DC_HUD_MODE_WAITING:
            // Muted neutral gray (#a1a1aa), steady.
            dotColor = [NSColor colorWithCalibratedRed:0.631 green:0.631 blue:0.667 alpha:1.0];
            pulseDuration = 0.0;
            break;
        default:
            // Calm sky-blue (#38bdf8), gentle pulse.
            dotColor = [NSColor colorWithCalibratedRed:0.220 green:0.741 blue:0.973 alpha:1.0];
            pulseDuration = 1.6;
            pulseMinOpacity = 0.42;
            break;
    }
    g_hud_dot_layer.backgroundColor = [dotColor CGColor];

    BOOL needsAnimUpdate = (g_hud_rendered_dot_mode != mode) ||
        (pulseDuration > 0.0 && [g_hud_dot_layer animationForKey:@"cypherPulse"] == nil);
    if (!needsAnimUpdate) {
        return;
    }
    g_hud_rendered_dot_mode = mode;
    [g_hud_dot_layer removeAnimationForKey:@"cypherPulse"];
    g_hud_dot_layer.opacity = 1.0f;
    if (pulseDuration > 0.0) {
        CABasicAnimation *pulse = [CABasicAnimation animationWithKeyPath:@"opacity"];
        pulse.fromValue = @(1.0);
        pulse.toValue = @(pulseMinOpacity);
        pulse.duration = pulseDuration;
        pulse.autoreverses = YES;
        pulse.repeatCount = HUGE_VALF;
        pulse.timingFunction =
            [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseInEaseOut];
        [g_hud_dot_layer addAnimation:pulse forKey:@"cypherPulse"];
    }
}

static NSAttributedString *hud_build_action_attributed_string(
    uint32_t mode,
    NSString *actionText,
    NSString *targetApp
) {
    NSString *cleanText = [actionText stringByTrimmingCharactersInSet:
        [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    if (cleanText.length == 0) {
        if (mode == CYPHER_DC_HUD_MODE_SYSTEM_INPUT) {
            cleanText = hud_format_system_input_action(targetApp);
        } else if (mode == CYPHER_DC_HUD_MODE_WAITING) {
            cleanText = @"Waiting for you";
        } else {
            cleanText = @"Controlling desktop (background)";
        }
    }
    NSColor *baseColor = (mode == CYPHER_DC_HUD_MODE_SYSTEM_INPUT)
        ? [NSColor colorWithCalibratedRed:0.99 green:0.93 blue:0.82 alpha:0.95]
        : [NSColor colorWithCalibratedWhite:0.86 alpha:1.0];
    NSMutableAttributedString *attr = [[NSMutableAttributedString alloc]
        initWithString:cleanText
            attributes:@{
                NSFontAttributeName: [NSFont systemFontOfSize:12.5 weight:NSFontWeightRegular],
                NSForegroundColorAttributeName: baseColor,
            }];

    NSString *cleanApp = [targetApp stringByTrimmingCharactersInSet:
        [NSCharacterSet whitespaceAndNewlineCharacterSet]];
    if (cleanApp.length > 0) {
        NSRange appRange = [cleanText rangeOfString:cleanApp options:NSCaseInsensitiveSearch];
        if (appRange.location != NSNotFound) {
            [attr addAttributes:@{
                NSFontAttributeName: [NSFont systemFontOfSize:12.5 weight:NSFontWeightMedium],
                NSForegroundColorAttributeName: [NSColor colorWithCalibratedWhite:0.99 alpha:1.0],
            } range:appRange];
        }
    }

    NSRange bgRange = [cleanText rangeOfString:@" (background)" options:NSBackwardsSearch];
    if (bgRange.location != NSNotFound && NSMaxRange(bgRange) == cleanText.length) {
        [attr addAttributes:@{
            NSFontAttributeName: [NSFont systemFontOfSize:12.0 weight:NSFontWeightRegular],
            NSForegroundColorAttributeName: [NSColor colorWithCalibratedWhite:0.58 alpha:1.0],
        } range:bgRange];
    }
    return attr;
}

static void hud_show_on_main(uint32_t rawMode, NSString *actionText, NSString *targetApp) {
    if (NSApp == nil) {
        return;
    }

    uint32_t mode = hud_normalize_mode(rawMode);
    if (targetApp.length > 0) {
        hud_remember_target_app(targetApp);
    }

    if (!g_hud_panel) {
        NSRect initialRect = NSMakeRect(0, 0, 320.0, kHudPillHeight);
        NSPanel *panel = [[NSPanel alloc]
            initWithContentRect:initialRect
                      styleMask:(NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel)
                        backing:NSBackingStoreBuffered
                          defer:NO];
        // Keep default sharing type so the HUD pill remains visible over Apple Screen
        // Sharing (VNC); Cypher's own ScreenCaptureKit captures still exclude all windows
        // owned by exclude_pid, and hit_test skips g_hud_window_number.
        [panel setIgnoresMouseEvents:YES];
        [panel setFloatingPanel:YES];
        [panel setHidesOnDeactivate:NO];
        [panel setCanHide:NO];
        [panel setOpaque:NO];
        [panel setBackgroundColor:[NSColor clearColor]];
        [panel setHasShadow:YES];
        [panel setLevel:(NSStatusWindowLevel + 1)];
        [panel setCollectionBehavior:(NSWindowCollectionBehaviorCanJoinAllSpaces |
                                      NSWindowCollectionBehaviorFullScreenAuxiliary |
                                      NSWindowCollectionBehaviorStationary |
                                      NSWindowCollectionBehaviorIgnoresCycle)];

        NSView *content = [[NSView alloc] initWithFrame:initialRect];
        [content setWantsLayer:YES];
        content.layer.cornerRadius = kHudPillHeight / 2.0;
        content.layer.backgroundColor =
            [[NSColor colorWithCalibratedRed:0.071 green:0.075 blue:0.094 alpha:0.92] CGColor];
        content.layer.borderWidth = 1.0;
        content.layer.borderColor = [[NSColor colorWithCalibratedWhite:1.0 alpha:0.15] CGColor];

        CALayer *dot = [CALayer layer];
        dot.frame = CGRectMake(
            kHudLeftPad,
            floor((kHudPillHeight - kHudDotSize) / 2.0),
            kHudDotSize,
            kHudDotSize
        );
        dot.cornerRadius = kHudDotSize / 2.0;
        [content.layer addSublayer:dot];

        NSTextField *brand = [NSTextField labelWithString:@"Cypher"];
        [brand setFont:[NSFont systemFontOfSize:12.5 weight:NSFontWeightSemibold]];
        [brand setTextColor:[NSColor colorWithCalibratedWhite:0.98 alpha:1.0]];
        [brand setUsesSingleLineMode:YES];
        [brand setMaximumNumberOfLines:1];
        [brand sizeToFit];
        [content addSubview:brand];

        CALayer *sep = [CALayer layer];
        sep.backgroundColor = [[NSColor colorWithCalibratedWhite:1.0 alpha:0.14] CGColor];
        [content.layer addSublayer:sep];

        NSTextField *action = [NSTextField labelWithString:@""];
        [action setLineBreakMode:NSLineBreakByTruncatingTail];
        [action setUsesSingleLineMode:YES];
        [action setMaximumNumberOfLines:1];
        [content addSubview:action];

        NSView *escCap = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 30.0, kHudEscCapHeight)];
        [escCap setWantsLayer:YES];
        escCap.layer.cornerRadius = 5.0;
        escCap.layer.backgroundColor = [[NSColor colorWithCalibratedWhite:1.0 alpha:0.10] CGColor];
        escCap.layer.borderWidth = 1.0;
        escCap.layer.borderColor = [[NSColor colorWithCalibratedWhite:1.0 alpha:0.18] CGColor];

        NSTextField *escLabel = [NSTextField labelWithString:@"Esc"];
        [escLabel setFont:[NSFont systemFontOfSize:11.0 weight:NSFontWeightMedium]];
        [escLabel setTextColor:[NSColor colorWithCalibratedWhite:0.90 alpha:1.0]];
        [escLabel setUsesSingleLineMode:YES];
        [escLabel setMaximumNumberOfLines:1];
        [escLabel sizeToFit];
        [escCap addSubview:escLabel];
        [content addSubview:escCap];

        NSTextField *stopLabel = [NSTextField labelWithString:@"Stop"];
        [stopLabel setFont:[NSFont systemFontOfSize:11.5 weight:NSFontWeightRegular]];
        [stopLabel setTextColor:[NSColor colorWithCalibratedWhite:0.64 alpha:1.0]];
        [stopLabel setUsesSingleLineMode:YES];
        [stopLabel setMaximumNumberOfLines:1];
        [stopLabel sizeToFit];
        [content addSubview:stopLabel];

        [panel setContentView:content];
        g_hud_panel = panel;
        g_hud_content_view = content;
        g_hud_dot_layer = dot;
        g_hud_brand_label = brand;
        g_hud_sep_layer = sep;
        g_hud_action_label = action;
        g_hud_esc_cap = escCap;
        g_hud_esc_label = escLabel;
        g_hud_stop_label = stopLabel;
    }

    // Update border tint & dot semantic style.
    if (mode == CYPHER_DC_HUD_MODE_SYSTEM_INPUT) {
        g_hud_content_view.layer.borderColor =
            [[NSColor colorWithCalibratedRed:0.961 green:0.620 blue:0.043 alpha:0.45] CGColor];
    } else {
        g_hud_content_view.layer.borderColor =
            [[NSColor colorWithCalibratedWhite:1.0 alpha:0.15] CGColor];
    }
    hud_apply_dot_style(mode);

    NSAttributedString *actionAttr =
        hud_build_action_attributed_string(mode, actionText, targetApp);
    [g_hud_action_label setAttributedStringValue:actionAttr];

    CGFloat brandW = ceil(g_hud_brand_label.frame.size.width);
    CGFloat brandH = ceil(g_hud_brand_label.frame.size.height);
    CGFloat escTextW = ceil(g_hud_esc_label.frame.size.width);
    CGFloat escTextH = ceil(g_hud_esc_label.frame.size.height);
    CGFloat escCapW = escTextW + 10.0;
    CGFloat stopW = ceil(g_hud_stop_label.frame.size.width);
    CGFloat stopH = ceil(g_hud_stop_label.frame.size.height);

    // Fixed horizontal geometry: [14][dot 8][8][Cypher][10][sep 1][10][middle][12][Esc cap][5][Stop][12]
    CGFloat brandX = kHudLeftPad + kHudDotSize + 8.0;
    CGFloat sepX = brandX + brandW + 10.0;
    CGFloat middleX = sepX + kHudSepWidth + 10.0;
    CGFloat leftFixedW = middleX;
    CGFloat rightGroupW = escCapW + 5.0 + stopW;
    CGFloat rightFixedW = 12.0 + rightGroupW + kHudRightPad;

    CGFloat actionTextW = ceil(actionAttr.size.width) + 2.0;
    CGFloat actionH = fmax(17.0, ceil(actionAttr.size.height));

    NSScreen *screen = [NSScreen mainScreen] ?: [[NSScreen screens] firstObject];
    NSRect visible = screen ? screen.visibleFrame : NSMakeRect(0, 0, 1440, 900);
    HudLayoutMetrics layout = hud_compute_layout(visible, leftFixedW, actionTextW, rightFixedW);

    [g_hud_panel setFrame:layout.panel_frame display:YES];
    [g_hud_content_view setFrame:NSMakeRect(0, 0, layout.panel_frame.size.width, kHudPillHeight)];

    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    g_hud_dot_layer.frame = CGRectMake(
        kHudLeftPad,
        floor((kHudPillHeight - kHudDotSize) / 2.0),
        kHudDotSize,
        kHudDotSize
    );
    g_hud_sep_layer.frame = CGRectMake(
        sepX,
        floor((kHudPillHeight - kHudSepHeight) / 2.0),
        kHudSepWidth,
        kHudSepHeight
    );
    [CATransaction commit];

    [g_hud_brand_label setFrame:NSMakeRect(
        brandX,
        floor((kHudPillHeight - brandH) / 2.0),
        brandW,
        brandH
    )];
    [g_hud_action_label setFrame:NSMakeRect(
        middleX,
        floor((kHudPillHeight - actionH) / 2.0),
        layout.middle_width,
        actionH
    )];

    CGFloat escCapX = layout.panel_frame.size.width - kHudRightPad - rightGroupW;
    [g_hud_esc_cap setFrame:NSMakeRect(
        escCapX,
        floor((kHudPillHeight - kHudEscCapHeight) / 2.0),
        escCapW,
        kHudEscCapHeight
    )];
    [g_hud_esc_label setFrame:NSMakeRect(
        5.0,
        floor((kHudEscCapHeight - escTextH) / 2.0),
        escTextW,
        escTextH
    )];
    [g_hud_stop_label setFrame:NSMakeRect(
        escCapX + escCapW + 5.0,
        floor((kHudPillHeight - stopH) / 2.0),
        stopW,
        stopH
    )];

    [g_hud_panel setIgnoresMouseEvents:YES];
    [g_hud_panel orderFrontRegardless];

    atomic_store(&g_hud_current_mode, mode);
    if (mode == CYPHER_DC_HUD_MODE_SYSTEM_INPUT) {
        hud_record_system_app(targetApp);
    } else {
        hud_record_system_app(nil);
    }
    BOOL panelVisible = g_hud_panel != nil && g_hud_panel.visible;
    atomic_store(&g_hud_panel_visible, panelVisible);
    atomic_store(&g_system_notice_visible,
        panelVisible && mode == CYPHER_DC_HUD_MODE_SYSTEM_INPUT);

    NSInteger winNum = [g_hud_panel windowNumber];
    if (winNum > 0) {
        atomic_store(&g_hud_window_number, (uint32_t)winNum);
    }
}

void cypher_dc_hud_show(uint32_t mode, const char *action_text, const char *target_app) {
    @autoreleasepool {
        uint32_t normalized = hud_normalize_mode(mode);
        NSString *nsAction = action_text ? [NSString stringWithUTF8String:action_text] : @"";
        NSString *nsTargetApp = target_app ? [NSString stringWithUTF8String:target_app] : nil;

        if (nsTargetApp.length > 0) {
            hud_remember_target_app(nsTargetApp);
        }
        if (normalized != CYPHER_DC_HUD_MODE_SYSTEM_INPUT) {
            atomic_store(&g_system_notice_visible, false);
            hud_record_system_app(nil);
        }
        atomic_store(&g_hud_current_mode, normalized);
        if ([NSThread isMainThread]) {
            hud_show_on_main(normalized, nsAction, nsTargetApp);
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                hud_show_on_main(normalized, nsAction, nsTargetApp);
            });
        }
    }
}

void cypher_dc_hud_hide(void) {
    @autoreleasepool {
        sc_window_cache_clear();
        atomic_store(&g_hud_window_number, 0);
        atomic_store(&g_hud_panel_visible, false);
        atomic_store(&g_system_notice_visible, false);
        atomic_store(&g_hud_current_mode, CYPHER_DC_HUD_MODE_BACKGROUND);
        hud_clear_target_app();
        void (^hideBlock)(void) = ^{
            atomic_store(&g_hud_panel_visible, false);
            atomic_store(&g_system_notice_visible, false);
            atomic_store(&g_hud_current_mode, CYPHER_DC_HUD_MODE_BACKGROUND);
            g_hud_rendered_dot_mode = UINT32_MAX;
            [g_hud_dot_layer removeAllAnimations];
            [g_hud_panel orderOut:nil];
        };
        if ([NSThread isMainThread]) {
            hideBlock();
        } else {
            dispatch_async(dispatch_get_main_queue(), hideBlock);
        }
    }
}

bool cypher_dc_test_hud_contracts(void) {
    @autoreleasepool {
        // 1. Top-center positioning and width clamping on a 1440x900 screen.
        NSRect screen = NSMakeRect(0.0, 25.0, 1440.0, 850.0);
        HudLayoutMetrics normal = hud_compute_layout(screen, 100.0, 160.0, 90.0);
        if (fabs(normal.panel_frame.size.width - 350.0) > 0.5 ||
            fabs(normal.panel_frame.size.height - kHudPillHeight) > 0.5 ||
            fabs(normal.panel_frame.origin.x - 545.0) > 0.5 ||
            fabs(normal.panel_frame.origin.y - (875.0 - kHudPillHeight - kHudTopMargin)) > 0.5 ||
            fabs(normal.middle_width - 160.0) > 0.5) {
            return false;
        }

        // 2. Very short text clamps to minimum 240pt and stays centered.
        HudLayoutMetrics narrow = hud_compute_layout(screen, 90.0, 20.0, 80.0);
        if (fabs(narrow.panel_frame.size.width - kHudPillMinWidth) > 0.5 ||
            fabs(narrow.panel_frame.origin.x - floor((1440.0 - kHudPillMinWidth) / 2.0)) > 0.5) {
            return false;
        }

        // 3. Very long text clamps to 560pt; ONLY middle_width shrinks while left/right stay intact.
        HudLayoutMetrics wide = hud_compute_layout(screen, 100.0, 900.0, 90.0);
        if (fabs(wide.panel_frame.size.width - kHudPillMaxWidth) > 0.5 ||
            fabs(wide.middle_width - (kHudPillMaxWidth - 190.0)) > 0.5) {
            return false;
        }

        // 4. Narrow display clamps to screen width - 48pt.
        NSRect smallScreen = NSMakeRect(100.0, 0.0, 480.0, 600.0);
        HudLayoutMetrics tight = hud_compute_layout(smallScreen, 100.0, 500.0, 90.0);
        if (fabs(tight.panel_frame.size.width - 432.0) > 0.5 ||
            fabs(tight.panel_frame.origin.x - (100.0 + 24.0)) > 0.5) {
            return false;
        }

        // 5. Target app memory + system-input phrasing + app-change detection.
        hud_clear_target_app();
        if (hud_current_target_app() != nil) {
            return false;
        }
        if (![hud_format_system_input_action(nil) isEqualToString:@"Using mouse & keyboard"]) {
            return false;
        }
        hud_remember_target_app(@"  Maps  ");
        if (![hud_current_target_app() isEqualToString:@"Maps"]) {
            hud_clear_target_app();
            return false;
        }
        if (![hud_format_system_input_action(hud_current_target_app())
                isEqualToString:@"Using mouse & keyboard in Maps"]) {
            hud_clear_target_app();
            return false;
        }
        hud_record_system_app(@"Maps");
        if (!hud_system_app_matches(@"Maps") || hud_system_app_matches(@"Safari")) {
            hud_clear_target_app();
            return false;
        }

        // 6. Safety gate: switching out of SystemInput or calling hud_hide immediately clears notice,
        // while keeping g_hud_panel_visible true across ordinary Background text refreshes until hud_hide.
        atomic_store(&g_hud_current_mode, CYPHER_DC_HUD_MODE_SYSTEM_INPUT);
        atomic_store(&g_hud_panel_visible, true);
        atomic_store(&g_system_notice_visible, true);
        cypher_dc_hud_show(CYPHER_DC_HUD_MODE_BACKGROUND, "Reading Maps (background)", "Maps");
        if (atomic_load(&g_system_notice_visible) ||
            !atomic_load(&g_hud_panel_visible) ||
            atomic_load(&g_hud_current_mode) != CYPHER_DC_HUD_MODE_BACKGROUND) {
            hud_clear_target_app();
            return false;
        }
        atomic_store(&g_hud_current_mode, CYPHER_DC_HUD_MODE_SYSTEM_INPUT);
        atomic_store(&g_hud_panel_visible, true);
        atomic_store(&g_system_notice_visible, true);
        cypher_dc_hud_show(CYPHER_DC_HUD_MODE_WAITING, "Waiting for approval · Maps", "Maps");
        if (atomic_load(&g_system_notice_visible) ||
            atomic_load(&g_hud_current_mode) != CYPHER_DC_HUD_MODE_WAITING) {
            hud_clear_target_app();
            return false;
        }
        atomic_store(&g_hud_current_mode, CYPHER_DC_HUD_MODE_SYSTEM_INPUT);
        atomic_store(&g_hud_panel_visible, true);
        atomic_store(&g_system_notice_visible, true);
        cypher_dc_hud_hide();
        if (atomic_load(&g_system_notice_visible) ||
            atomic_load(&g_hud_panel_visible) ||
            atomic_load(&g_hud_current_mode) != CYPHER_DC_HUD_MODE_BACKGROUND ||
            hud_current_target_app() != nil) {
            return false;
        }

        // 7. Mode normalization rejects unknown mode integers safely to Background.
        if (hud_normalize_mode(99) != CYPHER_DC_HUD_MODE_BACKGROUND ||
            hud_normalize_mode(CYPHER_DC_HUD_MODE_SYSTEM_INPUT) != CYPHER_DC_HUD_MODE_SYSTEM_INPUT ||
            hud_normalize_mode(CYPHER_DC_HUD_MODE_WAITING) != CYPHER_DC_HUD_MODE_WAITING) {
            return false;
        }
        return true;
    }
}

// ============================================================================
// Main-Queue-Safe Click-Through Virtual Cursor & Action Feedback Overlay
// ============================================================================

static os_unfair_lock g_overlay_pos_lock = OS_UNFAIR_LOCK_INIT;
static bool g_overlay_has_pos = false;
static double g_overlay_last_x = 0.0;
static double g_overlay_last_y = 0.0;

static NSPanel *g_overlay_panel = nil;
static NSView *g_overlay_view = nil;
static CAShapeLayer *g_overlay_cursor_layer = nil;
static BOOL g_overlay_cursor_visible = NO;
static NSRect g_overlay_screen_frame = { { 0.0, 0.0 }, { 0.0, 0.0 } };
static uint64_t g_overlay_gen = 0;

static CGFloat primary_screen_height_for_cg(void) {
    NSArray<NSScreen *> *screens = [NSScreen screens];
    if (screens.count > 0) {
        return screens.firstObject.frame.size.height;
    }
    CGRect mainBounds = CGDisplayBounds(CGMainDisplayID());
    return mainBounds.size.height > 0.0 ? mainBounds.size.height : 900.0;
}

static NSPoint cg_point_to_appkit(double cgX, double cgY) {
    return NSMakePoint((CGFloat)cgX, primary_screen_height_for_cg() - (CGFloat)cgY);
}

static NSRect cg_rect_to_appkit(double cgX, double cgY, double cgW, double cgH) {
    return NSMakeRect(
        (CGFloat)cgX,
        primary_screen_height_for_cg() - (CGFloat)(cgY + cgH),
        (CGFloat)cgW,
        (CGFloat)cgH
    );
}

static NSScreen *screen_for_appkit_point(NSPoint pt) {
    for (NSScreen *screen in [NSScreen screens]) {
        if (NSPointInRect(pt, screen.frame)) {
            return screen;
        }
    }
    return [NSScreen mainScreen] ?: [[NSScreen screens] firstObject];
}

static CGPathRef create_virtual_cursor_path(void) {
    // Non-flipped CoreAnimation coordinates (+Y up): hotspot tip sits at (0, 0)
    // and the pointer body extends down-right (+X, -Y).
    CGMutablePathRef path = CGPathCreateMutable();
    CGPathMoveToPoint(path, NULL, 0.0, 0.0);
    CGPathAddLineToPoint(path, NULL, 0.0, -19.5);
    CGPathAddLineToPoint(path, NULL, 5.0, -15.0);
    CGPathAddLineToPoint(path, NULL, 8.6, -22.8);
    CGPathAddLineToPoint(path, NULL, 11.8, -21.2);
    CGPathAddLineToPoint(path, NULL, 8.2, -13.6);
    CGPathAddLineToPoint(path, NULL, 14.6, -13.6);
    CGPathCloseSubpath(path);
    return path;
}

static BOOL ensure_overlay_panel_for_screen(NSScreen *screen, BOOL *switched_screen_out) {
    if (switched_screen_out) {
        *switched_screen_out = NO;
    }
    if (NSApp == nil || !screen) {
        return NO;
    }

    NSRect frame = screen.frame;
    if (!g_overlay_panel) {
        NSPanel *panel = [[NSPanel alloc]
            initWithContentRect:frame
                      styleMask:(NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel)
                        backing:NSBackingStoreBuffered
                          defer:NO];
        // Visible over Apple Screen Sharing; excluded from Cypher's own screenshots via
        // SCContentFilter exclude_pid and skipped by cypher_dc_hit_test.
        [panel setIgnoresMouseEvents:YES];
        [panel setFloatingPanel:YES];
        [panel setHidesOnDeactivate:NO];
        [panel setCanHide:NO];
        [panel setOpaque:NO];
        [panel setBackgroundColor:[NSColor clearColor]];
        [panel setHasShadow:NO];
        [panel setLevel:NSStatusWindowLevel];
        [panel setCollectionBehavior:(NSWindowCollectionBehaviorCanJoinAllSpaces |
                                      NSWindowCollectionBehaviorFullScreenAuxiliary |
                                      NSWindowCollectionBehaviorStationary |
                                      NSWindowCollectionBehaviorIgnoresCycle)];

        NSView *view = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, frame.size.width, frame.size.height)];
        [view setWantsLayer:YES];
        view.layer.backgroundColor = [[NSColor clearColor] CGColor];

        CAShapeLayer *cursor = [CAShapeLayer layer];
        CGPathRef path = create_virtual_cursor_path();
        cursor.path = path;
        CGPathRelease(path);
        cursor.fillColor = [[NSColor colorWithCalibratedRed:0.14 green:0.65 blue:0.98 alpha:0.94] CGColor];
        cursor.strokeColor = [[NSColor colorWithCalibratedWhite:1.0 alpha:0.96] CGColor];
        cursor.lineWidth = 1.6;
        cursor.lineJoin = kCALineJoinRound;
        cursor.shadowColor = [[NSColor blackColor] CGColor];
        cursor.shadowOpacity = 0.38f;
        cursor.shadowRadius = 4.0;
        cursor.shadowOffset = CGSizeMake(0.0, -2.0);
        cursor.zPosition = 100.0;
        cursor.hidden = YES;
        [view.layer addSublayer:cursor];

        [panel setContentView:view];
        g_overlay_panel = panel;
        g_overlay_view = view;
        g_overlay_cursor_layer = cursor;
        g_overlay_screen_frame = frame;
        if (switched_screen_out) {
            *switched_screen_out = YES;
        }
    } else if (!NSEqualRects(g_overlay_screen_frame, frame)) {
        [g_overlay_panel setFrame:frame display:NO];
        [g_overlay_view setFrame:NSMakeRect(0, 0, frame.size.width, frame.size.height)];
        g_overlay_screen_frame = frame;
        if (switched_screen_out) {
            *switched_screen_out = YES;
        }
    }

    [g_overlay_panel setIgnoresMouseEvents:YES];
    [g_overlay_panel orderFrontRegardless];

    NSInteger winNum = [g_overlay_panel windowNumber];
    if (winNum > 0) {
        atomic_store(&g_overlay_window_number, (uint32_t)winNum);
    }
    return YES;
}

static void overlay_move_on_main(double cgX, double cgY, uint32_t durationMs) {
    if (NSApp == nil) {
        return;
    }
    NSPoint appPt = cg_point_to_appkit(cgX, cgY);
    NSScreen *screen = screen_for_appkit_point(appPt);
    BOOL switchedScreen = NO;
    if (!ensure_overlay_panel_for_screen(screen, &switchedScreen)) {
        return;
    }

    CGPoint localPt = CGPointMake(
        appPt.x - g_overlay_screen_frame.origin.x,
        appPt.y - g_overlay_screen_frame.origin.y
    );

    if (!g_overlay_cursor_visible || switchedScreen || durationMs == 0) {
        [CATransaction begin];
        [CATransaction setDisableActions:YES];
        [g_overlay_cursor_layer removeAnimationForKey:@"cypherMove"];
        g_overlay_cursor_layer.position = localPt;
        g_overlay_cursor_layer.hidden = NO;
        g_overlay_cursor_layer.opacity = 1.0f;
        [CATransaction commit];

        if (!g_overlay_cursor_visible) {
            CABasicAnimation *fade = [CABasicAnimation animationWithKeyPath:@"opacity"];
            fade.fromValue = @(0.0);
            fade.toValue = @(1.0);
            fade.duration = 0.08;
            [g_overlay_cursor_layer addAnimation:fade forKey:@"cypherFadeIn"];
            g_overlay_cursor_visible = YES;
        }
        return;
    }

    CALayer *pres = g_overlay_cursor_layer.presentationLayer;
    CGPoint fromPt = pres ? pres.position : g_overlay_cursor_layer.position;
    double dur = (double)durationMs / 1000.0;
    if (dur < 0.06) dur = 0.06;
    if (dur > 0.16) dur = 0.16;

    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    g_overlay_cursor_layer.hidden = NO;
    g_overlay_cursor_layer.opacity = 1.0f;
    g_overlay_cursor_layer.position = localPt;
    [CATransaction commit];

    CABasicAnimation *move = [CABasicAnimation animationWithKeyPath:@"position"];
    move.fromValue = [NSValue valueWithPoint:NSMakePoint(fromPt.x, fromPt.y)];
    move.toValue = [NSValue valueWithPoint:NSMakePoint(localPt.x, localPt.y)];
    move.duration = dur;
    move.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseOut];
    [g_overlay_cursor_layer addAnimation:move forKey:@"cypherMove"];
}

static void overlay_spawn_ring_on_main(
    CGPoint localPt,
    CGFloat radius,
    double duration,
    double delaySec,
    float startOpacity
) {
    if (!g_overlay_view.layer) {
        return;
    }
    uint64_t gen = g_overlay_gen;
    void (^emitRing)(void) = ^{
        if (gen != g_overlay_gen || !g_overlay_view.layer) {
            return;
        }
        CAShapeLayer *ring = [CAShapeLayer layer];
        CGRect rect = CGRectMake(-radius, -radius, radius * 2.0, radius * 2.0);
        CGPathRef circle = CGPathCreateWithEllipseInRect(rect, NULL);
        ring.path = circle;
        CGPathRelease(circle);
        ring.position = localPt;
        ring.fillColor = [[NSColor colorWithCalibratedRed:0.14 green:0.65 blue:0.98 alpha:0.14] CGColor];
        ring.strokeColor = [[NSColor colorWithCalibratedRed:0.22 green:0.74 blue:0.99 alpha:0.95] CGColor];
        ring.lineWidth = 2.0;
        ring.zPosition = 50.0;
        ring.opacity = 0.0f;
        [g_overlay_view.layer addSublayer:ring];

        CABasicAnimation *scale = [CABasicAnimation animationWithKeyPath:@"transform.scale"];
        scale.fromValue = @(0.32);
        scale.toValue = @(1.42);
        scale.duration = duration;
        scale.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseOut];

        CABasicAnimation *fade = [CABasicAnimation animationWithKeyPath:@"opacity"];
        fade.fromValue = @(startOpacity);
        fade.toValue = @(0.0);
        fade.duration = duration;
        fade.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseOut];

        CAAnimationGroup *group = [CAAnimationGroup animation];
        group.animations = @[scale, fade];
        group.duration = duration;
        group.fillMode = kCAFillModeForwards;
        group.removedOnCompletion = NO;
        [ring addAnimation:group forKey:@"cypherRipple"];

        dispatch_after(
            dispatch_time(DISPATCH_TIME_NOW, (int64_t)((duration + 0.05) * (double)NSEC_PER_SEC)),
            dispatch_get_main_queue(),
            ^{
                [ring removeFromSuperlayer];
            }
        );
    };

    if (delaySec > 0.0) {
        dispatch_after(
            dispatch_time(DISPATCH_TIME_NOW, (int64_t)(delaySec * (double)NSEC_PER_SEC)),
            dispatch_get_main_queue(),
            emitRing
        );
    } else {
        emitRing();
    }
}

static void overlay_click_ripple_on_main(double cgX, double cgY, uint32_t clicks) {
    if (NSApp == nil) {
        return;
    }
    NSPoint appPt = cg_point_to_appkit(cgX, cgY);
    NSScreen *screen = screen_for_appkit_point(appPt);
    if (!ensure_overlay_panel_for_screen(screen, NULL)) {
        return;
    }
    CGPoint localPt = CGPointMake(
        appPt.x - g_overlay_screen_frame.origin.x,
        appPt.y - g_overlay_screen_frame.origin.y
    );

    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    g_overlay_cursor_layer.position = localPt;
    g_overlay_cursor_layer.hidden = NO;
    g_overlay_cursor_layer.opacity = 1.0f;
    g_overlay_cursor_visible = YES;
    [CATransaction commit];

    overlay_spawn_ring_on_main(localPt, 18.0, 0.26, 0.0, 0.90f);
    if (clicks >= 2) {
        overlay_spawn_ring_on_main(localPt, 22.0, 0.28, 0.065, 0.78f);
    }
}

static void overlay_scroll_pulse_on_main(double cgX, double cgY) {
    if (NSApp == nil) {
        return;
    }
    overlay_move_on_main(cgX, cgY, 90);
    NSPoint appPt = cg_point_to_appkit(cgX, cgY);
    CGPoint localPt = CGPointMake(
        appPt.x - g_overlay_screen_frame.origin.x,
        appPt.y - g_overlay_screen_frame.origin.y
    );
    overlay_spawn_ring_on_main(localPt, 14.0, 0.22, 0.0, 0.65f);
}

static void overlay_highlight_rect_on_main(double cgX, double cgY, double cgW, double cgH) {
    if (NSApp == nil || !isfinite(cgX) || !isfinite(cgY) || !isfinite(cgW) || !isfinite(cgH) ||
        cgW <= 0.0 || cgH <= 0.0) {
        return;
    }
    NSRect appRect = cg_rect_to_appkit(cgX, cgY, cgW, cgH);
    NSPoint center = NSMakePoint(NSMidX(appRect), NSMidY(appRect));
    NSScreen *screen = screen_for_appkit_point(center);
    if (!ensure_overlay_panel_for_screen(screen, NULL)) {
        return;
    }

    // Move the ghost cursor softly to the element's center as well.
    overlay_move_on_main(cgX + cgW * 0.5, cgY + cgH * 0.5, 95);

    CGRect localRect = CGRectMake(
        appRect.origin.x - g_overlay_screen_frame.origin.x,
        appRect.origin.y - g_overlay_screen_frame.origin.y,
        appRect.size.width,
        appRect.size.height
    );
    CAShapeLayer *highlight = [CAShapeLayer layer];
    CGFloat radius = fmin(6.0, fmin(localRect.size.width, localRect.size.height) * 0.25);
    CGPathRef rounded = CGPathCreateWithRoundedRect(localRect, radius, radius, NULL);
    highlight.path = rounded;
    CGPathRelease(rounded);
    highlight.fillColor = [[NSColor colorWithCalibratedRed:0.14 green:0.65 blue:0.98 alpha:0.14] CGColor];
    highlight.strokeColor = [[NSColor colorWithCalibratedRed:0.22 green:0.74 blue:0.99 alpha:0.88] CGColor];
    highlight.lineWidth = 2.0;
    highlight.zPosition = 40.0;
    highlight.opacity = 0.0f;
    [g_overlay_view.layer addSublayer:highlight];

    CABasicAnimation *fade = [CABasicAnimation animationWithKeyPath:@"opacity"];
    fade.fromValue = @(1.0);
    fade.toValue = @(0.0);
    fade.duration = 0.34;
    fade.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseOut];
    fade.fillMode = kCAFillModeForwards;
    fade.removedOnCompletion = NO;
    [highlight addAnimation:fade forKey:@"cypherHighlight"];

    dispatch_after(
        dispatch_time(DISPATCH_TIME_NOW, (int64_t)(0.38 * (double)NSEC_PER_SEC)),
        dispatch_get_main_queue(),
        ^{
            [highlight removeFromSuperlayer];
        }
    );
}

bool cypher_dc_overlay_move(double x, double y, uint32_t duration_ms) {
    @autoreleasepool {
        if (!isfinite(x) || !isfinite(y)) {
            return false;
        }
        bool significantHop = false;
        os_unfair_lock_lock(&g_overlay_pos_lock);
        if (!g_overlay_has_pos) {
            significantHop = true;
        } else {
            double dx = x - g_overlay_last_x;
            double dy = y - g_overlay_last_y;
            significantHop = (dx * dx + dy * dy) >= 64.0; // >= 8pt
        }
        g_overlay_has_pos = true;
        g_overlay_last_x = x;
        g_overlay_last_y = y;
        os_unfair_lock_unlock(&g_overlay_pos_lock);

        if ([NSThread isMainThread]) {
            overlay_move_on_main(x, y, duration_ms);
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                overlay_move_on_main(x, y, duration_ms);
            });
        }
        return significantHop;
    }
}

void cypher_dc_overlay_set_pos(double x, double y) {
    @autoreleasepool {
        if (!isfinite(x) || !isfinite(y)) {
            return;
        }
        os_unfair_lock_lock(&g_overlay_pos_lock);
        g_overlay_has_pos = true;
        g_overlay_last_x = x;
        g_overlay_last_y = y;
        os_unfair_lock_unlock(&g_overlay_pos_lock);

        if ([NSThread isMainThread]) {
            overlay_move_on_main(x, y, 0);
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                overlay_move_on_main(x, y, 0);
            });
        }
    }
}

void cypher_dc_overlay_click_ripple(double x, double y, uint32_t clicks) {
    @autoreleasepool {
        if (!isfinite(x) || !isfinite(y)) {
            return;
        }
        os_unfair_lock_lock(&g_overlay_pos_lock);
        g_overlay_has_pos = true;
        g_overlay_last_x = x;
        g_overlay_last_y = y;
        os_unfair_lock_unlock(&g_overlay_pos_lock);

        if ([NSThread isMainThread]) {
            overlay_click_ripple_on_main(x, y, clicks);
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                overlay_click_ripple_on_main(x, y, clicks);
            });
        }
    }
}

void cypher_dc_overlay_scroll_pulse(double x, double y, int32_t delta_x, int32_t delta_y) {
    (void)delta_x;
    (void)delta_y;
    @autoreleasepool {
        if (!isfinite(x) || !isfinite(y)) {
            return;
        }
        os_unfair_lock_lock(&g_overlay_pos_lock);
        g_overlay_has_pos = true;
        g_overlay_last_x = x;
        g_overlay_last_y = y;
        os_unfair_lock_unlock(&g_overlay_pos_lock);

        if ([NSThread isMainThread]) {
            overlay_scroll_pulse_on_main(x, y);
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                overlay_scroll_pulse_on_main(x, y);
            });
        }
    }
}

void cypher_dc_overlay_highlight_rect(double x, double y, double w, double h) {
    @autoreleasepool {
        if (!isfinite(x) || !isfinite(y) || !isfinite(w) || !isfinite(h) ||
            w <= 0.0 || h <= 0.0) {
            return;
        }
        os_unfair_lock_lock(&g_overlay_pos_lock);
        g_overlay_has_pos = true;
        g_overlay_last_x = x + w * 0.5;
        g_overlay_last_y = y + h * 0.5;
        os_unfair_lock_unlock(&g_overlay_pos_lock);

        if ([NSThread isMainThread]) {
            overlay_highlight_rect_on_main(x, y, w, h);
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                overlay_highlight_rect_on_main(x, y, w, h);
            });
        }
    }
}

void cypher_dc_overlay_hide(void) {
    @autoreleasepool {
        atomic_store(&g_overlay_window_number, 0);
        os_unfair_lock_lock(&g_overlay_pos_lock);
        g_overlay_has_pos = false;
        os_unfair_lock_unlock(&g_overlay_pos_lock);

        void (^hideBlock)(void) = ^{
            g_overlay_gen += 1;
            g_overlay_cursor_visible = NO;
            if (g_overlay_view.layer) {
                NSArray<CALayer *> *subs = [g_overlay_view.layer.sublayers copy];
                for (CALayer *sub in subs) {
                    if (sub != g_overlay_cursor_layer) {
                        [sub removeAllAnimations];
                        [sub removeFromSuperlayer];
                    }
                }
            }
            if (g_overlay_cursor_layer) {
                [CATransaction begin];
                [CATransaction setDisableActions:YES];
                [g_overlay_cursor_layer removeAllAnimations];
                g_overlay_cursor_layer.hidden = YES;
                [CATransaction commit];
            }
            [g_overlay_panel orderOut:nil];
        };
        if ([NSThread isMainThread]) {
            hideBlock();
        } else {
            dispatch_async(dispatch_get_main_queue(), hideBlock);
        }
    }
}

// Lightweight O(1) read-only capability probe (replaces 400-node scan_receivers).
// Kept outside CYPHER_DC_NO_SYSTEM_INPUT because it never activates apps or posts input.
// Returns:  0 = background PID delivery is suitable,
//           1 = needs foreground/system input (Chromium/Electron or embedded/WebArea),
//          -1 = refused for a real safety violation (blocked app, self-PID, AXSecureTextField,
//               point outside window, or active permission/auth decision surface).
int32_t cypher_dc_system_plan(double x, double y, const char *const *deny, size_t count) {
    @autoreleasepool {
        pid_t pid = op.target.pid;
        CGWindowID wid = op.target.window_id;
        NSSet<NSString *> *blocked = build_blocked_set(deny, count);
        BOOL isEmbedded = NO;
        CypherDcStatus status = verify_target_point_safety(
            pid, wid, CGPointMake(x, y), (uint32_t)getpid(), blocked, NULL, &isEmbedded, NULL);
        if (status != CYPHER_DC_OK) {
            return -1;
        }
        if (is_chromium_family_bundle(bundle_id_for_pid(pid)) || isEmbedded) {
            return 1;
        }
        return 0;
    }
}

#ifndef CYPHER_DC_NO_SYSTEM_INPUT
#include "system.inc"
#endif
