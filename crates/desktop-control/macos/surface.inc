// Included by bridge.m. Only run inside a pinned, approved operation.
// Shallow window & attached-layer surface resolver: inspects only AXWindows,
// AXFocusedWindow, AXMainWindow, and shallow attached layers (AXSheet, AXDialog,
// AXAlert, AXPopover). Never walks document, web, map, scroll, table, outline,
// or deep content subtrees, and never fails merely because an app has >600 AX
// nodes, depth >24, or decorative elements with wid == 0.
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
    return direct_ax_owner(ax, pid) && spi->AXUIElementGetWindow &&
        !spi->AXUIElementGetWindow(ax, &wid) ? wid : 0;
}

static id surface_attr(AXUIElementRef ax, CFStringRef attr) {
    CFTypeRef value = NULL;
    if (!ax || AXUIElementCopyAttributeValue(ax, attr, &value)) return nil;
    return CFBridgingRelease(value);
}

static BOOL surface_window_bounds(CGWindowID wid, pid_t pid, BOOL allowElevatedLayer, NSDictionary **frame) {
    if (!wid) return NO;
    NSDictionary *win = window_info(wid);
    if (!win || [win[@"pid"] intValue] != pid || !approved_bundle(win[@"bundleId"]) ||
        ![win[@"isOnScreen"] boolValue]) {
        return NO;
    }
    int layer = [win[@"layer"] intValue];
    if (allowElevatedLayer ? (layer < 0 || layer > 10) : (layer != 0)) {
        return NO;
    }
    NSDictionary *bounds = win[@"bounds"];
    if (!bounds) return NO;
    if (frame) *frame = bounds;
    return YES;
}

// Prove live parent chain containment for attached sheets/dialogs/popovers.
// Decorative intermediate containers may report wid == 0; allow wid == 0 or
// wid == resolvedWid while still requiring direct ownership and reaching root.
static BOOL surface_member(NSDictionary *resolved, AXUIElementRef elem, pid_t pid) {
    if ([resolved[@"kind"] isEqual:@"window"]) return YES;
    id cursor = (__bridge id)elem;
    id root = resolved[@"element"];
    CGWindowID resolvedWid = [resolved[@"windowId"] unsignedIntValue];
    for (unsigned n = 0; n < 32 && !cancelled(); ++n) {
        if ([cursor isEqual:root]) return YES;
        CGWindowID curWid = surface_id(cursor, pid);
        if (curWid != 0 && curWid != resolvedWid) return NO;
        id parent = surface_attr(as_ax(cursor), kAXParentAttribute);
        if (!direct_ax_owner(as_ax(parent), pid)) return NO;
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
        previous = @[identity, @(++surface_serial)];
        surface_handles[@(wid)] = previous;
    }
    uint64_t stamp = [previous.lastObject unsignedLongLongValue];
    os_unfair_lock_unlock(&surface_lock);
    return stamp;
}

static BOOL is_system_broker_bundle(NSString *bundle) {
    if (!bundle.length) return NO;
    static NSSet<NSString *> *brokers = nil;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        brokers = [NSSet setWithArray:@[
            @"com.apple.securityagent",
            @"com.apple.coreservicesuiagent",
            @"com.apple.usernotificationcenter",
            @"com.apple.usernotifications.usernotificationsui",
            @"com.apple.localauthentication.uiagent",
            @"com.apple.tccuiservice",
        ]];
    });
    return [brokers containsObject:bundle.lowercaseString];
}

// Detect genuine macOS security / TCC / authentication broker dialogs via
// process and CGWindow metadata only (never inspecting foreign AX trees).
// Optionally returns a sanitized summary string for the UI pause card.
static BOOL system_decision_active_with_summary(NSString **summaryOut) {
    static _Atomic int32_t pendingBroker;
    NSArray<NSString *> *activeCheckedBrokers = @[
        @"com.apple.SecurityAgent",
        @"com.apple.CoreServicesUIAgent",
        @"com.apple.UserNotificationCenter",
        @"com.apple.usernotifications.UserNotificationsUI",
        @"com.apple.LocalAuthentication.UIAgent",
        @"com.apple.TCCUIService",
    ];
    // Brokers that only display visible dialog-sized windows when prompting the user.
    NSSet<NSString *> *alwaysDialogBrokers = [NSSet setWithArray:@[
        @"com.apple.SecurityAgent",
        @"com.apple.UserNotificationCenter",
        @"com.apple.LocalAuthentication.UIAgent",
        @"com.apple.TCCUIService",
    ]];

    NSArray *onScreenRows = nil;
    BOOL loadedRows = NO;

    for (NSString *bundle in activeCheckedBrokers) {
        for (NSRunningApplication *agent in [NSRunningApplication runningApplicationsWithBundleIdentifier:bundle]) {
            if (agent.terminated || agent.processIdentifier <= 0) continue;
            pid_t agentPid = agent.processIdentifier;
            NSString *label = ([bundle isEqualToString:@"com.apple.SecurityAgent"] ||
                               [bundle isEqualToString:@"com.apple.LocalAuthentication.UIAgent"])
                ? @"macOS Authentication Prompt"
                : @"macOS Permission Prompt";
            if (agent.active) {
                atomic_store(&pendingBroker, agentPid);
                if (summaryOut) *summaryOut = label;
                return YES;
            }
            BOOL isPending = (agentPid == atomic_load(&pendingBroker));
            BOOL checkVisibleDialog = isPending || [alwaysDialogBrokers containsObject:bundle];
            if (!checkVisibleDialog) continue;

            if (!loadedRows) {
                onScreenRows = CFBridgingRelease(CGWindowListCopyWindowInfo(
                    kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, 0));
                loadedRows = YES;
            }
            if (!onScreenRows) {
                if (isPending) {
                    if (summaryOut) *summaryOut = label;
                    return YES;
                }
                continue;
            }
            BOOL visiblePrompt = NO;
            for (NSDictionary *row in onScreenRows) {
                if ([row[(__bridge id)kCGWindowOwnerPID] intValue] != agentPid) continue;
                int layer = [row[(__bridge id)kCGWindowLayer] intValue];
                double alpha = [row[(__bridge id)kCGWindowAlpha] doubleValue];
                if (layer < 0 || alpha <= 0.01) continue;
                NSDictionary *bd = row[(__bridge id)kCGWindowBounds];
                CGRect r = CGRectZero;
                if (bd && CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)bd, &r) &&
                    r.size.width >= 100.0 && r.size.height >= 50.0) {
                    visiblePrompt = YES;
                    break;
                }
            }
            if (visiblePrompt) {
                atomic_store(&pendingBroker, agentPid);
                if (summaryOut) *summaryOut = label;
                return YES;
            }
            if (isPending) {
                int32_t expected = agentPid;
                atomic_compare_exchange_strong(&pendingBroker, &expected, 0);
            }
        }
    }
    return NO;
}

static BOOL system_decision_active(void) {
    return system_decision_active_with_summary(NULL);
}

// ============================================================================
// Redacted Prompt Summary Sanitization & Tightened Decision Classifier
// ============================================================================

