#import "bridge.h"

#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <CoreFoundation/CoreFoundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

#import <math.h>
#import <os/lock.h>
#import <pthread.h>
#import <stdatomic.h>
#import <stdlib.h>
#import <string.h>
#import <unistd.h>

// Private-but-standard ApplicationServices symbol mapping an AXUIElement window to its CGWindowID.
// Weak-imported so we cleanly fall back to bounds/title matching if ever unavailable.
extern AXError _AXUIElementGetWindow(AXUIElementRef element, CGWindowID *out)
    __attribute__((weak_import));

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
        set_error(err_out, error.localizedDescription ?: @"failed to serialize JSON");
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

static NSDictionary *window_dict_from_cg_info(
    NSDictionary *info,
    pid_t frontmost_pid,
    BOOL *seen_frontmost_normal
) {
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

    BOOL isFocused = NO;
    if (frontmost_pid > 0 && pid == frontmost_pid && layer == 0 && seen_frontmost_normal && !*seen_frontmost_normal) {
        isFocused = YES;
        *seen_frontmost_normal = YES;
    }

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
        @"isOnScreen": @(YES),
        @"isFocused": @(isFocused),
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

static os_unfair_lock g_ax_lock = OS_UNFAIR_LOCK_INIT;
static uint64_t g_ax_generation = 0;
static NSMutableDictionary<NSNumber *, id> *g_ax_elements = nil;

static void ax_store_reset(uint64_t generation, NSMutableDictionary<NSNumber *, id> *elements) {
    os_unfair_lock_lock(&g_ax_lock);
    g_ax_generation = generation;
    g_ax_elements = elements;
    os_unfair_lock_unlock(&g_ax_lock);
}

void cypher_dc_ax_clear_refs(void) {
    os_unfair_lock_lock(&g_ax_lock);
    g_ax_generation = 0;
    [g_ax_elements removeAllObjects];
    g_ax_elements = nil;
    os_unfair_lock_unlock(&g_ax_lock);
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

CypherDcStatus cypher_dc_open_system_settings(int32_t pane, char **err_out) {
    @autoreleasepool {
        NSString *urlString = nil;
        if (pane == CYPHER_DC_PANE_ACCESSIBILITY) {
            if (!AXIsProcessTrusted()) {
                NSDictionary *opts = @{ (__bridge id)kAXTrustedCheckOptionPrompt: @YES };
                (void)AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)opts);
            }
            urlString = @"x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
        } else if (pane == CYPHER_DC_PANE_SCREEN_RECORDING) {
            if (!CGPreflightScreenCaptureAccess()) {
                (void)CGRequestScreenCaptureAccess();
                if (@available(macOS 14.0, *)) {
                    if ([SCShareableContent class] != nil) {
                        [SCShareableContent
                            getShareableContentExcludingDesktopWindows:YES
                                                   onScreenWindowsOnly:YES
                                                     completionHandler:^(SCShareableContent *content,
                                                                         NSError *error) {
                                                         (void)content;
                                                         (void)error;
                                                     }];
                    }
                }
            }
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

        NSRunningApplication *frontmost = [[NSWorkspace sharedWorkspace] frontmostApplication];
        pid_t frontmostPid = frontmost ? frontmost.processIdentifier : 0;
        BOOL seenFrontmost = NO;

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
            NSDictionary *entry = window_dict_from_cg_info(info, frontmostPid, &seenFrontmost);
            if (entry) {
                [result addObject:entry];
            }
        }
        return serialize_json(result, json_out, err_out);
    }
}

