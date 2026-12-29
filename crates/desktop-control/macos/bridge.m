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
        @"isOnScreen": @YES,
        @"isFocused": isFocused ? @YES : @NO,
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

static NSRunningApplication *live_frontmost_application(void);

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

        NSRunningApplication *frontmost = live_frontmost_application();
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
                    CFRelease(focusedApp);
                    CFRelease(systemWide);
                    if (app) {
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

static BOOL is_app_focused(NSRunningApplication *app, pid_t pid) {
    if (app != nil && app.isActive) {
        return YES;
    }
    NSRunningApplication *front = live_frontmost_application();
    return front != nil && front.processIdentifier == pid;
}

static void yield_activation_if_self_active(NSRunningApplication *app) {
    if (!app || NSApp == nil) {
        return;
    }
    if (@available(macOS 14.0, *)) {
        if (![NSRunningApplication currentApplication].isActive) {
            return;
        }
        if (![NSApp respondsToSelector:@selector(yieldActivationToApplication:)]) {
            return;
        }
        if ([NSThread isMainThread]) {
            [NSApp yieldActivationToApplication:app];
        } else {
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            dispatch_async(dispatch_get_main_queue(), ^{
                if ([NSRunningApplication currentApplication].isActive) {
                    [NSApp yieldActivationToApplication:app];
                }
                dispatch_semaphore_signal(sem);
            });
            // Bounded wait prevents deadlocks when called without an active main runloop
            // while completing in <1ms inside headed Cypher.app.
            dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 100LL * NSEC_PER_MSEC));
        }
    }
}

static BOOL poll_for_app_focus(NSRunningApplication *app, pid_t pid, double timeout_seconds) {
    if (is_app_focused(app, pid)) {
        return YES;
    }
    if (timeout_seconds <= 0.0) {
        return NO;
    }
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:timeout_seconds];
    BOOL onMain = [NSThread isMainThread];
    while ([[NSDate date] compare:deadline] == NSOrderedAscending) {
        if (onMain) {
            [[NSRunLoop currentRunLoop]
                runMode:NSDefaultRunLoopMode
             beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
        } else {
            usleep(10000);
        }
        if (is_app_focused(app, pid)) {
            return YES;
        }
    }
    return is_app_focused(app, pid);
}

static BOOL activate_running_app_compat(NSRunningApplication *app) {
    if (!app) {
        return NO;
    }
    pid_t pid = app.processIdentifier;
    [app unhide];
    if (@available(macOS 14.0, *)) {
        yield_activation_if_self_active(app);
        [app activateWithOptions:0];
        if (poll_for_app_focus(app, pid, 0.10)) {
            return YES;
        }
        // Fallback to NSWorkspace openApplicationAtURL when cooperative activateWithOptions:0
        // did not switch frontmost activation within 100ms.
        NSURL *bundleUrl = app.bundleURL;
        if (bundleUrl != nil) {
            yield_activation_if_self_active(app);
            NSWorkspaceOpenConfiguration *config = [NSWorkspaceOpenConfiguration configuration];
            config.activates = YES;
            config.createsNewApplicationInstance = NO;
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            [[NSWorkspace sharedWorkspace]
                openApplicationAtURL:bundleUrl
                       configuration:config
                   completionHandler:^(NSRunningApplication *opened, NSError *openErr) {
                       (void)opened;
                       (void)openErr;
                       dispatch_semaphore_signal(sem);
                   }];
            if (![NSThread isMainThread]) {
                dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 100LL * NSEC_PER_MSEC));
            }
            return poll_for_app_focus(app, pid, 0.15);
        }
        return is_app_focused(app, pid);
    } else {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        [app activateWithOptions:NSApplicationActivateIgnoringOtherApps];
#pragma clang diagnostic pop
        return poll_for_app_focus(app, pid, 0.10);
    }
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

        BOOL activated = activate_running_app_compat(app);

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

        if (!activated) {
            activated = is_app_focused(app, pid);
        }

        BOOL seen = NO;
        NSMutableDictionary *entry = [window_dict_from_cg_info(found, activated ? pid : 0, &seen) mutableCopy];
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

