// Strictly READ-ONLY native probe against the real production bridge.m.
//
// Safety invariants enforced at compile time and runtime:
// - Compiled with CYPHER_DC_NO_SYSTEM_INPUT=1 (no global CGEventPost driver).
// - CGEventPost fails compilation via _Static_assert.
// - CGEventPostToPid aborts immediately if ever reached.
// - admit() callback unconditionally aborts if any delivery is attempted.
// - Never activates apps, never calls enforce_bg_focus, never sends input,
//   never mutates clipboard, and never prints private document/note text.
// - Excludes Cypher / Cypher Dev and sensitive password-manager apps.
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <stdio.h>
#import <stdlib.h>

static void forbidden_post_to_pid(pid_t pid, CGEventRef event) {
    (void)pid;
    (void)event;
    fprintf(stderr, "FATAL: read-only probe attempted CGEventPostToPid!\n");
    abort();
}

#define CGEventPostToPid forbidden_post_to_pid
#define CGEventPost(...) _Static_assert(0, "global CGEventPost forbidden in read-only probe")
#define CYPHER_DC_NO_SYSTEM_INPUT 1
#import "../../crates/desktop-control/macos/bridge.m"
#undef CGEventPost
#undef CGEventPostToPid

static bool never_cancel(void *ctx) {
    (void)ctx;
    return false;
}

static bool deny_all_admit(void *ctx, void (*send)(void *), void *block) {
    (void)ctx;
    (void)send;
    (void)block;
    fprintf(stderr, "FATAL: read-only probe attempted delivery through admit()!\n");
    abort();
}

// Bounded read-only raw AX node counter (never reads text values, caps at 5000 nodes / 2000ms).
static void count_raw_ax_nodes(AXUIElementRef elem, uint64_t deadline, int depth, int *count, int *maxDepth, int maxNodes) {
    if (!elem || *count >= maxNodes || depth > 48 || clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= deadline) {
        return;
    }
    (*count)++;
    if (depth > *maxDepth) *maxDepth = depth;
    AXUIElementSetMessagingTimeout(elem, 0.5f);
    CFTypeRef childrenRef = NULL;
    if (AXUIElementCopyAttributeValue(elem, kAXChildrenAttribute, &childrenRef) != kAXErrorSuccess || !childrenRef) {
        return;
    }
    NSArray *children = CFBridgingRelease(childrenRef);
    if (![children isKindOfClass:NSArray.class]) return;
    for (id child in children) {
        if (*count >= maxNodes || clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= deadline) break;
        AXUIElementRef ax = as_ax(child);
        if (ax) {
            count_raw_ax_nodes(ax, deadline, depth + 1, count, maxDepth, maxNodes);
        }
    }
}

static int count_bulk_hierarchy_nodes(AXUIElementRef axWin) {
    const CypherSpiTable *spi = cypher_spi();
    if (!axWin || !spi->AXUIElementCopyHierarchy || !spi->kArrayAttributesKey) return -1;
    AXUIElementSetMessagingTimeout(axWin, 1.5f);
    NSArray *attrs = @[(__bridge NSString *)kAXRoleAttribute, (__bridge NSString *)kAXChildrenAttribute];
    NSMutableDictionary *options = [NSMutableDictionary dictionary];
    options[(__bridge NSString *)spi->kArrayAttributesKey] = @[(__bridge NSString *)kAXChildrenAttribute];
    if (spi->kMaxArrayCountKey) {
        options[(__bridge NSString *)spi->kMaxArrayCountKey] = @5000;
    }
    options[@"AXCHMD"] = @48;
    CFTypeRef raw = NULL;
    AXError err = spi->AXUIElementCopyHierarchy(
        axWin, (__bridge CFArrayRef)attrs, (__bridge CFDictionaryRef)options, &raw);
    if (err != kAXErrorSuccess || !raw) {
        if (raw) CFRelease(raw);
        return -1;
    }
    int count = (CFGetTypeID(raw) == CFDictionaryGetTypeID())
        ? (int)CFDictionaryGetCount((CFDictionaryRef)raw)
        : -1;
    CFRelease(raw);
    return count;
}

static int count_json_tree_nodes(NSDictionary *node) {
    if (![node isKindOfClass:NSDictionary.class]) return 0;
    int total = 1;
    NSArray *children = node[@"children"];
    if ([children isKindOfClass:NSArray.class]) {
        for (id child in children) {
            total += count_json_tree_nodes(child);
        }
    }
    return total;
}