static NSString *sanitize_prompt_fragment(NSString *raw, NSUInteger maxChars) {
    if (!raw.length || maxChars == 0) return nil;
    NSMutableString *clean = [NSMutableString stringWithCapacity:MIN(raw.length, maxChars + 4)];
    BOOL lastSpace = YES;
    NSCharacterSet *ctrl = [NSCharacterSet controlCharacterSet];
    NSCharacterSet *ws = [NSCharacterSet whitespaceAndNewlineCharacterSet];
    NSUInteger len = raw.length;
    for (NSUInteger i = 0; i < len && clean.length < maxChars; i++) {
        unichar ch = [raw characterAtIndex:i];
        if ([ws characterIsMember:ch] || [ctrl characterIsMember:ch]) {
            if (!lastSpace && clean.length < maxChars) {
                [clean appendString:@" "];
                lastSpace = YES;
            }
            continue;
        }
        [clean appendFormat:@"%C", ch];
        lastSpace = NO;
    }
    NSString *trimmed = [clean stringByTrimmingCharactersInSet:ws];
    if (!trimmed.length) return nil;
    if (trimmed.length >= maxChars && raw.length > maxChars) {
        NSUInteger cut = maxChars > 3 ? (maxChars - 1) : maxChars;
        trimmed = [[trimmed substringToIndex:MIN(trimmed.length, cut)] stringByAppendingString:@"\u2026"];
    }
    return trimmed;
}

static NSString *fold_for_decision(NSString *raw) {
    if (!raw.length) return @"";
    NSString *folded = [raw stringByFoldingWithOptions:(NSCaseInsensitiveSearch |
                                                        NSDiacriticInsensitiveSearch |
                                                        NSWidthInsensitiveSearch)
                                                locale:nil].lowercaseString;
    // Normalize curly apostrophes to straight apostrophe for consistent phrase checks.
    folded = [folded stringByReplacingOccurrencesOfString:@"\u2019" withString:@"'"];
    folded = [folded stringByReplacingOccurrencesOfString:@"\u2018" withString:@"'"];
    return folded ?: @"";
}

static BOOL contains_any(NSString *haystack, NSArray<NSString *> *needles) {
    if (!haystack.length) return NO;
    for (NSString *n in needles) {
        if ([haystack containsString:n]) return YES;
    }
    return NO;
}

static BOOL has_consent_cue(NSString *folded) {
    return contains_any(folded, @[
        @"allow", @"don't allow", @"deny", @"enable", @"turn on", @"not now",
        @"permission", @"consent", @"authorize", @"authorise", @"authorization",
        @"authorisation", @"grant access", @"would like to", @"wants to",
        @"privacy", @"open system settings", @"open system preferences",
        @"while using", @"ask next time", @"always allow", @"allow once",
        @"允许", @"不允许", @"拒絕", @"拒绝", @"开启", @"開啟", @"启用", @"啟用",
        @"暂不", @"暫不", @"以后再说", @"以後再說", @"权限", @"權限", @"授权", @"授權",
        @"访问", @"訪問", @"存取", @"隐私", @"隱私",
        @"許可", @"許可しない", @"アクセス", @"使用する", @"使用を許可",
        @"허용", @"허용 안 함", @"권한", @"접근",
        @"erlaub", @"zulassen", @"verwenden", @"zugriff", @"berechtigung",
        @"autoriser", @"autorisation", @"refuser", @"acces",
        @"autorizar", @"permitir", @"no permitir", @"acceso", @"permiso",
        @"consenti", @"consenso", @"разреш", @"доступ", @"toestaan",
        @"izin ver", @"السماح", @"अनुमति",
    ]);
}

static BOOL is_ordinary_file_location_phrase(NSString *folded) {
    return contains_any(folded, @[
        @"save location", @"choose location", @"select location", @"folder location",
        @"download location", @"file location", @"export location", @"output location",
        @"storage location", @"search location", @"enter location", @"enter a location",
        @"保存位置", @"存储位置", @"下載位置", @"下载位置", @"文件位置", @"搜索位置",
    ]);
}

static BOOL is_allow_button_label(NSString *folded) {
    if (!folded.length) return NO;
    return [folded isEqualToString:@"allow"] ||
           [folded isEqualToString:@"allow once"] ||
           [folded hasPrefix:@"allow while using"] ||
           [folded isEqualToString:@"always allow"] ||
           [folded isEqualToString:@"enable"] ||
           [folded hasPrefix:@"enable "] ||
           [folded isEqualToString:@"ok"] ||
           [folded isEqualToString:@"continue"] ||
           [folded isEqualToString:@"open system settings"] ||
           [folded isEqualToString:@"open system preferences"] ||
           [folded isEqualToString:@"允许"] ||
           [folded isEqualToString:@"始终允许"] ||
           [folded isEqualToString:@"使用app期间允许"] ||
           [folded isEqualToString:@"开启"] ||
           [folded hasPrefix:@"开启"] ||
           [folded isEqualToString:@"許可"] ||
           [folded isEqualToString:@"허용"] ||
           [folded isEqualToString:@"erlauben"] ||
           [folded isEqualToString:@"autoriser"] ||
           [folded isEqualToString:@"permitir"];
}

static BOOL is_deny_button_label(NSString *folded) {
    if (!folded.length) return NO;
    return [folded isEqualToString:@"don't allow"] ||
           [folded isEqualToString:@"do not allow"] ||
           [folded isEqualToString:@"deny"] ||
           [folded isEqualToString:@"disallow"] ||
           [folded isEqualToString:@"not now"] ||
           [folded isEqualToString:@"block"] ||
           [folded isEqualToString:@"不允许"] ||
           [folded isEqualToString:@"拒绝"] ||
           [folded isEqualToString:@"暂不"] ||
           [folded isEqualToString:@"以后再说"] ||
           [folded isEqualToString:@"許可しない"] ||
           [folded isEqualToString:@"허용 안 함"] ||
           [folded isEqualToString:@"nicht erlauben"] ||
           [folded isEqualToString:@"ne pas autoriser"] ||
           [folded isEqualToString:@"no permitir"];
}