static AXUIElementRef copy_ax_window_for_cg_window(
    pid_t pid,
    CGWindowID targetWindowId,
    CGRect targetBounds,
    NSString *targetTitle
) {
    AXUIElementRef appElem = AXUIElementCreateApplication(pid);
    if (!appElem) {
        return NULL;
    }

    CFTypeRef windowsRef = NULL;
    AXError err = AXUIElementCopyAttributeValue(appElem, kAXWindowsAttribute, &windowsRef);
    CFRelease(appElem);
    if (err != kAXErrorSuccess || !windowsRef) {
        return NULL;
    }
    if (CFGetTypeID(windowsRef) != CFArrayGetTypeID()) {
        CFRelease(windowsRef);
        return NULL;
    }

    CFArrayRef axWindows = (CFArrayRef)windowsRef;
    CFIndex count = CFArrayGetCount(axWindows);
    AXUIElementRef bestMatch = NULL;

    for (CFIndex i = 0; i < count; i++) {
        AXUIElementRef candidate = (AXUIElementRef)CFArrayGetValueAtIndex(axWindows, i);
        if (!candidate) {
            continue;
        }
        if (_AXUIElementGetWindow != NULL) {
            CGWindowID candidateWid = 0;
            if (_AXUIElementGetWindow(candidate, &candidateWid) == kAXErrorSuccess &&
                candidateWid == targetWindowId) {
                bestMatch = (AXUIElementRef)CFRetain(candidate);
                break;
            }
        }
    }

    if (!bestMatch && count > 0) {
        // Fallback: match by bounds / title if _AXUIElementGetWindow didn't match.
        for (CFIndex i = 0; i < count; i++) {
            AXUIElementRef candidate = (AXUIElementRef)CFArrayGetValueAtIndex(axWindows, i);
            CFTypeRef posRef = NULL;
            CFTypeRef sizeRef = NULL;
            CGPoint pos = CGPointZero;
            CGSize sz = CGSizeZero;
            BOOL hasPos = (AXUIElementCopyAttributeValue(candidate, kAXPositionAttribute, &posRef) == kAXErrorSuccess &&
                           posRef && AXValueGetValue((AXValueRef)posRef, kAXValueTypeCGPoint, &pos));
            BOOL hasSize = (AXUIElementCopyAttributeValue(candidate, kAXSizeAttribute, &sizeRef) == kAXErrorSuccess &&
                            sizeRef && AXValueGetValue((AXValueRef)sizeRef, kAXValueTypeCGSize, &sz));
            if (posRef) CFRelease(posRef);
            if (sizeRef) CFRelease(sizeRef);

            if (hasPos && hasSize &&
                fabs(pos.x - targetBounds.origin.x) <= 2.0 &&
                fabs(pos.y - targetBounds.origin.y) <= 2.0 &&
                fabs(sz.width - targetBounds.size.width) <= 2.0 &&
                fabs(sz.height - targetBounds.size.height) <= 2.0) {
                bestMatch = (AXUIElementRef)CFRetain(candidate);
                break;
            }

            if (targetTitle.length > 0) {
                CFTypeRef titleRef = NULL;
                if (AXUIElementCopyAttributeValue(candidate, kAXTitleAttribute, &titleRef) == kAXErrorSuccess &&
                    titleRef && CFGetTypeID(titleRef) == CFStringGetTypeID()) {
                    NSString *axTitle = (__bridge NSString *)titleRef;
                    if ([axTitle isEqualToString:targetTitle]) {
                        bestMatch = (AXUIElementRef)CFRetain(candidate);
                        CFRelease(titleRef);
                        break;
                    }
                }
                if (titleRef) CFRelease(titleRef);
            }
        }
    }

    if (!bestMatch && count > 0) {
        bestMatch = (AXUIElementRef)CFRetain(CFArrayGetValueAtIndex(axWindows, 0));
    }

    CFRelease(windowsRef);
    return bestMatch;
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
            kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID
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

        if (@available(macOS 14.0, *)) {
            [app activateWithOptions:0];
        } else {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
            [app activateWithOptions:NSApplicationActivateIgnoringOtherApps];
#pragma clang diagnostic pop
        }

        if (AXIsProcessTrusted()) {
            CGRect bounds = CGRectZero;
            NSDictionary *boundsDict = found[(__bridge NSString *)kCGWindowBounds];
            if (boundsDict) {
                CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)boundsDict, &bounds);
            }
            NSString *title = found[(__bridge NSString *)kCGWindowName];
            AXUIElementRef axWin = copy_ax_window_for_cg_window(pid, (CGWindowID)window_id, bounds, title);
            if (axWin) {
                AXUIElementSetAttributeValue(axWin, kAXMainAttribute, kCFBooleanTrue);
                AXUIElementPerformAction(axWin, kAXRaiseAction);
                CFRelease(axWin);
            }
        }

        BOOL seen = NO;
        NSMutableDictionary *entry = [window_dict_from_cg_info(found, pid, &seen) mutableCopy];
        if (!entry) {
            set_error(err_out, @"target window has invalid geometry");
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        entry[@"isFocused"] = @(YES);
        return serialize_json(entry, json_out, err_out);
    }
}