static NSRunningApplication *find_best_running_app_for_name(NSString *cleanName) {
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
        if (!matches) {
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

    if (!running && !appUrl && cleanName.length > 0) {
        running = find_best_running_app_for_name(cleanName);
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
    if (resolvedBundleId.length == 0 && bundleId.length > 0) {
        resolvedBundleId = bundleId;
    }

    NSString *resolvedName = running.localizedName;
    if (resolvedName.length == 0) {
        resolvedName = bundle_display_name(bundle, appUrl);
    }
    if (resolvedName.length == 0) {
        resolvedName = cleanName.length > 0 ? cleanName : (resolvedBundleId ?: @"");
    }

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
            set_error(err_out, [NSString stringWithFormat:@"application not found (appName=%@, bundleId=%@)",
                                nsName ?: @"", nsBundle ?: @""]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        return serialize_json(resolved, json_out, err_out);
    }
}

CypherDcStatus cypher_dc_open_app(
    const char *app_name,
    const char *bundle_id,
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
            set_error(err_out, [NSString stringWithFormat:@"application not found (appName=%@, bundleId=%@)",
                                nsName ?: @"", nsBundle ?: @""]);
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

        if (appUrl != nil) {
            if (running != nil && !running.isTerminated) {
                yield_activation_if_self_active(running);
            }
            NSWorkspaceOpenConfiguration *config = [NSWorkspaceOpenConfiguration configuration];
            config.activates = YES;
            config.createsNewApplicationInstance = NO;

            // Heap-owned box shared safely with the async completion handler so even a
            // timeout never touches stack memory.
            NSMutableDictionary *box = [NSMutableDictionary dictionary];
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);

            [[NSWorkspace sharedWorkspace]
                openApplicationAtURL:appUrl
                       configuration:config
                   completionHandler:^(NSRunningApplication *opened, NSError *openErr) {
                       @synchronized(box) {
                           box[@"done"] = @YES;
                           if (opened) {
                               box[@"app"] = opened;
                           }
                           if (openErr) {
                               box[@"err"] = openErr;
                           }
                       }
                       dispatch_semaphore_signal(sem);
                   }];

            if ([NSThread isMainThread]) {
                NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:5.0];
                while ([[NSDate date] compare:deadline] == NSOrderedAscending) {
                    BOOL done = NO;
                    @synchronized(box) {
                        done = [box[@"done"] boolValue];
                    }
                    if (done) {
                        break;
                    }
                    [[NSRunLoop currentRunLoop]
                        runMode:NSDefaultRunLoopMode
                     beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
                }
            } else {
                dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 5LL * NSEC_PER_SEC));
            }

            NSRunningApplication *opened = nil;
            NSError *openErr = nil;
            BOOL done = NO;
            @synchronized(box) {
                done = [box[@"done"] boolValue];
                opened = box[@"app"];
                openErr = box[@"err"];
            }

            if (opened) {
                finalApp = opened;
            } else if (wasRunning) {
                activate_running_app_compat(running);
                finalApp = running;
            } else if (openErr) {
                set_error(err_out, openErr.localizedDescription ?: @"failed to open application");
                return CYPHER_DC_ERR_SYSTEM;
            } else if (!done) {
                set_error(err_out, @"timed out waiting for NSWorkspace to open application");
                return CYPHER_DC_ERR_SYSTEM;
            }
        } else if (running != nil) {
            activate_running_app_compat(running);
            finalApp = running;
        } else {
            set_error(err_out, @"resolved application has neither running instance nor bundle URL");
            return CYPHER_DC_ERR_NOT_FOUND;
        }

        NSString *finalName = finalApp.localizedName;
        if (finalName.length == 0) {
            finalName = resolved[@"appName"] ?: @"";
        }
        NSString *finalBundle = finalApp.bundleIdentifier;
        if (finalBundle.length == 0) {
            finalBundle = resolvedBundleId;
        }
        NSMutableDictionary *out = [NSMutableDictionary dictionaryWithDictionary:@{
            @"appName": finalName,
            @"launched": !wasRunning ? @YES : @NO,
            @"activated": @YES,
        }];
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
                BOOL seen = NO;
                NSDictionary *winJson = window_dict_from_cg_info(info, 0, &seen);
                if (winJson) {
                    [candidates addObject:winJson];
                    if (layer == 0) {
                        break;
                    }
                }
            }
        }

        // Only query macOS Accessibility's real hit-tester when the topmost hit is an
        // elevated-layer (`layer > 0`) window that could be a transparent system overlay.
        pid_t axPid = 0;
        if (candidates.count > 0 && AXIsProcessTrusted()) {
            NSNumber *topLayer = candidates[0][@"layer"];
            if (topLayer && [topLayer intValue] > 0) {
                AXUIElementRef systemWide = AXUIElementCreateSystemWide();
                if (systemWide) {
                    AXUIElementSetMessagingTimeout(systemWide, 0.25f);
                    AXUIElementRef hitElem = NULL;
                    if (AXUIElementCopyElementAtPosition(systemWide, (float)x, (float)y, &hitElem) == kAXErrorSuccess &&
                        hitElem != NULL) {
                        pid_t resolvedPid = 0;
                        if (AXUIElementGetPid(hitElem, &resolvedPid) == kAXErrorSuccess && resolvedPid > 0) {
                            axPid = resolvedPid;
                        }
                        CFRelease(hitElem);
                    }
                    CFRelease(systemWide);
                }
            }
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
    for (id obj in children) {
        AXUIElementRef child = (__bridge AXUIElementRef)obj;
        if (!child || CFGetTypeID(child) != AXUIElementGetTypeID()) {
            continue;
        }
        NSString *role = copy_ax_string_attr(child, kAXRoleAttribute);
        if ([role isEqualToString:@"AXMenu"]) {
            return obj;
        }
    }
    return nil;
}