// Single-string permission/consent signal detector. Tightened so ordinary words
// like "Save Location", "Search location", "Allow wrapping", "Confirm quantity",
// or "保存副本" NEVER false-positive.
static NSString *decision_signal(NSString *label) {
    if (!label.length) return nil;
    NSString *s = fold_for_decision(label);
    if (!s.length) return nil;

    // 1. Notifications permission/consent.
    if (contains_any(s, @[
        @"enable notifications", @"allow notifications", @"send you notifications",
        @"send notifications", @"turn on notifications", @"would like to send you notifications",
        @"wants to send notifications", @"notification permission",
        @"开启通知", @"開啟通知", @"允许通知", @"允許通知", @"发送通知", @"發送通知", @"通知权限", @"通知權限",
        @"通知を許可", @"通知の送信", @"알림 허용", @"알림을 보내",
        @"mitteilungen erlauben", @"benachrichtigungen aktivieren", @"benachrichtigungen senden",
        @"autoriser les notifications", @"envoyer des notifications",
        @"permitir notificaciones", @"enviar notificaciones",
        @"разрешить уведомления", @"отправлять уведомления",
    ])) {
        return @"notifications";
    }
    if (contains_any(s, @[@"notification", @"通知", @"알림", @"benachrichtigung", @"notificaci",
                          @"notifica", @"уведомлен", @"melding"]) && has_consent_cue(s)) {
        return @"notifications";
    }

    // 2. Location permission/consent (excluding ordinary file/search location UI).
    if (!is_ordinary_file_location_phrase(s)) {
        if (contains_any(s, @[
            @"location services", @"use your current location", @"use your location",
            @"access your location", @"access location", @"allow location", @"enable location",
            @"location permission", @"precise location", @"while using the app",
            @"位置信息", @"位置情報", @"定位权限", @"定位權限", @"定位服务", @"定位服務",
            @"允许定位", @"允許定位", @"使用您的位置", @"访问您的位置", @"訪問您的位置",
            @"standort verwenden", @"standortzugriff", @"autoriser la localisation",
            @"위치 정보", @"위치 접근", @"ubicacion",
        ]) && (has_consent_cue(s) || contains_any(s, @[
            @"location services", @"use your current location", @"use your location",
            @"access your location", @"allow location", @"enable location",
            @"location permission", @"while using the app",
            @"定位权限", @"定位權限", @"定位服务", @"定位服務", @"允许定位", @"允許定位",
            @"使用您的位置", @"访问您的位置", @"standort verwenden", @"standortzugriff",
            @"autoriser la localisation", @"位置情報を許可",
        ]))) {
            return @"location";
        }
        if (contains_any(s, @[@"location", @"定位", @"位置", @"所在地", @"위치",
                              @"standort", @"localis", @"ubicacion", @"localiza", @"местополож"]) &&
            has_consent_cue(s)) {
            return @"location";
        }
    }

    // 3. Explicit TCC / privacy / authentication resources.
    // Strong self-contained auth/TCC phrases.
    if (contains_any(s, @[
        @"screen recording", @"screen and system audio", @"屏幕录制", @"屏幕錄製", @"录屏", @"錄屏",
        @"full disk access", @"完全磁盘访问", @"完全磁碟取用",
        @"control your computer", @"控制您的电脑", @"控制您的電腦",
        @"find devices on local networks", @"access your local network", @"本地网络", @"本地網絡",
        @"files and folders", @"access files in your", @"文件和文件夹",
        @"touch id", @"触控 id", @"觸控 id",
        @"enter your password", @"enter password", @"unlock with password",
        @"wants to use your confidential information", @"wants to make changes",
        @"keychain", @"钥匙串", @"鑰匙串", @"输入密码", @"輸入密碼", @"身份验证", @"身份驗證",
        @"privacyprompt", @"tccservice", @"authrequest",
    ])) {
        return @"sensitive";
    }

    // Privacy-sensitive device/data resources paired with a consent/permission cue.
    if (contains_any(s, @[
        @"camera", @"microphone", @"contacts", @"photos", @"photo library",
        @"calendars", @"calendar access", @"reminders", @"accessibility",
        @"bluetooth", @"local network", @"app tracking", @"track your activity",
        @"password", @"authenticate", @"authentication",
        @"相机", @"相機", @"摄像头", @"攝像頭", @"麦克风", @"麥克風",
        @"通讯录", @"通訊錄", @"相册", @"相冊", @"照片权限", @"照片權限",
        @"日历", @"日曆", @"提醒事项", @"提醒事項", @"辅助功能", @"輔助功能",
        @"蓝牙", @"藍牙", @"跟踪", @"跟蹤", @"密码", @"密碼",
        @"kamera", @"mikrofon", @"kontakte", @"fotos",
        @"камера", @"микрофон", @"контакты", @"пароль",
        @"カメラ", @"マイク", @"連絡先", @"写真", @"パスワード",
        @"카메라", @"마이크", @"연락처", @"사진", @"암호",
    ]) && has_consent_cue(s)) {
        return @"sensitive";
    }

    return nil;
}

static NSString *decision_category_title(NSString *decision) {
    if ([decision isEqualToString:@"notifications"]) return @"Notifications";
    if ([decision isEqualToString:@"location"]) return @"Location";
    if ([decision isEqualToString:@"sensitive"]) return @"Privacy / Authentication";
    if ([decision isEqualToString:@"system"]) return @"macOS System Prompt";
    return @"User Decision";
}

static NSDictionary *build_decision_prompt(
    NSString *decision,
    NSString *rawTitle,
    NSArray<NSString *> *rawButtons
) {
    NSString *title = sanitize_prompt_fragment(rawTitle, 80);
    NSMutableArray<NSString *> *buttons = [NSMutableArray array];
    NSMutableSet<NSString *> *seenButtons = [NSMutableSet set];
    for (NSString *b in rawButtons) {
        if (buttons.count >= 5) break;
        NSString *clean = sanitize_prompt_fragment(b, 40);
        if (!clean.length) continue;
        NSString *key = clean.lowercaseString;
        if ([seenButtons containsObject:key]) continue;
        [seenButtons addObject:key];
        [buttons addObject:clean];
    }

    NSString *heading = title.length ? title : decision_category_title(decision);
    NSString *summary = heading;
    if (buttons.count > 0) {
        NSString *joined = [buttons componentsJoinedByString:@" / "];
        summary = [NSString stringWithFormat:@"%@ (%@)", heading, joined];
    }
    summary = sanitize_prompt_fragment(summary, 160) ?: decision_category_title(decision);

    NSMutableDictionary *prompt = [NSMutableDictionary dictionaryWithDictionary:@{
        @"summary": summary,
    }];
    if (title.length) {
        prompt[@"title"] = title;
    }
    if (buttons.count > 0) {
        prompt[@"buttons"] = buttons;
    }
    return prompt;
}