static BOOL is_allowed_probe_bundle(NSString *bundleId) {
    if (!bundleId.length) return NO;
    NSString *lower = bundleId.lowercaseString;
    // Never probe Cypher instances or sensitive apps.
    if ([lower hasPrefix:@"ai.mvp-lab.cypher"]) return NO;
    if ([lower containsString:@"1password"] || [lower containsString:@"bitwarden"] ||
        [lower containsString:@"keychain"] || [lower containsString:@"passwords"] ||
        [lower containsString:@"securityagent"]) {
        return NO;
    }
    NSSet<NSString *> *targets = [NSSet setWithArray:@[
        @"com.apple.maps",
        @"com.apple.finder",
        @"com.apple.safari",
        @"com.apple.notes",
        @"com.apple.systempreferences",
        @"com.apple.preview",
        @"com.apple.activitymonitor",
        @"com.apple.terminal",
    ]];
    return [targets containsObject:lower];
}

int main(void) {
    @autoreleasepool {
        const char *blocked[] = {
            "com.1password.1password",
            "com.agilebits.onepassword7",
            "com.bitwarden.desktop",
            "com.apple.Passwords",
            "com.apple.keychainaccess",
            "com.apple.SecurityAgent",
        };
        size_t blockedLen = sizeof(blocked) / sizeof(blocked[0]);

        uint32_t frontBefore = 0;
        char *frontBundleBefore = NULL;
        char *frontNameBefore = NULL;
        cypher_dc_frontmost_app(&frontBefore, &frontBundleBefore, &frontNameBefore, NULL);
        NSInteger pasteCountBefore = [NSPasteboard generalPasteboard].changeCount;

        bool ax = false, sr = false, macos14 = false;
        cypher_dc_tcc_status(&ax, &sr, &macos14);
        uint32_t modTaps = 0;
        cypher_dc_count_modifying_keyboard_taps(&modTaps, NULL);

        char *spiJson = NULL;
        cypher_dc_spi_capabilities(&spiJson, NULL);

        NSString *sysDecSummary = nil;
        BOOL sysDecActive = system_decision_active_with_summary(&sysDecSummary);

        printf("=== PILLAR 1: READ-ONLY REAL-APP NATIVE PROBE ===\n");
        printf("TCC: macos14=%d accessibility=%d screen_recording=%d modifying_taps=%u\n",
               macos14, ax, sr, modTaps);
        printf("SPI: %s\n", spiJson ?: "(null)");
        printf("Before: frontmost_pid=%u (%s / %s) clipboard_changeCount=%ld\n",
               frontBefore, frontNameBefore ?: "?", frontBundleBefore ?: "?", (long)pasteCountBefore);
        printf("SystemBrokerDecisionActive: %d summary=%s\n",
               sysDecActive, sysDecSummary ? sysDecSummary.UTF8String : "(none)");
        if (spiJson) cypher_dc_free_string(spiJson);

        if (!ax) {
            fprintf(stderr, "ERROR: Accessibility permission not granted in this process\n");
            return 2;
        }

        char *listJson = NULL;
        char *listErr = NULL;
        CypherDcStatus listStatus = cypher_dc_list_windows(
            (uint32_t)getpid(), blocked, blockedLen, &listJson, &listErr);
        if (listStatus != CYPHER_DC_OK || !listJson) {
            fprintf(stderr, "ERROR: cypher_dc_list_windows failed (%d): %s\n",
                    listStatus, listErr ?: "(null)");
            return 3;
        }
        NSData *listData = [NSData dataWithBytesNoCopy:listJson length:strlen(listJson) freeWhenDone:YES];
        NSArray *windows = [NSJSONSerialization JSONObjectWithData:listData options:0 error:nil];
        printf("Visible non-blocked windows total: %lu\n", (unsigned long)windows.count);
        for (NSDictionary *w in windows) {
            NSDictionary *b = w[@"bounds"];
            printf("  [visible] app=%s bundle=%s pid=%u wid=%u layer=%d rect=(%.0f,%.0f %.0fx%.0f)\n",
                   [w[@"appName"] UTF8String] ?: "?",
                   [w[@"bundleId"] UTF8String] ?: "?",
                   [w[@"pid"] unsignedIntValue],
                   [w[@"windowId"] unsignedIntValue],
                   [w[@"layer"] intValue],
                   [b[@"x"] doubleValue], [b[@"y"] doubleValue],
                   [b[@"width"] doubleValue], [b[@"height"] doubleValue]);
        }

        int probedCount = 0;
        uint64_t gen = 1;
        for (NSDictionary *w in windows) {
            NSString *bundleId = w[@"bundleId"];
            if (!is_allowed_probe_bundle(bundleId)) continue;
            uint32_t wid = [w[@"windowId"] unsignedIntValue];
            uint32_t pid = [w[@"pid"] unsignedIntValue];
            NSString *appName = w[@"appName"] ?: @"?";
            NSDictionary *bounds = w[@"bounds"];
            double x = [bounds[@"x"] doubleValue];
            double y = [bounds[@"y"] doubleValue];
            double bw = [bounds[@"width"] doubleValue];
            double bh = [bounds[@"height"] doubleValue];
            int layer = [w[@"layer"] intValue];
            if (layer != 0 || bw < 80.0 || bh < 80.0) continue;

            probedCount++;
            printf("\n--- [%d] %s (%s) pid=%u wid=%u bounds=(%.0f,%.0f %.0fx%.0f) ---\n",
                   probedCount, appName.UTF8String, bundleId.UTF8String, pid, wid, x, y, bw, bh);

            // 1. cypher_dc_resolve_window (window_info)
            char *winJson = NULL;
            char *winErr = NULL;
            CypherDcStatus winStatus = cypher_dc_resolve_window(wid, &winJson, &winErr);
            printf("  resolve_window: status=%d err=%s\n", winStatus, winErr ?: "(none)");
            if (winJson) cypher_dc_free_string(winJson);
            if (winErr) cypher_dc_free_string(winErr);

            // 2. Count raw AX tree size (read-only, bulk SPI + recursive fallback capped at 5000 nodes / 2000ms)
            AXUIElementRef rawAxWin = copy_ax_window_for_cg_window_unscoped((pid_t)pid, (CGWindowID)wid);
            CGWindowID resolvedHostWid = 0;
            if (!rawAxWin) {
                AXUIElementRef hostAx = copy_ax_host_window_for_attached_cg_window((pid_t)pid, (CGWindowID)wid);
                if (hostAx) {
                    cypher_spi()->AXUIElementGetWindow(hostAx, &resolvedHostWid);
                    CFRelease(hostAx);
                }
            }
            int rawNodes = 0, rawDepth = 0, bulkNodes = -1;
            if (rawAxWin) {
                bulkNodes = count_bulk_hierarchy_nodes(rawAxWin);
                uint64_t dl = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + 2000000000ULL;
                count_raw_ax_nodes(rawAxWin, dl, 0, &rawNodes, &rawDepth, 5000);
                CFRelease(rawAxWin);
            }
            printf("  raw_ax_tree: bulk_entries=%d walked_nodes=%d%s max_depth=%d attached_host_wid=%u\n",
                   bulkNodes, rawNodes, rawNodes >= 5000 ? "+" : "", rawDepth, resolvedHostWid);

            // 3. Enter read-only pinned scope (foreground=false, deny_all_admit)
            CypherDcTargetWindow target = {
                .pid = pid,
                .window_id = wid,
                .origin_x = x,
                .origin_y = y,
                .width = bw,
                .height = bh,
                .epoch = cypher_dc_process_epoch((pid_t)pid),
                .surface = 0,
            };
            bool entered = cypher_dc_enter(target, bundleId.UTF8String, false, never_cancel, deny_all_admit, NULL);
            printf("  scope_enter: ok=%d epoch=%llu\n", entered, (unsigned long long)target.epoch);
            if (!entered) continue;

            // 4. cypher_dc_resolve_surface
            double t0 = NSProcessInfo.processInfo.systemUptime;
            char *surfJson = NULL;
            char *surfErr = NULL;
            CypherDcStatus surfStatus = cypher_dc_resolve_surface(&surfJson, &surfErr);
            double surfMs = (NSProcessInfo.processInfo.systemUptime - t0) * 1000.0;
            NSDictionary *surfDict = nil;
            if (surfJson) {
                NSData *sd = [NSData dataWithBytes:surfJson length:strlen(surfJson)];
                surfDict = [NSJSONSerialization JSONObjectWithData:sd options:0 error:nil];
            }
            printf("  resolve_surface: status=%d ms=%.1f kind=%s wid=%u rootId=%u blocking=%d decision=%s err=%s\n",
                   surfStatus,
                   surfMs,
                   [surfDict[@"kind"] UTF8String] ?: "(null)",
                   [surfDict[@"windowId"] unsignedIntValue],
                   [surfDict[@"rootId"] unsignedIntValue],
                   [surfDict[@"blocking"] boolValue],
                   [surfDict[@"decision"] UTF8String] ?: "(none)",
                   surfErr ?: "(none)");
            if (surfDict[@"decisionPrompt"]) {
                NSDictionary *dp = surfDict[@"decisionPrompt"];
                NSArray *btns = dp[@"buttons"];
                printf("  decisionPrompt: summary=\"%s\" title=\"%s\" buttons=[%s]\n",
                       [dp[@"summary"] UTF8String] ?: "",
                       [dp[@"title"] UTF8String] ?: "",
                       btns ? [[btns componentsJoinedByString:@", "] UTF8String] : "");
            }

            // 5. cypher_dc_inspect_ui
            double t1 = NSProcessInfo.processInfo.systemUptime;
            char *insJson = NULL;
            char *insErr = NULL;
            CypherDcStatus insStatus = cypher_dc_inspect_ui(
                wid, gen++, 16, 400, (uint32_t)getpid(), blocked, blockedLen, &insJson, &insErr);
            double insMs = (NSProcessInfo.processInfo.systemUptime - t1) * 1000.0;
            int insNodes = 0;
            if (insJson) {
                NSData *idData = [NSData dataWithBytes:insJson length:strlen(insJson)];
                NSDictionary *insDict = [NSJSONSerialization JSONObjectWithData:idData options:0 error:nil];
                insNodes = count_json_tree_nodes(insDict[@"root"]);
                cypher_dc_free_string(insJson);
            }
            printf("  inspect_ui: status=%d ms=%.1f json_nodes=%d err=%s\n",
                   insStatus, insMs, insNodes, insErr ?: "(none)");
            if (insErr) cypher_dc_free_string(insErr);

            // 6. cypher_dc_system_plan at interior point (and diagnose any -1 via verify_target_point_safety)
            double midX = x + bw * 0.5;
            double midY = y + bh * 0.5;
            double t2 = NSProcessInfo.processInfo.systemUptime;
            int32_t planMid = cypher_dc_system_plan(midX, midY, blocked, blockedLen);
            double planMs = (NSProcessInfo.processInfo.systemUptime - t2) * 1000.0;
            char *planDiagErr = NULL;
            BOOL isEmbedded = NO;
            CypherDcStatus diagStatus = verify_target_point_safety(
                (pid_t)pid, (CGWindowID)wid, CGPointMake(midX, midY),
                (uint32_t)getpid(), build_blocked_set(blocked, blockedLen),
                NULL, &isEmbedded, &planDiagErr);
            printf("  system_plan(%.0f,%.0f): plan=%d ms=%.1f embedded=%d diag_status=%d diag_err=%s\n",
                   midX, midY, planMid, planMs, isEmbedded, diagStatus, planDiagErr ?: "(none)");
            if (planDiagErr) cypher_dc_free_string(planDiagErr);

            // Also probe upper-left interior (25%, 25%) and lower-right interior (75%, 75%)
            double q1x = x + bw * 0.25, q1y = y + bh * 0.25;
            double q3x = x + bw * 0.75, q3y = y + bh * 0.75;
            int32_t planQ1 = cypher_dc_system_plan(q1x, q1y, blocked, blockedLen);
            int32_t planQ3 = cypher_dc_system_plan(q3x, q3y, blocked, blockedLen);
            printf("  system_plan_grid: Q1(%.0f,%.0f)=%d Q3(%.0f,%.0f)=%d\n",
                   q1x, q1y, planQ1, q3x, q3y, planQ3);

            if (surfJson) cypher_dc_free_string(surfJson);
            if (surfErr) cypher_dc_free_string(surfErr);
            cypher_dc_leave();
            cypher_dc_ax_clear_refs();
        }

        uint32_t frontAfter = 0;
        char *frontBundleAfter = NULL;
        char *frontNameAfter = NULL;
        cypher_dc_frontmost_app(&frontAfter, &frontBundleAfter, &frontNameAfter, NULL);
        NSInteger pasteCountAfter = [NSPasteboard generalPasteboard].changeCount;
        printf("\nAfter: frontmost_pid=%u (%s / %s) clipboard_changeCount=%ld\n",
               frontAfter, frontNameAfter ?: "?", frontBundleAfter ?: "?", (long)pasteCountAfter);
        printf("Invariants: focus_unchanged=%d clipboard_unchanged=%d probed_windows=%d\n",
               frontBefore == frontAfter, pasteCountBefore == pasteCountAfter, probedCount);

        if (frontBundleBefore) cypher_dc_free_string(frontBundleBefore);
        if (frontNameBefore) cypher_dc_free_string(frontNameBefore);
        if (frontBundleAfter) cypher_dc_free_string(frontBundleAfter);
        if (frontNameAfter) cypher_dc_free_string(frontNameAfter);
        return (frontBefore == frontAfter && pasteCountBefore == pasteCountAfter) ? 0 : 1;
    }
}