static void ax_cancel_opened_menus(NSArray *openedItems) {
    for (NSInteger i = (NSInteger)openedItems.count - 1; i >= 0; i--) {
        AXUIElementRef elem = (__bridge AXUIElementRef)openedItems[(NSUInteger)i];
        if (elem) {
            AXUIElementPerformAction(elem, kAXCancelAction);
        }
    }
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
        if ((uint32_t)pid == exclude_pid) {
            set_error(err_out, [NSString stringWithFormat:@"%u", (uint32_t)pid]);
            return CYPHER_DC_ERR_SELF_BLOCKED;
        }
        NSSet<NSString *> *blockedSet = build_blocked_set(blocked_bundle_ids, blocked_len);
        NSString *bundleId = app.bundleIdentifier ?: bundle_id_for_pid(pid);
        if (is_bundle_blocked(bundleId, blockedSet)) {
            set_error(err_out, bundleId ?: @"blocked");
            return CYPHER_DC_ERR_APP_BLOCKED;
        }

        AXUIElementRef appElem = AXUIElementCreateApplication(pid);
        if (!appElem) {
            set_error(err_out, @"failed to create AXUIElement for target application");
            return CYPHER_DC_ERR_SYSTEM;
        }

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
        NSMutableArray *openedItems = [NSMutableArray array];
        NSString *fullPath = [components componentsJoinedByString:@" > "];

        for (NSUInteger depth = 0; depth < components.count; depth++) {
            NSString *wantedRaw = components[depth];
            NSString *wantedNorm = normalize_menu_title(wantedRaw);
            NSArray *children = ax_copy_children_array((__bridge AXUIElementRef)currentContainer);

            id exactMatch = nil;
            id normMatch = nil;
            NSMutableArray<NSString *> *available = [NSMutableArray array];

            for (id obj in children) {
                AXUIElementRef child = (__bridge AXUIElementRef)obj;
                if (!child || CFGetTypeID(child) != AXUIElementGetTypeID()) {
                    continue;
                }
                NSString *candRaw = [ax_menu_item_title(child)
                    stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
                if (candRaw.length == 0) {
                    continue;
                }
                if (available.count < 14) {
                    [available addObject:candRaw];
                }
                if (!exactMatch && [candRaw caseInsensitiveCompare:wantedRaw] == NSOrderedSame) {
                    exactMatch = obj;
                }
                if (!normMatch && [normalize_menu_title(candRaw) caseInsensitiveCompare:wantedNorm] == NSOrderedSame) {
                    normMatch = obj;
                }
            }

            id matched = exactMatch ?: normMatch;
            if (!matched) {
                ax_cancel_opened_menus(openedItems);
                NSString *availText = available.count > 0 ? [available componentsJoinedByString:@", "] : @"none";
                set_error(
                    err_out,
                    [NSString stringWithFormat:@"menu item '%@' not found in path '%@' (available: %@)",
                        wantedRaw, fullPath, availText]
                );
                return CYPHER_DC_ERR_NOT_FOUND;
            }

            AXUIElementRef matchedElem = (__bridge AXUIElementRef)matched;
            if (depth + 1 < components.count) {
                id submenu = ax_find_child_menu(matchedElem);
                if (!submenu || ax_copy_children_array((__bridge AXUIElementRef)submenu).count == 0) {
                    // Lazy AppKit/SwiftUI menu: open parent briefly to populate children.
                    AXUIElementPerformAction(matchedElem, kAXPressAction);
                    [openedItems addObject:matched];
                    usleep(35000);
                    submenu = ax_find_child_menu(matchedElem);
                }
                if (!submenu) {
                    ax_cancel_opened_menus(openedItems);
                    set_error(
                        err_out,
                        [NSString stringWithFormat:@"menu item '%@' in path '%@' has no submenu", wantedRaw, fullPath]
                    );
                    return CYPHER_DC_ERR_NOT_FOUND;
                }
                currentContainer = submenu;
            } else {
                BOOL enabled = copy_ax_bool_attr(matchedElem, kAXEnabledAttribute, YES);
                if (!enabled) {
                    ax_cancel_opened_menus(openedItems);
                    set_error(
                        err_out,
                        [NSString stringWithFormat:@"menu item '%@' is disabled", fullPath]
                    );
                    return CYPHER_DC_ERR_INVALID_ARGUMENT;
                }
                AXError pressErr = AXUIElementPerformAction(matchedElem, kAXPressAction);
                if (pressErr != kAXErrorSuccess) {
                    ax_cancel_opened_menus(openedItems);
                    set_error(
                        err_out,
                        [NSString stringWithFormat:@"AXPress on menu item '%@' failed with AXError %d", fullPath, (int)pressErr]
                    );
                    return CYPHER_DC_ERR_SYSTEM;
                }
                return CYPHER_DC_OK;
            }
        }

        ax_cancel_opened_menus(openedItems);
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
                            if (!targetDisplay && content.displays.count > 0) {
                                targetDisplay = content.displays.firstObject;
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
    // Use an isolated private event source so synthetic hotkeys never leak modifier
    // flags into subsequent type_text or mouse events (or inherit physical HID flags).
    CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStatePrivate);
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
        cypher_dc_overlay_click_ripple(from_x, from_y, 1);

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
            cypher_dc_overlay_set_pos(current.x, current.y);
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
        CGEventSetFlags(down, (CGEventFlags)0);
        CGEventSetFlags(up, (CGEventFlags)0);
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

static void restore_pasteboard_snapshot(
    NSPasteboard *pb,
    NSArray<NSDictionary<NSPasteboardType, NSData *> *> *snapshot,
    NSInteger expectedChangeCount
) {
    if (!pb || [pb changeCount] != expectedChangeCount) {
        return;
    }
    [pb clearContents];
    if (snapshot.count == 0) {
        return;
    }
    NSMutableArray<NSPasteboardItem *> *restored =
        [NSMutableArray arrayWithCapacity:snapshot.count];
    for (NSDictionary<NSPasteboardType, NSData *> *entry in snapshot) {
        NSPasteboardItem *item = [[NSPasteboardItem alloc] init];
        BOOL any = NO;
        for (NSPasteboardType type in entry) {
            NSData *data = entry[type];
            if (data && [item setData:data forType:type]) {
                any = YES;
            }
        }
        if (any) {
            [restored addObject:item];
        }
    }
    if (restored.count > 0) {
        [pb writeObjects:restored];
    }
}

CypherDcStatus cypher_dc_paste_text_stealth(
    const char *text_utf8,
    CypherDcCancelCheck cancel_check,
    void *cancel_ctx,
    char **err_out
) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_error(err_out, @"Accessibility permission is not granted");
            return CYPHER_DC_ERR_PERMISSION_ACCESSIBILITY;
        }
        if (!text_utf8) {
            set_error(err_out, @"paste text must not be NULL");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        NSString *targetText = [NSString stringWithUTF8String:text_utf8];
        if (!targetText) {
            set_error(err_out, @"paste text is not valid UTF-8");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        if (targetText.length == 0) {
            return CYPHER_DC_OK;
        }
        if (cancel_check && cancel_check(cancel_ctx)) {
            set_error(err_out, @"cancelled before clipboard paste");
            return CYPHER_DC_ERR_ABORTED;
        }

        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        if (!pb) {
            set_error(err_out, @"generalPasteboard unavailable");
            return CYPHER_DC_ERR_SYSTEM;
        }

        // 1. Snapshot every existing pasteboard item (all types + raw NSData) without logging.
        NSArray<NSPasteboardItem *> *existingItems = [pb pasteboardItems];
        NSMutableArray<NSDictionary<NSPasteboardType, NSData *> *> *snapshot =
            [NSMutableArray arrayWithCapacity:existingItems.count];
        for (NSPasteboardItem *item in existingItems) {
            NSMutableDictionary<NSPasteboardType, NSData *> *entry = [NSMutableDictionary dictionary];
            for (NSPasteboardType type in item.types) {
                NSData *data = [item dataForType:type];
                if (data) {
                    entry[type] = [data copy];
                }
            }
            if (entry.count > 0) {
                [snapshot addObject:entry];
            }
        }

        // 2. Write target UTF-8 text and record post-write changeCount.
        [pb clearContents];
        BOOL wrote = [pb setString:targetText forType:NSPasteboardTypeString];
        NSInteger postWriteCount = [pb changeCount];
        if (!wrote) {
            restore_pasteboard_snapshot(pb, snapshot, postWriteCount);
            set_error(err_out, @"failed to write text to generalPasteboard");
            return CYPHER_DC_ERR_SYSTEM;
        }

        if (cancel_check && cancel_check(cancel_ctx)) {
            restore_pasteboard_snapshot(pb, snapshot, postWriteCount);
            set_error(err_out, @"cancelled before Cmd+V");
            return CYPHER_DC_ERR_ABORTED;
        }

        // 3. Send Cmd+V (kVK_ANSI_V = 0x09) via isolated tagged private event source.
        CGEventSourceRef source = create_tagged_source();
        CGEventRef down = CGEventCreateKeyboardEvent(source, (CGKeyCode)0x09, true);
        CGEventRef up = CGEventCreateKeyboardEvent(source, (CGKeyCode)0x09, false);
        if (!down || !up) {
            if (down) CFRelease(down);
            if (up) CFRelease(up);
            if (source) CFRelease(source);
            restore_pasteboard_snapshot(pb, snapshot, postWriteCount);
            set_error(err_out, @"CGEventCreateKeyboardEvent(Cmd+V) failed");
            return CYPHER_DC_ERR_SYSTEM;
        }
        CGEventSetFlags(down, kCGEventFlagMaskCommand);
        CGEventSetFlags(up, kCGEventFlagMaskCommand);
        tag_and_post(down);
        tag_and_post(up);
        CFRelease(down);
        CFRelease(up);
        if (source) CFRelease(source);

        // 4. Wait ~50ms (10 x 5ms slices, cancellable by Esc) for the target app to read pasteboard.
        BOOL cancelled = NO;
        for (int i = 0; i < 10; i++) {
            if (cancel_check && cancel_check(cancel_ctx)) {
                cancelled = YES;
                break;
            }
            usleep(5000);
        }

        // 5. Restore original pasteboard ONLY if changeCount still equals our post-write count.
        restore_pasteboard_snapshot(pb, snapshot, postWriteCount);

        if (cancelled) {
            set_error(err_out, @"cancelled during clipboard paste");
            return CYPHER_DC_ERR_ABORTED;
        }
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
// Main-Queue-Safe Click-Through HUD NSPanel (Visible Over Screen Sharing)
// ============================================================================

static NSPanel *g_hud_panel = nil;
static NSTextField *g_hud_label = nil;
static CALayer *g_hud_dot_layer = nil;

static void hud_start_dot_pulse(void) {
    if (!g_hud_dot_layer) {
        return;
    }
    if ([g_hud_dot_layer animationForKey:@"cypherPulse"] != nil) {
        return;
    }
    CABasicAnimation *pulse = [CABasicAnimation animationWithKeyPath:@"opacity"];
    pulse.fromValue = @(1.0);
    pulse.toValue = @(0.38);
    pulse.duration = 1.1;
    pulse.autoreverses = YES;
    pulse.repeatCount = HUGE_VALF;
    pulse.timingFunction = [CAMediaTimingFunction functionWithName:kCAMediaTimingFunctionEaseInEaseOut];
    [g_hud_dot_layer addAnimation:pulse forKey:@"cypherPulse"];
}

static void hud_show_on_main(NSString *sessionLabel, NSString *status, NSString *detail) {
    if (NSApp == nil) {
        return;
    }

    if (!g_hud_panel) {
        NSRect initialRect = NSMakeRect(0, 0, 320, 32);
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
        content.layer.cornerRadius = 16.0;
        content.layer.backgroundColor = [[NSColor colorWithCalibratedRed:0.08 green:0.09 blue:0.11 alpha:0.90] CGColor];
        content.layer.borderWidth = 1.0;
        content.layer.borderColor = [[NSColor colorWithCalibratedWhite:1.0 alpha:0.16] CGColor];

        CALayer *dot = [CALayer layer];
        dot.frame = CGRectMake(12.0, 12.0, 8.0, 8.0);
        dot.cornerRadius = 4.0;
        dot.backgroundColor = [[NSColor colorWithCalibratedRed:0.20 green:0.83 blue:0.60 alpha:1.0] CGColor];
        [content.layer addSublayer:dot];

        NSTextField *label = [NSTextField labelWithString:@""];
        [label setLineBreakMode:NSLineBreakByTruncatingTail];
        [label setFrame:NSMakeRect(28.0, 7.0, 278.0, 18.0)];
        [label setAutoresizingMask:(NSViewWidthSizable | NSViewHeightSizable)];
        [content addSubview:label];

        [panel setContentView:content];
        g_hud_panel = panel;
        g_hud_label = label;
        g_hud_dot_layer = dot;
    }

    NSMutableString *primary = [NSMutableString string];
    if (sessionLabel.length > 0) {
        [primary appendString:sessionLabel];
        [primary appendString:@" · "];
    }
    [primary appendString:(status.length > 0 ? status : @"Desktop control active")];
    if (detail.length > 0) {
        [primary appendString:@" — "];
        [primary appendString:detail];
    }

    NSMutableAttributedString *attr = [[NSMutableAttributedString alloc]
        initWithString:primary
            attributes:@{
                NSFontAttributeName: [NSFont systemFontOfSize:12.0 weight:NSFontWeightMedium],
                NSForegroundColorAttributeName: [NSColor colorWithCalibratedWhite:0.96 alpha:1.0],
            }];
    NSAttributedString *hint = [[NSAttributedString alloc]
        initWithString:@"  ·  Esc to stop"
            attributes:@{
                NSFontAttributeName: [NSFont systemFontOfSize:11.5 weight:NSFontWeightRegular],
                NSForegroundColorAttributeName: [NSColor colorWithCalibratedWhite:0.66 alpha:1.0],
            }];
    [attr appendAttributedString:hint];

    [g_hud_label setAttributedStringValue:attr];
    [g_hud_label sizeToFit];

    CGFloat textW = g_hud_label.frame.size.width;
    CGFloat pillW = fmin(fmax(textW + 42.0, 200.0), 560.0);
    CGFloat pillH = 32.0;

    NSScreen *screen = [NSScreen mainScreen] ?: [[NSScreen screens] firstObject];
    NSRect visible = screen ? screen.visibleFrame : NSMakeRect(0, 0, 1440, 900);
    // Anchor top-left below the menu bar so centered window toolbars stay unobstructed.
    CGFloat x = visible.origin.x + 14.0;
    CGFloat y = NSMaxY(visible) - pillH - 12.0;

    [g_hud_panel setFrame:NSMakeRect(x, y, pillW, pillH) display:YES];
    [g_hud_label setFrame:NSMakeRect(28.0, 7.0, pillW - 42.0, 18.0)];
    [g_hud_panel setIgnoresMouseEvents:YES];
    hud_start_dot_pulse();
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
        void (^hideBlock)(void) = ^{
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
        if (NSApp == nil || !isfinite(x) || !isfinite(y)) {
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
        if (NSApp == nil || !isfinite(x) || !isfinite(y)) {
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
        if (NSApp == nil || !isfinite(x) || !isfinite(y)) {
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
        if (NSApp == nil || !isfinite(x) || !isfinite(y)) {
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
        if (NSApp == nil || !isfinite(x) || !isfinite(y) || !isfinite(w) || !isfinite(h) ||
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

        if (NSApp == nil) {
            return;
        }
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