// Classify an attached layer (AXSheet / AXDialog / AXAlert / AXPopover) using
// combined title/body/buttons/identifiers + AXSecureTextField + AXSystemDialog.
// Returns nil for ordinary non-permission dialogs/sheets/popovers.
static NSString *classify_surface_decision(
    NSArray<NSString *> *texts,
    NSArray<NSString *> *buttons,
    NSArray<NSString *> *identifiers,
    BOOL hasSecureField,
    BOOL isSystemDialog,
    NSDictionary **promptOut
) {
    if (promptOut) *promptOut = nil;

    NSString *firstTitle = nil;
    for (NSString *t in texts) {
        NSString *clean = sanitize_prompt_fragment(t, 80);
        if (clean.length) {
            firstTitle = clean;
            break;
        }
    }

    if (hasSecureField) {
        NSString *title = firstTitle ?: @"Password / Authentication";
        if (promptOut) *promptOut = build_decision_prompt(@"sensitive", title, buttons);
        return @"sensitive";
    }

    // Check identifiers first (e.g. privacyPrompt / TCCService).
    NSString *detected = nil;
    for (NSString *ident in identifiers) {
        NSString *sig = decision_signal(ident);
        if (sig) {
            detected = sig;
            break;
        }
    }

    // Check individual texts and buttons.
    if (!detected) {
        for (NSString *t in texts) {
            NSString *sig = decision_signal(t);
            if (sig) {
                detected = sig;
                if (![sig isEqualToString:@"sensitive"]) break;
            }
        }
    }
    if (!detected) {
        for (NSString *b in buttons) {
            NSString *sig = decision_signal(b);
            if (sig) {
                detected = sig;
                if (![sig isEqualToString:@"sensitive"]) break;
            }
        }
    }

    // Combine full text + button labels so split phrases like
    // title="Notifications" + buttons=["Not Now", "Enable Notifications"] or
    // title="Use Location?" + buttons=["Don't Allow", "Allow"] are classified accurately.
    if (!detected) {
        NSMutableArray<NSString *> *allParts = [NSMutableArray array];
        if (texts.count) [allParts addObjectsFromArray:texts];
        if (buttons.count) [allParts addObjectsFromArray:buttons];
        if (allParts.count > 0) {
            NSString *combined = [allParts componentsJoinedByString:@" "];
            detected = decision_signal(combined);
        }
    }

    // Explicit permission deny+allow button pair on an attached sheet/dialog/alert
    // (catches localized TCC/AppKit permission prompts even if body text is unusual).
    if (!detected && buttons.count >= 2) {
        BOOL hasAllowBtn = NO;
        BOOL hasDenyBtn = NO;
        for (NSString *b in buttons) {
            NSString *fb = fold_for_decision(b);
            if (is_deny_button_label(fb)) hasDenyBtn = YES;
            else if (is_allow_button_label(fb)) hasAllowBtn = YES;
        }
        if (hasAllowBtn && hasDenyBtn) {
            // Exclude plain "Not Now / Continue" marketing/onboarding sheets unless
            // a real privacy/permission keyword or explicit "Don't Allow" / "Deny" is present.
            BOOL strongDeny = NO;
            for (NSString *b in buttons) {
                NSString *fb = fold_for_decision(b);
                if ([fb isEqualToString:@"don't allow"] || [fb isEqualToString:@"do not allow"] ||
                    [fb isEqualToString:@"deny"] || [fb isEqualToString:@"不允许"] ||
                    [fb isEqualToString:@"拒绝"] || [fb isEqualToString:@"許可しない"] ||
                    [fb isEqualToString:@"허용 안 함"] || [fb isEqualToString:@"nicht erlauben"] ||
                    [fb isEqualToString:@"ne pas autoriser"] || [fb isEqualToString:@"no permitir"]) {
                    strongDeny = YES;
                    break;
                }
            }
            if (strongDeny) {
                detected = @"sensitive";
            }
        }
    }

    if (!detected && isSystemDialog) {
        detected = @"system";
    }

    if (!detected) {
        return nil;
    }

    if (promptOut) {
        *promptOut = build_decision_prompt(detected, firstTitle, buttons);
    }
    return detected;
}

static NSString *surface_kind(AXUIElementRef ax, NSString *role) {
    if ([role isEqual:@"AXSheet"]) return @"sheet";
    if ([role isEqual:@"AXPopover"]) return @"popover";
    if ([role isEqual:@"AXDialog"] || [role isEqual:@"AXAlert"]) return @"dialog";
    if (![role isEqual:@"AXWindow"]) return nil;
    NSString *sub = copy_ax_string_attr(ax, kAXSubroleAttribute);
    if ([sub isEqual:@"AXDialog"] || [sub isEqual:@"AXSystemDialog"] || [sub isEqual:@"AXAlert"] ||
        copy_ax_bool_attr(ax, kAXModalAttribute, NO)) return @"dialog";
    return @"window";
}

static BOOL is_attached_layer_role(NSString *role) {
    return [role isEqual:@"AXSheet"] || [role isEqual:@"AXDialog"] ||
           [role isEqual:@"AXAlert"] || [role isEqual:@"AXPopover"];
}

static BOOL is_deep_content_container_role(NSString *role) {
    return [role isEqual:@"AXWebArea"] || [role isEqual:@"AXTable"] ||
           [role isEqual:@"AXOutline"] || [role isEqual:@"AXBrowser"] ||
           [role isEqual:@"AXMap"] || [role isEqual:@"AXCanvas"] ||
           [role isEqual:@"AXLayoutArea"] || [role isEqual:@"AXList"];
}

// ============================================================================
// Bounded Shallow Inspection of Attached Layers ONLY (Never Main Documents)
// ============================================================================

typedef struct {
    pid_t pid;
    uint64_t deadline;
    unsigned left;
    BOOL hasSecureField;
    BOOL isSystemDialog;
    __unsafe_unretained NSMutableArray<NSString *> *texts;
    __unsafe_unretained NSMutableArray<NSString *> *buttons;
    __unsafe_unretained NSMutableArray<NSString *> *identifiers;
} AttachedInspect;

static void inspect_attached_layer(AttachedInspect *ctx, id element, unsigned depth) {
    if (cancelled() || depth > 6 || !ctx->left ||
        clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= ctx->deadline) {
        return;
    }
    ctx->left--;
    AXUIElementRef ax = as_ax(element);
    if (!ax || !direct_ax_owner(ax, ctx->pid)) {
        return;
    }
    AXUIElementSetMessagingTimeout(ax, 0.12f);
    NSString *role = copy_ax_string_attr(ax, kAXRoleAttribute);
    if (!role.length) return;

    NSString *subrole = copy_ax_string_attr(ax, kAXSubroleAttribute);
    if ([subrole isEqual:@"AXSystemDialog"]) {
        ctx->isSystemDialog = YES;
    }
    if ([role isEqual:@"AXSecureTextField"] || [subrole isEqual:@"AXSecureTextField"]) {
        ctx->hasSecureField = YES;
        return; // Never read value or descend into a secure text field.
    }

    NSString *ident = copy_ax_string_attr(ax, kAXIdentifierAttribute);
    if (ident.length && ctx->identifiers.count < 16) {
        [ctx->identifiers addObject:ident];
    }

    BOOL isButton = [role isEqual:@"AXButton"] || [role isEqual:@"AXRadioButton"] ||
                    [role isEqual:@"AXCheckBox"];
    if (isButton) {
        NSString *title = copy_ax_string_attr(ax, kAXTitleAttribute);
        if (!title.length) title = copy_ax_string_attr(ax, kAXDescriptionAttribute);
        if (title.length && ctx->buttons.count < 12) {
            [ctx->buttons addObject:title];
        }
        return; // Buttons do not need subtree descent.
    }

    if (depth == 0 || [role isEqual:@"AXStaticText"] || [role isEqual:@"AXHeading"]) {
        NSString *title = copy_ax_string_attr(ax, kAXTitleAttribute);
        NSString *desc = copy_ax_string_attr(ax, kAXDescriptionAttribute);
        NSString *val = [role isEqual:@"AXStaticText"] ? copy_ax_string_attr(ax, kAXValueAttribute) : nil;
        if (title.length && ctx->texts.count < 16) [ctx->texts addObject:title];
        if (val.length && ![val isEqualToString:title] && ctx->texts.count < 16) [ctx->texts addObject:val];
        if (desc.length && ![desc isEqualToString:title] && ![desc isEqualToString:val] && ctx->texts.count < 16) {
            [ctx->texts addObject:desc];
        }
    }

    // Never descend into editable text controls or deep content subtrees.
    if ([role isEqual:@"AXTextField"] || [role isEqual:@"AXTextArea"] ||
        [role isEqual:@"AXSearchField"] || [role isEqual:@"AXComboBox"] ||
        [role isEqual:@"AXStaticText"] || [role isEqual:@"AXImage"] ||
        is_deep_content_container_role(role)) {
        return;
    }

    CFTypeRef value = NULL;
    AXError status = AXUIElementCopyAttributeValue(ax, kAXChildrenAttribute, &value);
    NSArray *children = CFBridgingRelease(value);
    if (status != kAXErrorSuccess || ![children isKindOfClass:NSArray.class]) {
        return;
    }
    NSUInteger limit = MIN(children.count, (NSUInteger)32);
    for (NSUInteger i = 0; i < limit; i++) {
        if (cancelled() || !ctx->left || clock_gettime_nsec_np(CLOCK_UPTIME_RAW) >= ctx->deadline) {
            break;
        }
        inspect_attached_layer(ctx, children[i], depth + 1);
    }
}