CypherDcStatus cypher_dc_frontmost_app(
    uint32_t *pid_out,
    char **bundle_id_out,
    char **app_name_out,
    char **err_out
) {
    @autoreleasepool {
        NSRunningApplication *app = [[NSWorkspace sharedWorkspace] frontmostApplication];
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
// Pre-click Top-Window Hit-Test
// ============================================================================

CypherDcStatus cypher_dc_hit_test(
    double x,
    double y,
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
        CGPoint pt = CGPointMake(x, y);

        // Walk front-to-back across all layers >= 0 (including SecurityAgent sheets on
        // elevated layers) while skipping only desktop elements (layer < 0), invisible
        // windows (alpha <= 0), and our own click-through HUD pill.
        for (NSDictionary *info in windows) {
            NSNumber *layerNum = info[(__bridge NSString *)kCGWindowLayer];
            int layer = layerNum ? [layerNum intValue] : 0;
            if (layer < 0) {
                continue;
            }
            NSNumber *widNum = info[(__bridge NSString *)kCGWindowNumber];
            uint32_t wid = widNum ? [widNum unsignedIntValue] : 0;
            if (hudWinNum != 0 && wid == hudWinNum) {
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
                BOOL seen = NO;
                NSDictionary *winJson = window_dict_from_cg_info(info, 0, &seen);
                if (winJson) {
                    return serialize_json(@{@"hit": @(YES), @"window": winJson}, json_out, err_out);
                }
            }
        }

        return serialize_json(@{@"hit": @(NO)}, json_out, err_out);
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
    uint32_t max_depth;
    uint32_t max_nodes;
    uint32_t visited;
    uint64_t next_token;
    __unsafe_unretained NSMutableDictionary<NSNumber *, id> *elements;
} AxWalkCtx;

static NSDictionary *walk_ax_element(AXUIElementRef elem, uint32_t depth, AxWalkCtx *ctx) {
    if (!elem || ctx->visited >= ctx->max_nodes) {
        return nil;
    }
    ctx->visited += 1;
    uint64_t token = ctx->next_token++;
    ctx->elements[@(token)] = (__bridge id)elem;

    NSString *role = copy_ax_string_attr(elem, kAXRoleAttribute) ?: @"AXUnknown";
    NSString *subrole = copy_ax_string_attr(elem, kAXSubroleAttribute);
    NSString *title = copy_ax_string_attr(elem, kAXTitleAttribute);
    NSString *label = copy_ax_string_attr(elem, kAXDescriptionAttribute);
    BOOL isSecure = ([role isEqualToString:@"AXSecureTextField"] ||
                     [subrole isEqualToString:@"AXSecureTextField"]);
    NSString *value = isSecure ? nil : copy_ax_string_attr(elem, kAXValueAttribute);
    BOOL enabled = copy_ax_bool_attr(elem, kAXEnabledAttribute, YES);
    BOOL focused = copy_ax_bool_attr(elem, kAXFocusedAttribute, NO);
    NSDictionary *bounds = copy_ax_bounds(elem);
    NSArray<NSString *> *actions = copy_ax_actions(elem);

    NSMutableArray *children = [NSMutableArray array];
    if (depth < ctx->max_depth && ctx->visited < ctx->max_nodes) {
        CFTypeRef childrenRef = NULL;
        if (AXUIElementCopyAttributeValue(elem, kAXChildrenAttribute, &childrenRef) == kAXErrorSuccess &&
            childrenRef && CFGetTypeID(childrenRef) == CFArrayGetTypeID()) {
            CFArrayRef arr = (CFArrayRef)childrenRef;
            CFIndex count = CFArrayGetCount(arr);
            for (CFIndex i = 0; i < count && ctx->visited < ctx->max_nodes; i++) {
                AXUIElementRef child = (AXUIElementRef)CFArrayGetValueAtIndex(arr, i);
                if (child && CFGetTypeID(child) == AXUIElementGetTypeID()) {
                    NSDictionary *childNode = walk_ax_element(child, depth + 1, ctx);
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
        @"enabled": @(enabled),
        @"focused": @(focused),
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
            kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID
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
        AxWalkCtx ctx = {
            .max_depth = max_depth,
            .max_nodes = rawLimit,
            .visited = 0,
            .next_token = 1,
            .elements = elements,
        };
        NSDictionary *rootNode = walk_ax_element(axWin, 0, &ctx);
        CFRelease(axWin);

        if (!rootNode) {
            set_error(err_out, @"failed to read AX hierarchy");
            return CYPHER_DC_ERR_SYSTEM;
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

CypherDcStatus cypher_dc_ax_press(uint64_t generation, uint64_t native_token, char **err_out) {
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
        AXUIElementRef elem = (__bridge AXUIElementRef)obj;
        AXError err = AXUIElementPerformAction(elem, kAXPressAction);
        if (err == kAXErrorInvalidUIElement) {
            set_error(err_out, @"AXUIElement is no longer valid in target application");
            return CYPHER_DC_ERR_STALE_REF;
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
        NSString *valStr = value_utf8 ? [NSString stringWithUTF8String:value_utf8] : @"";
        if (!valStr) {
            set_error(err_out, @"value is not valid UTF-8");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        AXUIElementRef elem = (__bridge AXUIElementRef)obj;
        AXError err = AXUIElementSetAttributeValue(
            elem,
            kAXValueAttribute,
            (__bridge CFStringRef)valStr
        );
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

// ============================================================================
// ScreenCaptureKit Screenshot (Weak-Linked, @available(macOS 14.0, *))
// ============================================================================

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

            NSSet<NSString *> *blocked = build_blocked_set(blocked_bundle_ids, blocked_len);

            __block SCShareableContent *content = nil;
            __block NSError *contentErr = nil;
            dispatch_semaphore_t contentSem = dispatch_semaphore_create(0);
            [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                                       onScreenWindowsOnly:YES
                                                         completionHandler:^(SCShareableContent *sc, NSError *err) {
                content = sc;
                contentErr = err;
                dispatch_semaphore_signal(contentSem);
            }];
            if (dispatch_semaphore_wait(contentSem, dispatch_time(DISPATCH_TIME_NOW, 15 * NSEC_PER_SEC)) != 0) {
                set_error(err_out, @"timed out querying ScreenCaptureKit shareable content");
                return CYPHER_DC_ERR_SYSTEM;
            }
            if (!content) {
                set_error(err_out, contentErr.localizedDescription ?: @"failed to fetch shareable content");
                return CYPHER_DC_ERR_SYSTEM;
            }

            NSMutableArray<SCWindow *> *excludedWindows = [NSMutableArray array];
            for (SCWindow *win in content.windows) {
                SCRunningApplication *owner = win.owningApplication;
                if (!owner) {
                    continue;
                }
                if ((uint32_t)owner.processID == exclude_pid ||
                    is_bundle_blocked(owner.bundleIdentifier, blocked)) {
                    [excludedWindows addObject:win];
                }
            }

            SCContentFilter *filter = nil;
            CGRect targetBounds = CGRectZero;
            CGDirectDisplayID displayId = CGMainDisplayID();
            uint32_t capturedWindowId = 0;
            size_t excludedCount = 0;

            if (is_window) {
                SCWindow *targetWin = nil;
                for (SCWindow *win in content.windows) {
                    if (win.windowID == target_id) {
                        targetWin = win;
                        break;
                    }
                }
                if (!targetWin) {
                    set_error(err_out, [NSString stringWithFormat:@"window %u not found in ScreenCaptureKit", target_id]);
                    return CYPHER_DC_ERR_NOT_FOUND;
                }
                SCRunningApplication *owner = targetWin.owningApplication;
                if (owner && (uint32_t)owner.processID == exclude_pid) {
                    set_error(err_out, [NSString stringWithFormat:@"%u", (uint32_t)owner.processID]);
                    return CYPHER_DC_ERR_SELF_BLOCKED;
                }
                if (owner && is_bundle_blocked(owner.bundleIdentifier, blocked)) {
                    set_error(err_out, owner.bundleIdentifier ?: @"");
                    return CYPHER_DC_ERR_APP_BLOCKED;
                }
                filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:targetWin];
                targetBounds = targetWin.frame;
                displayId = display_for_point(CGPointMake(CGRectGetMidX(targetBounds), CGRectGetMidY(targetBounds)));
                capturedWindowId = target_id;
                excludedCount = 0;
            } else {
                SCDisplay *targetDisplay = nil;
                CGDirectDisplayID wanted = (target_id == 0) ? CGMainDisplayID() : (CGDirectDisplayID)target_id;
                for (SCDisplay *disp in content.displays) {
                    if (disp.displayID == wanted) {
                        targetDisplay = disp;
                        break;
                    }
                }
                if (!targetDisplay && target_id == 0 && content.displays.count > 0) {
                    targetDisplay = content.displays.firstObject;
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

            double backingScale = filter.pointPixelScale > 0.0f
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

            SCStreamConfiguration *config = [[SCStreamConfiguration alloc] init];
            config.width = outW;
            config.height = outH;
            config.showsCursor = include_cursor ? YES : NO;
            config.scalesToFit = YES;
            config.pixelFormat = (OSType)0x42475241; // 'BGRA'
            config.captureResolution = SCCaptureResolutionBest;
            if (has_region) {
                config.sourceRect = CGRectMake(
                    captureBounds.origin.x - targetBounds.origin.x,
                    captureBounds.origin.y - targetBounds.origin.y,
                    captureBounds.size.width,
                    captureBounds.size.height
                );
            }

            __block CGImageRef capturedImage = NULL;
            __block NSError *capErr = nil;
            dispatch_semaphore_t capSem = dispatch_semaphore_create(0);
            [SCScreenshotManager captureImageWithFilter:filter
                                          configuration:config
                                      completionHandler:^(CGImageRef image, NSError *err) {
                if (image) {
                    capturedImage = CGImageRetain(image);
                }
                capErr = err;
                dispatch_semaphore_signal(capSem);
            }];
            if (dispatch_semaphore_wait(capSem, dispatch_time(DISPATCH_TIME_NOW, 15 * NSEC_PER_SEC)) != 0) {
                if (capturedImage) CGImageRelease(capturedImage);
                set_error(err_out, @"timed out capturing ScreenCaptureKit screenshot");
                return CYPHER_DC_ERR_SYSTEM;
            }
            if (!capturedImage) {
                set_error(err_out, capErr.localizedDescription ?: @"SCScreenshotManager returned NULL image");
                return CYPHER_DC_ERR_SYSTEM;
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
    CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStateHIDSystemState);
    if (source) {
        CGEventSourceSetUserData(source, CYPHER_DC_SYNTHETIC_EVENT_TAG);
    }
    return source;
}

static void tag_and_post(CGEventRef event) {
    if (!event) {
        return;
    }
    CGEventSetIntegerValueField(event, kCGEventSourceUserData, CYPHER_DC_SYNTHETIC_EVENT_TAG);
    CGEventPost(kCGHIDEventTap, event);
}

static void mouse_event_types_for_button(
    int32_t button,
    CGEventType *down,
    CGEventType *up,
    CGEventType *dragged,
    CGMouseButton *cgBtn
) {
    switch (button) {
        case CYPHER_DC_MOUSE_RIGHT:
            *down = kCGEventRightMouseDown;
            *up = kCGEventRightMouseUp;
            *dragged = kCGEventRightMouseDragged;
            *cgBtn = kCGMouseButtonRight;
            break;
        case CYPHER_DC_MOUSE_MIDDLE:
            *down = kCGEventOtherMouseDown;
            *up = kCGEventOtherMouseUp;
            *dragged = kCGEventOtherMouseDragged;
            *cgBtn = kCGMouseButtonCenter;
            break;
        default:
            *down = kCGEventLeftMouseDown;
            *up = kCGEventLeftMouseUp;
            *dragged = kCGEventLeftMouseDragged;
            *cgBtn = kCGMouseButtonLeft;
            break;
    }
}

CypherDcStatus cypher_dc_mouse_click(
    double x,
    double y,
    int32_t button,
    uint32_t clicks,
    char **err_out
) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        CGEventSourceRef source = create_tagged_source();
        CGEventType downType, upType, dragType;
        CGMouseButton cgBtn;
        mouse_event_types_for_button(button, &downType, &upType, &dragType, &cgBtn);
        CGPoint pt = CGPointMake(x, y);

        uint32_t count = clicks == 0 ? 1 : (clicks > 3 ? 3 : clicks);
        for (uint32_t i = 1; i <= count; i++) {
            CGEventRef down = CGEventCreateMouseEvent(source, downType, pt, cgBtn);
            CGEventRef up = CGEventCreateMouseEvent(source, upType, pt, cgBtn);
            if (!down || !up) {
                if (down) CFRelease(down);
                if (up) CFRelease(up);
                if (source) CFRelease(source);
                set_error(err_out, @"CGEventCreateMouseEvent failed");
                return CYPHER_DC_ERR_SYSTEM;
            }
            CGEventSetIntegerValueField(down, kCGMouseEventClickState, (int64_t)i);
            CGEventSetIntegerValueField(up, kCGMouseEventClickState, (int64_t)i);
            tag_and_post(down);
            tag_and_post(up);
            CFRelease(down);
            CFRelease(up);
        }
        if (source) CFRelease(source);
        return CYPHER_DC_OK;
    }
}

CypherDcStatus cypher_dc_mouse_move(double x, double y, char **err_out) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        CGEventSourceRef source = create_tagged_source();
        CGEventRef ev = CGEventCreateMouseEvent(
            source,
            kCGEventMouseMoved,
            CGPointMake(x, y),
            kCGMouseButtonLeft
        );
        if (!ev) {
            if (source) CFRelease(source);
            set_error(err_out, @"CGEventCreateMouseEvent(moved) failed");
            return CYPHER_DC_ERR_SYSTEM;
        }
        tag_and_post(ev);
        CFRelease(ev);
        if (source) CFRelease(source);
        return CYPHER_DC_OK;
    }
}

CypherDcStatus cypher_dc_mouse_drag(
    double from_x,
    double from_y,
    double to_x,
    double to_y,
    int32_t button,
    uint64_t duration_ms,
    CypherDcCancelCheck cancel_check,
    void *cancel_ctx,
    char **err_out
) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        CGEventSourceRef source = create_tagged_source();
        CGEventType downType, upType, dragType;
        CGMouseButton cgBtn;
        mouse_event_types_for_button(button, &downType, &upType, &dragType, &cgBtn);

        CGPoint start = CGPointMake(from_x, from_y);
        CGPoint end = CGPointMake(to_x, to_y);

        CGEventRef down = CGEventCreateMouseEvent(source, downType, start, cgBtn);
        if (!down) {
            if (source) CFRelease(source);
            set_error(err_out, @"CGEventCreateMouseEvent(drag down) failed");
            return CYPHER_DC_ERR_SYSTEM;
        }
        tag_and_post(down);
        CFRelease(down);

        uint32_t steps = (uint32_t)(duration_ms / 16);
        if (steps < 4) steps = 4;
        if (steps > 60) steps = 60;
        useconds_t stepUs = (useconds_t)((duration_ms * 1000ULL) / steps);

        CGPoint current = start;
        bool aborted = false;
        for (uint32_t i = 1; i <= steps; i++) {
            if (cancel_check && cancel_check(cancel_ctx)) {
                aborted = true;
                break;
            }
            double t = (double)i / (double)steps;
            current = CGPointMake(
                from_x + (to_x - from_x) * t,
                from_y + (to_y - from_y) * t
            );
            CGEventRef drag = CGEventCreateMouseEvent(source, dragType, current, cgBtn);
            if (drag) {
                tag_and_post(drag);
                CFRelease(drag);
            }
            if (stepUs > 0 && i < steps) {
                usleep(stepUs);
            }
        }

        // Always release the mouse button at the last reached coordinate so the OS
        // is never left with a stuck button even if aborted mid-drag.
        CGEventRef up = CGEventCreateMouseEvent(source, upType, aborted ? current : end, cgBtn);
        if (up) {
            tag_and_post(up);
            CFRelease(up);
        }
        if (source) CFRelease(source);

        if (aborted) {
            set_error(err_out, @"drag aborted by cancellation");
            return CYPHER_DC_ERR_ABORTED;
        }
        return CYPHER_DC_OK;
    }
}

CypherDcStatus cypher_dc_mouse_scroll(
    double x,
    double y,
    int32_t delta_x,
    int32_t delta_y,
    char **err_out
) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        CGEventSourceRef source = create_tagged_source();
        CGEventRef move = CGEventCreateMouseEvent(
            source,
            kCGEventMouseMoved,
            CGPointMake(x, y),
            kCGMouseButtonLeft
        );
        if (move) {
            tag_and_post(move);
            CFRelease(move);
        }
        CGEventRef scroll = CGEventCreateScrollWheelEvent(
            source,
            kCGScrollEventUnitPixel,
            2,
            delta_y,
            delta_x
        );
        if (!scroll) {
            if (source) CFRelease(source);
            set_error(err_out, @"CGEventCreateScrollWheelEvent failed");
            return CYPHER_DC_ERR_SYSTEM;
        }
        tag_and_post(scroll);
        CFRelease(scroll);
        if (source) CFRelease(source);
        return CYPHER_DC_OK;
    }
}

CypherDcStatus cypher_dc_type_utf16_chunk(
    const uint16_t *units,
    size_t len,
    char **err_out
) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        if (!units || len == 0) {
            return CYPHER_DC_OK;
        }
        CGEventSourceRef source = create_tagged_source();
        CGEventRef down = CGEventCreateKeyboardEvent(source, (CGKeyCode)0, true);
        CGEventRef up = CGEventCreateKeyboardEvent(source, (CGKeyCode)0, false);
        if (!down || !up) {
            if (down) CFRelease(down);
            if (up) CFRelease(up);
            if (source) CFRelease(source);
            set_error(err_out, @"CGEventCreateKeyboardEvent(unicode) failed");
            return CYPHER_DC_ERR_SYSTEM;
        }
        CGEventKeyboardSetUnicodeString(down, (UniCharCount)len, (const UniChar *)units);
        CGEventKeyboardSetUnicodeString(up, (UniCharCount)len, (const UniChar *)units);
        tag_and_post(down);
        tag_and_post(up);
        CFRelease(down);
        CFRelease(up);
        if (source) CFRelease(source);
        return CYPHER_DC_OK;
    }
}

CypherDcStatus cypher_dc_press_hotkey(
    uint16_t key_code,
    uint64_t modifier_flags,
    char **err_out
) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        CGEventSourceRef source = create_tagged_source();
        CGEventRef down = CGEventCreateKeyboardEvent(source, (CGKeyCode)key_code, true);
        CGEventRef up = CGEventCreateKeyboardEvent(source, (CGKeyCode)key_code, false);
        if (!down || !up) {
            if (down) CFRelease(down);
            if (up) CFRelease(up);
            if (source) CFRelease(source);
            set_error(err_out, @"CGEventCreateKeyboardEvent(hotkey) failed");
            return CYPHER_DC_ERR_SYSTEM;
        }
        CGEventSetFlags(down, (CGEventFlags)modifier_flags);
        CGEventSetFlags(up, (CGEventFlags)modifier_flags);
        tag_and_post(down);
        tag_and_post(up);
        CFRelease(down);
        CFRelease(up);
        if (source) CFRelease(source);
        return CYPHER_DC_OK;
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

static CGEventRef esc_event_tap_callback(
    CGEventTapProxy proxy,
    CGEventType type,
    CGEventRef event,
    void *user_info
) {
    EscMonitorState *state = (EscMonitorState *)user_info;
    if (!state || atomic_load(&state->stopping)) {
        return event;
    }

    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        os_unfair_lock_lock(&state->lock);
        if (state->tap && !atomic_load(&state->stopping)) {
            CGEventTapEnable(state->tap, true);
        }
        os_unfair_lock_unlock(&state->lock);
        return event;
    }

    if (type != kCGEventKeyDown) {
        return event;
    }

    // Ignore agent-synthesized Escape keystrokes tagged with CYPHER_DC_SYNTHETIC_EVENT_TAG.
    int64_t userData = CGEventGetIntegerValueField(event, kCGEventSourceUserData);
    if (userData == CYPHER_DC_SYNTHETIC_EVENT_TAG) {
        return event;
    }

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
            CGEventMaskBit(kCGEventKeyDown),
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

        esc_signal_ready(state, true);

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
// Main-Queue-Safe Click-Through HUD NSPanel (NSWindowSharingNone)
// ============================================================================

static NSPanel *g_hud_panel = nil;
static NSTextField *g_hud_label = nil;

static void hud_show_on_main(NSString *sessionLabel, NSString *status, NSString *detail) {
    if (NSApp == nil) {
        return;
    }

    if (!g_hud_panel) {
        NSRect initialRect = NSMakeRect(0, 0, 360, 36);
        NSPanel *panel = [[NSPanel alloc]
            initWithContentRect:initialRect
                      styleMask:(NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel)
                        backing:NSBackingStoreBuffered
                          defer:NO];
        [panel setSharingType:NSWindowSharingNone];
        [panel setIgnoresMouseEvents:YES];
        [panel setFloatingPanel:YES];
        [panel setHidesOnDeactivate:NO];
        [panel setCanHide:NO];
        [panel setOpaque:NO];
        [panel setBackgroundColor:[NSColor clearColor]];
        [panel setHasShadow:YES];
        [panel setLevel:NSStatusWindowLevel];
        [panel setCollectionBehavior:(NSWindowCollectionBehaviorCanJoinAllSpaces |
                                      NSWindowCollectionBehaviorFullScreenAuxiliary |
                                      NSWindowCollectionBehaviorStationary |
                                      NSWindowCollectionBehaviorIgnoresCycle)];

        NSView *content = [[NSView alloc] initWithFrame:initialRect];
        [content setWantsLayer:YES];
        content.layer.cornerRadius = 18.0;
        content.layer.backgroundColor = [[NSColor colorWithCalibratedWhite:0.09 alpha:0.90] CGColor];
        content.layer.borderWidth = 1.0;
        content.layer.borderColor = [[NSColor colorWithCalibratedWhite:1.0 alpha:0.14] CGColor];

        NSTextField *label = [NSTextField labelWithString:@""];
        [label setTextColor:[NSColor colorWithCalibratedWhite:0.95 alpha:1.0]];
        [label setFont:[NSFont monospacedSystemFontOfSize:12.0 weight:NSFontWeightMedium]];
        [label setLineBreakMode:NSLineBreakByTruncatingTail];
        [label setFrame:NSMakeRect(16, 9, 328, 18)];
        [label setAutoresizingMask:(NSViewWidthSizable | NSViewHeightSizable)];
        [content addSubview:label];

        [panel setContentView:content];
        g_hud_panel = panel;
        g_hud_label = label;
    }

    NSMutableString *text = [NSMutableString string];
    if (sessionLabel.length > 0) {
        [text appendString:sessionLabel];
        [text appendString:@" · "];
    }
    [text appendString:(status.length > 0 ? status : @"Desktop control active")];
    if (detail.length > 0) {
        [text appendString:@" — "];
        [text appendString:detail];
    }
    [text appendString:@"  (Esc to stop)"];

    [g_hud_label setStringValue:text];
    [g_hud_label sizeToFit];

    CGFloat textW = g_hud_label.frame.size.width;
    CGFloat pillW = fmin(fmax(textW + 32.0, 220.0), 680.0);
    CGFloat pillH = 36.0;

    NSScreen *screen = [NSScreen mainScreen] ?: [[NSScreen screens] firstObject];
    NSRect visible = screen ? screen.visibleFrame : NSMakeRect(0, 0, 1440, 900);
    CGFloat x = visible.origin.x + (visible.size.width - pillW) * 0.5;
    CGFloat y = NSMaxY(visible) - pillH - 12.0;

    [g_hud_panel setFrame:NSMakeRect(x, y, pillW, pillH) display:YES];
    [g_hud_label setFrame:NSMakeRect(16.0, 9.0, pillW - 32.0, 18.0)];
    [g_hud_panel setSharingType:NSWindowSharingNone];
    [g_hud_panel setIgnoresMouseEvents:YES];
    [g_hud_panel orderFrontRegardless];

    NSInteger winNum = [g_hud_panel windowNumber];
    if (winNum > 0) {
        atomic_store(&g_hud_window_number, (uint32_t)winNum);
    }
}

void cypher_dc_hud_show(const char *session_label, const char *status, const char *detail) {
    @autoreleasepool {
        if (NSApp == nil) {
            return;
        }
        NSString *nsSession = session_label ? [NSString stringWithUTF8String:session_label] : @"";
        NSString *nsStatus = status ? [NSString stringWithUTF8String:status] : @"";
        NSString *nsDetail = detail ? [NSString stringWithUTF8String:detail] : nil;

        if ([NSThread isMainThread]) {
            hud_show_on_main(nsSession, nsStatus, nsDetail);
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                hud_show_on_main(nsSession, nsStatus, nsDetail);
            });
        }
    }
}

void cypher_dc_hud_hide(void) {
    @autoreleasepool {
        atomic_store(&g_hud_window_number, 0);
        if (NSApp == nil) {
            return;
        }
        if ([NSThread isMainThread]) {
            [g_hud_panel orderOut:nil];
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                [g_hud_panel orderOut:nil];
            });
        }
    }
}