static void evaluate_attached_node(NSMutableDictionary *node, pid_t pid) {
    NSMutableArray<NSString *> *texts = [NSMutableArray array];
    NSMutableArray<NSString *> *buttons = [NSMutableArray array];
    NSMutableArray<NSString *> *identifiers = [NSMutableArray array];
    AttachedInspect ctx = {
        .pid = pid,
        .deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + 250000000ULL,
        .left = 96,
        .hasSecureField = NO,
        .isSystemDialog = NO,
        .texts = texts,
        .buttons = buttons,
        .identifiers = identifiers,
    };
    inspect_attached_layer(&ctx, node[@"element"], 0);
    NSDictionary *prompt = nil;
    NSString *decision = classify_surface_decision(
        texts, buttons, identifiers, ctx.hasSecureField, ctx.isSystemDialog, &prompt);
    if (decision) {
        node[@"decision"] = decision;
        if (prompt) {
            node[@"decisionPrompt"] = prompt;
        }
    }
}

static void register_attached_layer(
    id layerElem,
    NSMutableDictionary *hostNode,
    pid_t pid,
    CGWindowID focusedWid,
    NSMutableDictionary *nodes,
    NSMutableArray *inlineAttached
) {
    AXUIElementRef ax = as_ax(layerElem);
    if (!ax || !direct_ax_owner(ax, pid)) return;
    AXUIElementSetMessagingTimeout(ax, 0.12f);
    NSString *role = copy_ax_string_attr(ax, kAXRoleAttribute);
    NSString *kind = surface_kind(ax, role);
    if (!kind || [kind isEqual:@"window"]) return;

    CGWindowID hostWid = [hostNode[@"windowId"] unsignedIntValue];
    CGWindowID layerWid = surface_id(layerElem, pid);

    if (layerWid != 0 && layerWid != hostWid) {
        if (nodes[@(layerWid)]) return;
        NSDictionary *frame = nil;
        if (!surface_window_bounds(layerWid, pid, YES, &frame)) {
            frame = copy_ax_bounds(ax);
            if (!frame) return;
        }
        BOOL blocks = ![kind isEqual:@"popover"] || focusedWid == layerWid ||
                      copy_ax_bool_attr(ax, kAXModalAttribute, NO);
        NSMutableDictionary *nested = [@{
            @"element": layerElem,
            @"root": hostNode[@"root"],
            @"rootId": hostNode[@"rootId"],
            @"windowId": @(layerWid),
            @"kind": kind,
            @"frame": frame,
            @"blocking": @(blocks),
            @"parent": hostNode[@"windowId"],
        } mutableCopy];
        evaluate_attached_node(nested, pid);
        nodes[@(layerWid)] = nested;
        return;
    }

    // Inline attached sheet/dialog sharing the host's CGWindowID (or wid == 0):
    // still evaluate it for permission/auth decisions without breaking resolution.
    NSMutableDictionary *inlineNode = [@{
        @"element": layerElem,
        @"root": hostNode[@"root"],
        @"rootId": hostNode[@"rootId"],
        @"windowId": @(hostWid),
        @"kind": kind,
        @"frame": copy_ax_bounds(ax) ?: hostNode[@"frame"],
        @"blocking": @(![kind isEqual:@"popover"]),
    } mutableCopy];
    evaluate_attached_node(inlineNode, pid);
    if (inlineNode[@"decision"]) {
        [inlineAttached addObject:inlineNode];
    }
}

static void probe_window_attached_layers(
    NSMutableDictionary *hostNode,
    pid_t pid,
    CGWindowID focusedWid,
    NSMutableDictionary *nodes,
    NSMutableArray *inlineAttached
) {
    AXUIElementRef hostAx = as_ax(hostNode[@"element"]);
    if (!hostAx) return;
    AXUIElementSetMessagingTimeout(hostAx, 0.15f);

    // 1. AppKit explicit AXSheets attribute on AXWindow (fast path for sheets).
    id sheetsObj = surface_attr(hostAx, CFSTR("AXSheets"));
    if ([sheetsObj isKindOfClass:NSArray.class]) {
        NSArray *sheets = (NSArray *)sheetsObj;
        NSUInteger limit = MIN(sheets.count, (NSUInteger)16);
        for (NSUInteger i = 0; i < limit && !cancelled(); i++) {
            register_attached_layer(sheets[i], hostNode, pid, focusedWid, nodes, inlineAttached);
        }
    }

    // 2. Direct AXChildren of AXWindow — check ONLY attached-layer roles
    //    (AXSheet, AXDialog, AXAlert, AXPopover). Never recurse into content!
    id childrenObj = surface_attr(hostAx, kAXChildrenAttribute);
    if ([childrenObj isKindOfClass:NSArray.class]) {
        NSArray *children = (NSArray *)childrenObj;
        NSUInteger limit = MIN(children.count, (NSUInteger)256);
        for (NSUInteger i = 0; i < limit && !cancelled(); i++) {
            id child = children[i];
            AXUIElementRef childAx = as_ax(child);
            if (!direct_ax_owner(childAx, pid)) continue;
            AXUIElementSetMessagingTimeout(childAx, 0.10f);
            NSString *role = copy_ax_string_attr(childAx, kAXRoleAttribute);
            if (is_attached_layer_role(role)) {
                register_attached_layer(child, hostNode, pid, focusedWid, nodes, inlineAttached);
            }
        }
    }
}

static void build_surface_identity_and_occlusions(
    NSDictionary *nodes,
    NSArray<NSNumber *> *ids,
    NSDictionary *choice,
    NSDictionary *rootEntry,
    uint64_t epoch,
    NSMutableArray *occlusionsOut,
    NSMutableArray *identityOut
) {
    [identityOut addObject:@(epoch)];
    for (NSNumber *key in ids) {
        NSDictionary *node = nodes[key];
        if (!node) continue;
        BOOL sameRoot = [node[@"rootId"] isEqual:choice[@"rootId"]];
        BOOL blocking = [node[@"blocking"] boolValue];
        BOOL hasDecision = (node[@"decision"] != nil);
        if (node != choice && [node[@"kind"] isEqual:@"popover"] && sameRoot && !blocking) {
            [occlusionsOut addObject:node[@"frame"]];
        }
        // Only hash the selected surface, its root window, and blocking/decision attached
        // layers into `stamp`. Non-blocking, non-decision popovers (autocomplete dropdowns,
        // hover tooltips) stay in `occlusions` for pointer safety without thrashing `stamp`.
        if (node == choice || node == rootEntry || (sameRoot && (blocking || hasDecision))) {
            [identityOut addObject:@[key, node[@"element"], node[@"frame"], node[@"kind"], node[@"blocking"]]];
        }
    }
}

static NSDictionary *resolve_surface(pid_t pid, CGWindowID requested) {
    if (cancelled() || !requested || pid <= 0 || pid == getpid() ||
        (uint32_t)pid != op.target.pid || !approved_bundle(bundle_id_for_pid(pid)) ||
        !AXIsProcessTrusted()) {
        return nil;
    }
    uint64_t epoch = cypher_dc_process_epoch(pid);
    if (!epoch || (op.target.epoch && epoch != op.target.epoch)) return nil;

    NSDictionary *requestedFrame = nil;
    if (!surface_window_bounds(requested, pid, YES, &requestedFrame)) {
        return nil;
    }

    id app = CFBridgingRelease(AXUIElementCreateApplication(pid));
    if (!app) return nil;
    AXUIElementSetMessagingTimeout(as_ax(app), 0.5f);

    id windowsObj = surface_attr(as_ax(app), kAXWindowsAttribute);
    NSArray *windows = [windowsObj isKindOfClass:NSArray.class] ? (NSArray *)windowsObj : @[];

    id focus = surface_attr(as_ax(app), kAXFocusedWindowAttribute);
    id mainWin = surface_attr(as_ax(app), kAXMainWindowAttribute);
    CGWindowID focused = surface_id(focus, pid);

    // Foreign focus only counts as a system decision if the focused window's actual
    // owning PID is a system broker or different process (not an in-app proxy).
    BOOL foreignFocus = NO;
    if (focus && as_ax(focus) && !direct_ax_owner(as_ax(focus), pid)) {
        pid_t actualFocusPid = 0;
        if (cypher_spi()->AXUIElementGetActualPid &&
            cypher_spi()->AXUIElementGetActualPid(as_ax(focus), &actualFocusPid) == kAXErrorSuccess &&
            actualFocusPid > 0 && actualFocusPid != pid) {
            NSString *focusBundle = bundle_id_for_pid(actualFocusPid);
            if (is_system_broker_bundle(focusBundle)) {
                foreignFocus = YES;
            }
        }
    }

    // Collect top-level candidate windows from AXWindows + AXFocusedWindow + AXMainWindow.
    NSMutableArray *candidateWindows = [NSMutableArray array];
    if (focus && direct_ax_owner(as_ax(focus), pid)) [candidateWindows addObject:focus];
    if (mainWin && direct_ax_owner(as_ax(mainWin), pid)) [candidateWindows addObject:mainWin];
    NSUInteger winLimit = MIN(windows.count, (NSUInteger)64);
    for (NSUInteger i = 0; i < winLimit; i++) {
        [candidateWindows addObject:windows[i]];
    }

    NSMutableDictionary *nodes = [NSMutableDictionary dictionary];
    NSMutableArray *enumeratedAttached = [NSMutableArray array];
    NSMutableArray *inlineAttached = [NSMutableArray array];
    NSMutableDictionary *modal = nil;

    for (id window in candidateWindows) {
        if (cancelled()) return nil;
        AXUIElementRef ax = as_ax(window);
        if (!direct_ax_owner(ax, pid)) continue;
        CGWindowID wid = surface_id(window, pid);
        if (!wid || nodes[@(wid)]) continue;
        AXUIElementSetMessagingTimeout(ax, 0.20f);
        NSString *role = copy_ax_string_attr(ax, kAXRoleAttribute);
        NSString *kind = surface_kind(ax, role);
        if (!kind) continue;

        NSDictionary *frame = nil;
        BOOL isAttachedKind = ![kind isEqual:@"window"];
        if (!surface_window_bounds(wid, pid, isAttachedKind, &frame)) continue;

        if (isAttachedKind && !ax_link(ax, kAXParentAttribute, as_ax(app))) {
            [enumeratedAttached addObject:window];
            continue;
        }

        BOOL blocks = copy_ax_bool_attr(ax, kAXModalAttribute, NO) ||
                      [copy_ax_string_attr(ax, kAXSubroleAttribute) isEqual:@"AXSystemDialog"] ||
                      [role isEqual:@"AXAlert"];
        NSMutableDictionary *node = [@{
            @"element": window,
            @"root": window,
            @"rootId": @(wid),
            @"windowId": @(wid),
            @"kind": kind,
            @"frame": frame,
            @"blocking": @(blocks),
        } mutableCopy];
        if (![kind isEqual:@"window"]) {
            evaluate_attached_node(node, pid);
        }
        nodes[@(wid)] = node;
        if (blocks && !modal) {
            modal = node;
        }
    }

    // Shallow-probe attached layers on the requested root (or all visible roots if
    // `requested` itself is an attached sheet not listed at top-level AXWindows).
    NSMutableDictionary *requestedHost = nodes[@(requested)];
    if (requestedHost) {
        probe_window_attached_layers(requestedHost, pid, focused, nodes, inlineAttached);
    } else {
        NSArray *roots = [nodes.allValues copy];
        NSUInteger probed = 0;
        for (NSMutableDictionary *rootNode in roots) {
            if (probed >= 16 || cancelled()) break;
            if ([rootNode[@"kind"] isEqual:@"window"]) {
                probe_window_attached_layers(rootNode, pid, focused, nodes, inlineAttached);
                probed++;
            }
        }
    }

    // Reconcile any attached layers that appeared in AXWindows with AXParent != app.
    for (id attached in enumeratedAttached) {
        CGWindowID wid = surface_id(attached, pid);
        if (!wid || nodes[@(wid)]) continue;
        AXUIElementRef ax = as_ax(attached);
        id ownerWin = surface_attr(ax, kAXWindowAttribute);
        CGWindowID ownerWid = surface_id(ownerWin, pid);
        NSMutableDictionary *hostNode = ownerWid ? nodes[@(ownerWid)] : nodes[@(requested)];
        if (hostNode) {
            register_attached_layer(attached, hostNode, pid, focused, nodes, inlineAttached);
        }
    }

    // O(1) focused-element probe: catches deeply-anchored active popovers/sheets
    // (e.g. anchored inside a toolbar) and focused AXSecureTextField on dialogs/sheets
    // without walking the document. Do NOT mark a regular main AXWindow as a blocking
    // decision prompt merely because an AXSecureTextField holds first-responder focus
    // (AppKit auto-focuses the first text field in the key-view loop on activation);
    // action-level guards strictly block all pointer/keyboard/AX input to secure fields.
    BOOL focusedSecure = NO;
    CGWindowID focusedSecureWid = 0;
    id focusedElem = surface_attr(as_ax(app), kAXFocusedUIElementAttribute);
    if (focusedElem && as_ax(focusedElem) && direct_ax_owner(as_ax(focusedElem), pid)) {
        AXUIElementRef fax = as_ax(focusedElem);
        AXUIElementSetMessagingTimeout(fax, 0.15f);
        NSString *fRole = copy_ax_string_attr(fax, kAXRoleAttribute);
        NSString *fSub = copy_ax_string_attr(fax, kAXSubroleAttribute);
        CGWindowID fWid = surface_id(focusedElem, pid);
        if ([fRole isEqual:@"AXSecureTextField"] || [fSub isEqual:@"AXSecureTextField"]) {
            focusedSecure = YES;
            focusedSecureWid = fWid;
        }
        // Climb up to 8 parent hops to discover an active attached popover/sheet.
        id cursor = focusedElem;
        for (unsigned hop = 0; hop < 8 && cursor && !cancelled(); hop++) {
            AXUIElementRef cax = as_ax(cursor);
            if (!direct_ax_owner(cax, pid)) break;
            NSString *cRole = copy_ax_string_attr(cax, kAXRoleAttribute);
            if (is_attached_layer_role(cRole)) {
                NSMutableDictionary *hostNode = nodes[@(requested)];
                if (!hostNode) {
                    id ownerWin = surface_attr(cax, kAXWindowAttribute);
                    CGWindowID ownerWid = surface_id(ownerWin, pid);
                    hostNode = ownerWid ? nodes[@(ownerWid)] : nil;
                }
                if (hostNode) {
                    register_attached_layer(cursor, hostNode, pid, focused, nodes, inlineAttached);
                }
                break;
            }
            if ([cRole isEqual:@"AXWindow"]) break;
            cursor = surface_attr(cax, kAXParentAttribute);
        }
    }

    // If kAXWindowsAttribute transiently omitted `requested` (e.g. during a sibling window's
    // sheet presentation or busy AppKit/SwiftUI layout), recover the exact owning AXWindow in O(1)
    // via app-scoped AXUIElementCopyElementAtPosition at both the verified CGWindow center and
    // a titlebar safe point (so a newly sliding Sheet/Popover covering the center cannot hide
    // the host). When a hit lands on a same-PID attached layer, climb kAXWindowAttribute /
    // kAXParentAttribute up to 8 hops to recover both the host AXWindow and the attached layer.
    if (!nodes[@(requested)]) {
        CGRect reqRect = ax_rect(requestedFrame);
        if (!CGRectIsEmpty(reqRect)) {
            CGPoint probePoints[2] = {
                CGPointMake(CGRectGetMidX(reqRect), CGRectGetMidY(reqRect)),
                CGPointMake(
                    CGRectGetMinX(reqRect) + fmin(24.0, fmax(1.0, reqRect.size.width * 0.25)),
                    CGRectGetMinY(reqRect) + fmin(14.0, fmax(1.0, reqRect.size.height * 0.25))
                ),
            };
            for (size_t p = 0; p < 2 && !nodes[@(requested)] && !cancelled(); p++) {
                AXUIElementRef hitElem = NULL;
                if (AXUIElementCopyElementAtPosition(
                        as_ax(app),
                        (float)probePoints[p].x,
                        (float)probePoints[p].y,
                        &hitElem) == kAXErrorSuccess && hitElem) {
                    id hitObj = CFBridgingRelease(hitElem);
                    id attachedCandidate = nil;
                    id hostCandidate = nil;
                    id cursor = hitObj;
                    for (unsigned hop = 0; hop < 8 && cursor && !cancelled(); hop++) {
                        AXUIElementRef cax = as_ax(cursor);
                        if (!cax || !direct_ax_owner(cax, pid)) break;
                        AXUIElementSetMessagingTimeout(cax, 0.15f);
                        NSString *cRole = copy_ax_string_attr(cax, kAXRoleAttribute);
                        NSString *cKind = surface_kind(cax, cRole);
                        CGWindowID cWid = surface_id(cursor, pid);
                        if (cKind && cWid == requested) {
                            hostCandidate = cursor;
                            break;
                        }
                        if (is_attached_layer_role(cRole) && !attachedCandidate) {
                            attachedCandidate = cursor;
                        }
                        id winRef = surface_attr(cax, kAXWindowAttribute);
                        AXUIElementRef wax = as_ax(winRef);
                        BOOL jumpedToWindow = NO;
                        if (wax && ![winRef isEqual:cursor] && direct_ax_owner(wax, pid)) {
                            AXUIElementSetMessagingTimeout(wax, 0.15f);
                            NSString *wRole = copy_ax_string_attr(wax, kAXRoleAttribute);
                            NSString *wKind = surface_kind(wax, wRole);
                            CGWindowID wWid = surface_id(winRef, pid);
                            if (wKind && wWid == requested) {
                                hostCandidate = winRef;
                                break;
                            }
                            if (is_attached_layer_role(wRole) && !attachedCandidate) {
                                attachedCandidate = winRef;
                            }
                            if (!cKind && wKind) {
                                cursor = winRef;
                                jumpedToWindow = YES;
                            }
                        }
                        if (jumpedToWindow) {
                            continue;
                        }
                        id parent = surface_attr(cax, kAXParentAttribute);
                        if (!parent || [parent isEqual:cursor]) break;
                        cursor = parent;
                    }
                    AXUIElementRef winAx = as_ax(hostCandidate);
                    if (winAx && direct_ax_owner(winAx, pid) && surface_id(hostCandidate, pid) == requested) {
                        AXUIElementSetMessagingTimeout(winAx, 0.20f);
                        NSString *role = copy_ax_string_attr(winAx, kAXRoleAttribute);
                        NSString *kind = surface_kind(winAx, role);
                        NSDictionary *frame = nil;
                        BOOL isAttachedKind = kind && ![kind isEqual:@"window"];
                        if (kind && surface_window_bounds(requested, pid, isAttachedKind, &frame)) {
                            BOOL blocks = copy_ax_bool_attr(winAx, kAXModalAttribute, NO) ||
                                          [copy_ax_string_attr(winAx, kAXSubroleAttribute) isEqual:@"AXSystemDialog"] ||
                                          [role isEqual:@"AXAlert"];
                            NSMutableDictionary *node = [@{
                                @"element": hostCandidate,
                                @"root": hostCandidate,
                                @"rootId": @(requested),
                                @"windowId": @(requested),
                                @"kind": kind,
                                @"frame": frame,
                                @"blocking": @(blocks),
                            } mutableCopy];
                            if (isAttachedKind) {
                                evaluate_attached_node(node, pid);
                            }
                            nodes[@(requested)] = node;
                            if ([kind isEqual:@"window"]) {
                                probe_window_attached_layers(node, pid, focused, nodes, inlineAttached);
                                if (attachedCandidate && ![attachedCandidate isEqual:hostCandidate]) {
                                    CGWindowID attWid = surface_id(attachedCandidate, pid);
                                    BOOL alreadyInline = NO;
                                    if (attWid == 0 || attWid == requested) {
                                        for (NSDictionary *existing in inlineAttached) {
                                            if ([existing[@"element"] isEqual:attachedCandidate]) {
                                                alreadyInline = YES;
                                                break;
                                            }
                                        }
                                    }
                                    if (!alreadyInline) {
                                        register_attached_layer(attachedCandidate, node, pid, focused, nodes, inlineAttached);
                                    }
                                }
                            }
                        }
                    }
                } else if (hitElem) {
                    CFRelease(hitElem);
                }
            }
        }
    }

    if (!nodes[@(requested)]) {
        return nil;
    }

    NSMutableDictionary *choice = modal ?: nodes[@(requested)];
    NSMutableDictionary *decisionNode = nil;
    NSArray *ids = [nodes.allKeys sortedArrayUsingSelector:@selector(compare:)];

    for (NSNumber *key in ids) {
        NSMutableDictionary *node = nodes[key];
        if (node[@"parent"] && [node[@"blocking"] boolValue]) {
            NSMutableDictionary *parent = nodes[node[@"parent"]];
            if (parent && !parent[@"blockedBy"]) {
                parent[@"blockedBy"] = key;
            }
        }
        if (node[@"decision"]) {
            BOOL sameRoot = [node[@"rootId"] isEqual:choice[@"rootId"]] || node == modal;
            if (sameRoot) {
                if (!decisionNode || [node[@"blocking"] boolValue]) {
                    decisionNode = node;
                }
            }
        }
    }

    if (decisionNode) {
        choice = decisionNode;
    } else if (inlineAttached.count > 0) {
        // Inline decision sheet sharing the host's CGWindowID.
        NSDictionary *inlineDec = inlineAttached.firstObject;
        choice = nodes[@(requested)];
        choice[@"decision"] = inlineDec[@"decision"];
        if (inlineDec[@"decisionPrompt"]) {
            choice[@"decisionPrompt"] = inlineDec[@"decisionPrompt"];
        }
    } else {
        // Follow non-decision blocking attached sheet/dialog if present on requested window.
        unsigned guard = 0;
        while (choice[@"blockedBy"] && guard++ < 8) {
            NSMutableDictionary *next = nodes[choice[@"blockedBy"]];
            if (!next || next == choice) break;
            choice = next;
        }
    }

    // Check focused AXSecureTextField on a non-document surface (sheet/dialog/alert/popover).
    // Regular main windows rely on action-level secure-field guards so unrelated controls remain usable.
    CGWindowID choiceWid = [choice[@"windowId"] unsignedIntValue];
    if (!choice[@"decision"] && focusedSecure &&
        ![choice[@"kind"] isEqual:@"window"] &&
        (focusedSecureWid == 0 || focusedSecureWid == choiceWid || focusedSecureWid == requested)) {
        choice[@"decision"] = @"sensitive";
        choice[@"decisionPrompt"] = build_decision_prompt(@"sensitive", @"Password field", @[]);
    }

    // Check system-level security/TCC broker prompts (NEVER unconditionally block System Settings).
    NSString *sysSummary = nil;
    if (!choice[@"decision"] && (foreignFocus || system_decision_active_with_summary(&sysSummary))) {
        choice[@"decision"] = @"system";
        choice[@"decisionPrompt"] = build_decision_prompt(
            @"system", sysSummary ?: @"macOS Permission / Authentication Prompt", @[]);
    }

    // An independent app-modal dialog has no document parent. If there is a unique
    // document window, record it as rootId so resume returns to that document.
    NSUInteger rootWindowCount = 0;
    NSDictionary *onlyDocRoot = nil;
    for (NSNumber *key in ids) {
        NSDictionary *node = nodes[key];
        if (!node[@"parent"] && [node[@"kind"] isEqual:@"window"]) {
            rootWindowCount++;
            onlyDocRoot = node;
        }
    }
    if (choice == modal && rootWindowCount == 1 && onlyDocRoot) {
        choice[@"rootId"] = onlyDocRoot[@"windowId"];
    }

    NSDictionary *rootEntry = nodes[choice[@"rootId"]] ?: choice;
    NSMutableArray *occlusions = [NSMutableArray array];
    NSMutableArray *identity = [NSMutableArray array];
    build_surface_identity_and_occlusions(nodes, ids, choice, rootEntry, epoch, occlusions, identity);

    if (cancelled() || epoch != cypher_dc_process_epoch(pid)) {
        return nil;
    }

    choice[@"epoch"] = @(epoch);
    choice[@"occlusions"] = occlusions;
    choice[@"focusedId"] = @(focused);
    choice[@"stamp"] = @(surface_stamp([choice[@"windowId"] unsignedIntValue], identity));
    choice[@"rootStamp"] = @(surface_stamp([choice[@"rootId"] unsignedIntValue] | (1ULL << 32),
        @[@(epoch), rootEntry[@"element"]]));
    return choice;
}

static BOOL surface_matches(NSDictionary *resolved) {
    return resolved && !resolved[@"decision"] &&
        [resolved[@"windowId"] unsignedIntValue] == op.target.window_id &&
        (!op.target.surface || [resolved[@"stamp"] unsignedLongLongValue] == op.target.surface);
}

static BOOL live_input_surface(void) {
    return surface_matches(resolve_surface(op.target.pid, op.target.window_id)) &&
        window_matches(op.target.pid, op.target.window_id, YES);
}

static BOOL live_surface_point(CGPoint point) {
    NSDictionary *surface = resolve_surface(op.target.pid, op.target.window_id);
    if (!surface_matches(surface) || !CGRectContainsPoint(ax_rect(surface[@"frame"]), point)) return NO;
    for (NSDictionary *occlusion in surface[@"occlusions"]) {
        if (CGRectContainsPoint(ax_rect(occlusion), point)) return NO;
    }
    return YES;
}

CypherDcStatus cypher_dc_resolve_surface(char **json_out, char **err_out) {
    @autoreleasepool {
        if (!window_matches(op.target.pid, op.target.window_id, YES)) {
            set_error(err_out, [NSString stringWithFormat:@"window %u not visible or changed before surface resolution", op.target.window_id]);
            return CYPHER_DC_ERR_NOT_FOUND;
        }
        NSDictionary *surface = resolve_surface(op.target.pid, op.target.window_id);
        if (!surface) {
            static const useconds_t retryDelaysUs[2] = { 100000, 200000 };
            for (size_t attempt = 0; attempt < 2 && !surface; attempt++) {
                if (cancelled() || !window_matches(op.target.pid, op.target.window_id, YES)) {
                    break;
                }
                useconds_t remaining = retryDelaysUs[attempt];
                while (remaining > 0 && !cancelled()) {
                    useconds_t step = remaining > 20000 ? 20000 : remaining;
                    usleep(step);
                    remaining -= step;
                }
                if (cancelled() || !window_matches(op.target.pid, op.target.window_id, YES)) {
                    break;
                }
                surface = resolve_surface(op.target.pid, op.target.window_id);
            }
        }
        if (cancelled()) {
            set_error(err_out, @"desktop control cancelled during surface resolution");
            return CYPHER_DC_ERR_ABORTED;
        }
        if (!surface || !window_matches(op.target.pid, op.target.window_id, YES)) {
            set_error(err_out, @"[surface.unverified] Unverified or ambiguous window relationship. No input authorized. Call desktop_windows(action=\"open_app\") or desktop_inspect_ui to re-bind the stabilized window.");
            return CYPHER_DC_ERR_INVALID_ARGUMENT;
        }
        NSMutableDictionary *out = [NSMutableDictionary dictionaryWithDictionary:@{
            @"rootId": surface[@"rootId"],
            @"windowId": surface[@"windowId"],
            @"kind": surface[@"kind"],
            @"blocking": surface[@"blocking"],
            @"focusedId": surface[@"focusedId"],
            @"epoch": surface[@"epoch"],
            @"stamp": surface[@"stamp"],
            @"rootStamp": surface[@"rootStamp"],
        }];
        if (surface[@"decision"]) {
            out[@"decision"] = surface[@"decision"];
        }
        if (surface[@"decisionPrompt"]) {
            out[@"decisionPrompt"] = surface[@"decisionPrompt"];
        }
        return serialize_json(out, json_out, err_out);
    }
}
