use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cypher_desktop_control::{
    AccessPolicy, AppTargetQuery, AxInspectOptions, BlockedReason, CancellationToken,
    DEFAULT_BLOCKED_APP_NAMES, DEFAULT_BLOCKED_BUNDLE_IDS, DesktopAction, DesktopBackend,
    DesktopError, EscMonitorGuard, FRAME_SIGNATURE_LEN, FrameSignature, HotkeySpec, HudState,
    ImageFormat, KeyModifier, MAX_AX_DEPTH, MAX_AX_NODES, MAX_AX_REFS, MAX_AX_TEXT_CHARS,
    MAX_BATCH_ACTIONS, MAX_SCREENSHOT_DIMENSION, MAX_WAIT_MS, MockDesktopBackend, MockDisplay,
    MockInstalledApp, MouseButton, OverlayEffect, Point, Rect, ResolvedAppInfo,
    ScreenshotCoordinateSpace, ScreenshotMarker, ScreenshotRequest, SystemSettingsPane,
    TccPermission, TccPermissionRequestOutcome, TccStatus, UNICODE_CHUNK_UTF16_UNITS, UiNode,
    UiRefEntry, UiRefTable, UnsupportedDesktopBackend, WindowInfo, annotate_screenshot_marker,
    chunk_utf16_for_cgevent, execute_action_batch, execute_action_batch_with_wait,
    is_default_blocked_app_name, is_default_blocked_bundle_id, normalize_app_name,
    prune_and_cap_tree, validate_action, validate_batch,
};
use image::{ExtendedColorType, ImageEncoder as _, Rgb, RgbImage, Rgba, RgbaImage};

fn make_window(
    window_id: u32,
    pid: u32,
    app_name: &str,
    bundle_id: Option<&str>,
    bounds: Rect,
) -> WindowInfo {
    WindowInfo {
        surface: None,
        window_id,
        pid,
        app_name: app_name.to_string(),
        bundle_id: bundle_id.map(str::to_string),
        title: format!("{app_name} Window"),
        bounds,
        display_id: 1,
        backing_scale: 2.0,
        is_on_screen: true,
        is_focused: false,
        layer: 0,
    }
}

fn assert_approx(actual: f64, expected: f64, eps: f64) {
    assert!(
        (actual - expected).abs() <= eps,
        "expected {expected} ± {eps}, got {actual}"
    );
}

// ============================================================================
// 1. Retina & Zoom Coordinate Math
// ============================================================================

#[test]
fn retina_full_display_downscales_to_1280_and_round_trips() {
    let bounds = Rect::new(0.0, 0.0, 1_440.0, 900.0);
    let space = ScreenshotCoordinateSpace::compute(bounds, 2.0, MAX_SCREENSHOT_DIMENSION).unwrap();

    assert_eq!(space.native_pixel_width, 2_880);
    assert_eq!(space.native_pixel_height, 1_800);
    assert_eq!(space.image_width, 1_280);
    assert_eq!(space.image_height, 800);
    assert_approx(space.downscale_factor, 1_280.0 / 2_880.0, 1e-9);

    // Top-left, center, and bottom-right corners map exactly.
    let tl = space.image_to_screen(0.0, 0.0);
    assert_approx(tl.x, 0.0, 1e-9);
    assert_approx(tl.y, 0.0, 1e-9);

    let center = space.image_to_screen(640.0, 400.0);
    assert_approx(center.x, 720.0, 1e-9);
    assert_approx(center.y, 450.0, 1e-9);

    let back = space.screen_to_image(center.x, center.y);
    assert_approx(back.x, 640.0, 1e-9);
    assert_approx(back.y, 400.0, 1e-9);
}

#[test]
fn zoomed_retina_region_on_secondary_display_preserves_native_resolution_and_origin() {
    // Secondary display positioned to the left of main display (negative logical X).
    let display_bounds = Rect::new(-1_920.0, 0.0, 1_920.0, 1_080.0);
    let requested_region = Rect::new(-1_500.0, 200.0, 400.0, 300.0);

    let capture =
        ScreenshotCoordinateSpace::resolve_capture_bounds(display_bounds, Some(requested_region))
            .unwrap();
    assert_eq!(capture, requested_region);

    // 400x300 pt @ 2x = 800x600 native pixels <= 1280, so zero downscaling!
    let space = ScreenshotCoordinateSpace::compute(capture, 2.0, MAX_SCREENSHOT_DIMENSION).unwrap();
    assert_eq!(space.native_pixel_width, 800);
    assert_eq!(space.native_pixel_height, 600);
    assert_eq!(space.image_width, 800);
    assert_eq!(space.image_height, 600);
    assert_approx(space.downscale_factor, 1.0, 1e-9);

    let pt = space.image_to_screen(200.0, 150.0);
    assert_approx(pt.x, -1_400.0, 1e-9);
    assert_approx(pt.y, 275.0, 1e-9);
    assert!(space.contains_screen_point(pt));

    let img_rect = Rect::new(100.0, 50.0, 200.0, 100.0);
    let screen_rect = space.image_rect_to_screen(img_rect);
    assert_approx(screen_rect.x, -1_450.0, 1e-9);
    assert_approx(screen_rect.y, 225.0, 1e-9);
    assert_approx(screen_rect.width, 100.0, 1e-9);
    assert_approx(screen_rect.height, 50.0, 1e-9);

    let round_tripped = space.screen_rect_to_image(screen_rect);
    assert_approx(round_tripped.x, img_rect.x, 1e-9);
    assert_approx(round_tripped.y, img_rect.y, 1e-9);
    assert_approx(round_tripped.width, img_rect.width, 1e-9);
    assert_approx(round_tripped.height, img_rect.height, 1e-9);
}

#[test]
fn screenshot_math_handles_portrait_clipping_and_validation() {
    // Portrait display 900x1600 @ 2x -> native 1800x3200 -> longest edge capped to 1280.
    let space = ScreenshotCoordinateSpace::compute(Rect::new(0.0, 0.0, 900.0, 1_600.0), 2.0, 4_096)
        .unwrap();
    assert_eq!(space.image_height, MAX_SCREENSHOT_DIMENSION);
    assert_eq!(space.image_width, 720);

    // Partial overlap region is clipped cleanly to target bounds.
    let clipped = ScreenshotCoordinateSpace::resolve_capture_bounds(
        Rect::new(100.0, 100.0, 500.0, 400.0),
        Some(Rect::new(50.0, 200.0, 200.0, 500.0)),
    )
    .unwrap();
    assert_eq!(clipped, Rect::new(100.0, 200.0, 150.0, 300.0));

    // Disjoint region fails cleanly.
    let disjoint = ScreenshotCoordinateSpace::resolve_capture_bounds(
        Rect::new(0.0, 0.0, 500.0, 500.0),
        Some(Rect::new(600.0, 600.0, 100.0, 100.0)),
    );
    assert!(matches!(
        disjoint,
        Err(DesktopError::InvalidArgument { .. })
    ));

    // Invalid JPEG quality and zero max_dimension rejected.
    assert!(matches!(
        ScreenshotRequest::display(None)
            .with_format(ImageFormat::Jpeg { quality: 1.5 })
            .validate(),
        Err(DesktopError::InvalidArgument { .. })
    ));
    assert!(matches!(
        ScreenshotRequest::display(None)
            .with_max_dimension(0)
            .validate(),
        Err(DesktopError::InvalidArgument { .. })
    ));
}

// ============================================================================
// 2. Hard PID Self-Block & Sensitive-App Blocklist
// ============================================================================

#[test]
fn self_pid_is_blocked_while_separate_dev_cypher_pid_is_allowed() {
    let my_pid = std::process::id();
    let dev_cypher_pid = my_pid.wrapping_add(1).max(1);
    let policy = AccessPolicy::current_process();

    assert_eq!(policy.exclude_pid(), my_pid);
    assert!(policy.is_self_pid(my_pid));
    assert!(!policy.is_self_pid(dev_cypher_pid));

    // Self PID with Cypher bundle ID is rejected.
    assert_eq!(
        policy.check_target(my_pid, Some("ai.mvp-lab.cypher")),
        Err(DesktopError::SelfBlocked { pid: my_pid })
    );
    // Separate dev Cypher instance (different PID, same bundle ID) is ALLOWED.
    assert!(
        policy
            .check_target(dev_cypher_pid, Some("ai.mvp-lab.cypher"))
            .is_ok()
    );
}

#[test]
fn default_sensitive_app_blocklist_covers_required_apps_case_insensitively() {
    let required = [
        "com.1password.1password",
        "com.agilebits.onepassword7",
        "com.bitwarden.desktop",
        "com.apple.Passwords",
        "com.apple.keychainaccess",
        "com.apple.SecurityAgent",
    ];
    for id in required {
        assert!(
            DEFAULT_BLOCKED_BUNDLE_IDS.contains(&id),
            "DEFAULT_BLOCKED_BUNDLE_IDS missing {id}"
        );
        assert!(is_default_blocked_bundle_id(id));
        assert!(is_default_blocked_bundle_id(&id.to_uppercase()));
    }
    assert!(!is_default_blocked_bundle_id("com.apple.Safari"));
    assert!(!is_default_blocked_bundle_id("ai.mvp-lab.cypher"));

    let policy = AccessPolicy::with_exclude_pid(100)
        .with_extra_blocked_bundle_ids(["com.example.SecretVault"]);
    assert!(policy.is_blocked_bundle_id(Some("COM.EXAMPLE.SECRETVAULT")));
    assert_eq!(
        policy.check_target(200, Some("com.apple.SecurityAgent")),
        Err(DesktopError::AppBlocked {
            bundle_id: "com.apple.SecurityAgent".to_string()
        })
    );
    // Self PID takes precedence even if bundle ID is normal or blocked.
    assert_eq!(
        policy.check_target(100, Some("com.apple.Safari")),
        Err(DesktopError::SelfBlocked { pid: 100 })
    );
}

#[test]
fn backend_enforces_pid_self_block_and_blocklist_across_all_operations() {
    let self_pid = 4_242;
    let dev_pid = 4_243;
    let policy = AccessPolicy::with_exclude_pid(self_pid);

    let mut security_agent = make_window(
        1,
        900,
        "SecurityAgent",
        Some("com.apple.SecurityAgent"),
        Rect::new(200.0, 200.0, 300.0, 180.0),
    );
    security_agent.layer = 1_000; // Elevated macOS auth sheet!

    let self_win = make_window(
        2,
        self_pid,
        "Cypher",
        Some("ai.mvp-lab.cypher"),
        Rect::new(0.0, 0.0, 800.0, 600.0),
    );
    let onepassword_win = make_window(
        3,
        901,
        "1Password",
        Some("com.1password.1password"),
        Rect::new(0.0, 620.0, 400.0, 250.0),
    );
    let dev_cypher_win = make_window(
        4,
        dev_pid,
        "Cypher Dev",
        Some("ai.mvp-lab.cypher"),
        Rect::new(820.0, 0.0, 600.0, 600.0),
    );
    let safari_win = make_window(
        5,
        902,
        "Safari",
        Some("com.apple.Safari"),
        Rect::new(0.0, 0.0, 1_440.0, 900.0),
    );

    let backend = MockDesktopBackend::new().with_windows(vec![
        security_agent,
        self_win,
        onepassword_win,
        dev_cypher_win,
        safari_win,
    ]);

    // 1. list_windows hides self PID and blocked apps, keeps dev Cypher & Safari.
    let listed = backend.list_windows(&policy).unwrap();
    let ids: Vec<u32> = listed.iter().map(|w| w.window_id).collect();
    assert_eq!(ids, vec![4, 5]);

    // 2. focus_window rejects self PID and blocked apps; allows dev Cypher.
    assert_eq!(
        backend.focus_window(2, &policy),
        Err(DesktopError::SelfBlocked { pid: self_pid })
    );
    assert_eq!(
        backend.focus_window(3, &policy),
        Err(DesktopError::AppBlocked {
            bundle_id: "com.1password.1password".to_string()
        })
    );
    assert!(backend.focus_window(4, &policy).is_ok());

    // 3. inspect_ui rejects self PID and SecurityAgent.
    let opts = AxInspectOptions::default();
    assert_eq!(
        backend.inspect_ui(2, &opts, &policy).unwrap_err(),
        DesktopError::SelfBlocked { pid: self_pid }
    );
    assert_eq!(
        backend.inspect_ui(1, &opts, &policy).unwrap_err(),
        DesktopError::AppBlocked {
            bundle_id: "com.apple.SecurityAgent".to_string()
        }
    );

    // 4. capture_screenshot display counts excluded windows (SecurityAgent + self + 1Password = 3).
    let display_shot = backend
        .capture_screenshot(&ScreenshotRequest::display(None), &policy)
        .unwrap();
    assert_eq!(display_shot.excluded_window_count, 3);

    // Window screenshot rejects self PID & 1Password, allows dev Cypher.
    assert_eq!(
        backend
            .capture_screenshot(&ScreenshotRequest::window(2), &policy)
            .unwrap_err(),
        DesktopError::SelfBlocked { pid: self_pid }
    );
    assert_eq!(
        backend
            .capture_screenshot(&ScreenshotRequest::window(3), &policy)
            .unwrap_err(),
        DesktopError::AppBlocked {
            bundle_id: "com.1password.1password".to_string()
        }
    );
    assert!(
        backend
            .capture_screenshot(&ScreenshotRequest::window(4), &policy)
            .is_ok()
    );

    // 5. Pre-click hit_test & Click reject SecurityAgent sheet, self PID, and 1Password.
    let hit_sec = backend.hit_test(250.0, 250.0, &policy).unwrap();
    assert!(!hit_sec.allowed);
    assert_eq!(
        hit_sec.blocked_reason,
        Some(BlockedReason::BlockedApp {
            bundle_id: "com.apple.SecurityAgent".to_string()
        })
    );

    let cancel = CancellationToken::new();
    let click_sec = backend.perform_action(
        &DesktopAction::Click {
            x: 250.0,
            y: 250.0,
            button: MouseButton::Left,
            clicks: 1,
        },
        &policy,
        &cancel,
    );
    assert_eq!(
        click_sec,
        Err(DesktopError::AppBlocked {
            bundle_id: "com.apple.SecurityAgent".to_string()
        })
    );

    // Self window sits at (50, 50) above Safari -> SelfBlocked!
    let click_self = backend.perform_action(
        &DesktopAction::Click {
            x: 50.0,
            y: 50.0,
            button: MouseButton::Left,
            clicks: 1,
        },
        &policy,
        &cancel,
    );
    assert_eq!(click_self, Err(DesktopError::SelfBlocked { pid: self_pid }));

    // Drag ending inside 1Password is rejected even when starting on allowed dev Cypher!
    let drag_to_1p = backend.perform_action(
        &DesktopAction::Drag {
            from_x: 950.0,
            from_y: 200.0,
            to_x: 100.0,
            to_y: 700.0,
            button: MouseButton::Left,
            duration_ms: 100,
        },
        &policy,
        &cancel,
    );
    assert_eq!(
        drag_to_1p,
        Err(DesktopError::AppBlocked {
            bundle_id: "com.1password.1password".to_string()
        })
    );

    // Uncovered dev Cypher area is allowed.
    let click_dev = backend.perform_action(
        &DesktopAction::Click {
            x: 950.0,
            y: 200.0,
            button: MouseButton::Left,
            clicks: 1,
        },
        &policy,
        &cancel,
    );
    assert!(click_dev.is_ok());
}

// ============================================================================
// 3. AX Pruning, Caps, Redaction & Ref Invalidation
// ============================================================================

#[test]
fn ax_pruning_collapses_wrappers_redacts_passwords_truncates_text_and_caps_refs() {
    // Deep single-child anonymous AXGroup wrapper around a real button should collapse.
    let mut wrapped_button = UiNode::new("AXButton")
        .with_title("Submit")
        .with_actions(["AXPress", "AXPress"]);
    for _ in 0..4 {
        wrapped_button = UiNode::new("AXGroup").with_children(vec![wrapped_button]);
    }

    // Empty layout leaf should be dropped.
    let empty_group = UiNode::new("AXGroup").with_children(vec![UiNode::new("AXLayoutArea")]);

    // Secure text field must have its value redacted!
    let password_field = UiNode::new("AXSecureTextField")
        .with_title("Master Password")
        .with_value("hunter2-super-secret");

    // Long UTF-8 string (CJK + emoji) must truncate safely to MAX_AX_TEXT_CHARS.
    let long_title: String = "界🚀".repeat(MAX_AX_TEXT_CHARS);
    let long_button = UiNode::new("AXButton").with_title(long_title);

    let root = UiNode::new("AXWindow")
        .with_title("Login")
        .with_children(vec![
            wrapped_button,
            empty_group,
            password_field,
            long_button,
        ]);

    let pruned = prune_and_cap_tree(
        root,
        1,
        500,
        Some(10),
        Some("com.apple.Safari"),
        &AxInspectOptions::default(),
    );

    assert!(!pruned.truncated);
    // Wrapper collapsed + empty group dropped -> 3 children directly under AXWindow!
    assert_eq!(pruned.root.children.len(), 3);
    assert_eq!(pruned.root.children[0].role, "AXButton");
    assert_eq!(pruned.root.children[0].ref_id.as_deref(), Some("e1"));
    assert_eq!(pruned.root.children[0].actions, vec!["AXPress"]);

    // Password value redacted while still addressable as e2.
    assert_eq!(pruned.root.children[1].role, "AXSecureTextField");
    assert_eq!(pruned.root.children[1].value, None);
    assert_eq!(pruned.root.children[1].ref_id.as_deref(), Some("e2"));

    // Long title truncated safely to MAX_AX_TEXT_CHARS Unicode scalars ending in '…'.
    let truncated_title = pruned.root.children[2].title.as_deref().unwrap();
    assert_eq!(truncated_title.chars().count(), MAX_AX_TEXT_CHARS);
    assert!(truncated_title.ends_with('…'));
    assert_eq!(pruned.root.children[2].ref_id.as_deref(), Some("e3"));
    assert_eq!(pruned.ref_count, 3);
    assert_eq!(pruned.refs.len(), 3);

    // Compact outline contains refs and never leaks redacted secret.
    let snap = cypher_desktop_control::UiTreeSnapshot {
        generation: 1,
        pid: 500,
        window_id: Some(10),
        bundle_id: Some("com.apple.Safari".to_string()),
        app_name: "Safari".to_string(),
        root: pruned.root,
        node_count: pruned.node_count,
        ref_count: pruned.ref_count,
        truncated: pruned.truncated,
    };
    let outline = snap.format_compact();
    assert!(outline.contains("[e1] AXButton \"Submit\""));
    assert!(!outline.contains("hunter2"));
}

#[test]
fn ax_caps_enforce_max_refs_150_max_nodes_and_max_depth() {
    // 200 buttons -> refs must stop at e150 and set truncated = true.
    let buttons: Vec<UiNode> = (0..200)
        .map(|i| UiNode::new("AXButton").with_title(format!("Btn {i}")))
        .collect();
    let root = UiNode::new("AXWindow").with_children(buttons);

    let opts = AxInspectOptions {
        max_depth: MAX_AX_DEPTH + 10, // clamped to MAX_AX_DEPTH
        max_nodes: MAX_AX_NODES + 10, // clamped to MAX_AX_NODES
        max_refs: MAX_AX_REFS + 50,   // clamped to MAX_AX_REFS (150)
        include_non_interactive: true,
    };
    let clamped = opts.clamped();
    assert_eq!(clamped.max_depth, MAX_AX_DEPTH);
    assert_eq!(clamped.max_nodes, MAX_AX_NODES);
    assert_eq!(clamped.max_refs, MAX_AX_REFS);

    let pruned = prune_and_cap_tree(root, 1, 777, Some(1), None, &opts);
    assert_eq!(pruned.ref_count, MAX_AX_REFS);
    assert_eq!(pruned.refs.first().unwrap().ref_id, "e1");
    assert_eq!(pruned.refs.last().unwrap().ref_id, "e150");
    assert!(pruned.truncated);
    assert!(pruned.root.children[149].ref_id.as_deref() == Some("e150"));
    assert!(pruned.root.children[150].ref_id.is_none());

    // Node cap = 5 stops emitting beyond 5 nodes.
    let node_capped = prune_and_cap_tree(
        UiNode::new("AXWindow").with_children(
            (0..20)
                .map(|i| UiNode::new("AXButton").with_title(format!("B{i}")))
                .collect(),
        ),
        2,
        777,
        Some(1),
        None,
        &AxInspectOptions {
            max_depth: 6,
            max_nodes: 5,
            max_refs: 150,
            include_non_interactive: true,
        },
    );
    assert_eq!(node_capped.node_count, 5);
    assert!(node_capped.truncated);

    // Depth cap = 2 cuts off deeper descendants and sets truncated = true.
    let deep = UiNode::new("AXWindow").with_children(vec![
        UiNode::new("AXToolbar")
            .with_title("Top")
            .with_children(vec![
                UiNode::new("AXGroup")
                    .with_title("Inner")
                    .with_children(vec![UiNode::new("AXButton").with_title("Too Deep")]),
            ]),
    ]);
    let depth_capped = prune_and_cap_tree(
        deep,
        3,
        777,
        Some(1),
        None,
        &AxInspectOptions {
            max_depth: 2,
            max_nodes: 100,
            max_refs: 150,
            include_non_interactive: true,
        },
    );
    assert!(depth_capped.truncated);
    assert_eq!(depth_capped.ref_count, 0);
}

#[test]
fn ui_ref_table_invalidation_distinguishes_stale_vs_unknown_refs() {
    let mut table = UiRefTable::new();
    assert!(table.is_empty());

    let entry = |id: &str, generation: u64| UiRefEntry {
        ref_id: id.to_string(),
        generation,
        pid: 123,
        window_id: Some(10),
        bundle_id: Some("com.apple.Notes".to_string()),
        role: "AXButton".to_string(),
        title: Some("New".to_string()),
        bounds: None,
        actions: vec!["AXPress".to_string()],
        press_only: false,
        native_token: Some(1),
    };

    table.replace(1, 123, Some(10), vec![entry("e1", 1), entry("e2", 1)]);
    assert_eq!(table.len(), 2);
    assert_eq!(table.resolve("e1").unwrap().generation, 1);
    assert_eq!(
        table
            .resolve_with_generation("e1", Some(1))
            .unwrap()
            .generation,
        1
    );

    // Replacing with generation 2 (only e1) retires e2 -> StaleRef; e1 with gen 1 -> StaleRef.
    table.replace(2, 123, Some(10), vec![entry("e1", 2)]);
    assert!(
        matches!(table.resolve("e2"), Err(DesktopError::StaleRef { ref_id, .. }) if ref_id == "e2")
    );
    assert!(matches!(
        table.resolve_with_generation("e1", Some(1)),
        Err(DesktopError::StaleRef { ref_id, .. }) if ref_id == "e1"
    ));
    assert!(matches!(
        table.resolve("e99"),
        Err(DesktopError::UnknownRef { ref_id }) if ref_id == "e99"
    ));

    // Full invalidation retires e1 as well.
    let bumped = table.invalidate();
    assert_eq!(bumped, 3);
    assert!(table.is_empty());
    assert!(
        matches!(table.resolve("e1"), Err(DesktopError::StaleRef { ref_id, .. }) if ref_id == "e1")
    );
}

#[test]
fn switching_window_focus_invalidates_prior_window_refs_in_mock() {
    let policy = AccessPolicy::with_exclude_pid(1);
    let win_a = make_window(
        10,
        200,
        "Notes",
        Some("com.apple.Notes"),
        Rect::new(0.0, 0.0, 500.0, 500.0),
    );
    let win_b = make_window(
        11,
        201,
        "Safari",
        Some("com.apple.Safari"),
        Rect::new(500.0, 0.0, 500.0, 500.0),
    );

    let backend = MockDesktopBackend::new()
        .with_windows(vec![win_a, win_b])
        .with_ui_tree(
            10,
            UiNode::new("AXWindow").with_children(vec![UiNode::new("AXButton").with_title("Save")]),
        );

    let (snap, table) = backend
        .inspect_ui(10, &AxInspectOptions::default(), &policy)
        .unwrap();
    assert_eq!(snap.ref_count, 1);
    assert!(table.resolve("e1").is_ok());

    let cancel = CancellationToken::new();
    assert!(
        backend
            .perform_action(
                &DesktopAction::AxPress {
                    ref_id: "e1".to_string()
                },
                &policy,
                &cancel
            )
            .is_ok()
    );

    // Focus another window -> e1 from window 10 becomes stale!
    backend.focus_window(11, &policy).unwrap();
    let stale = backend.perform_action(
        &DesktopAction::AxPress {
            ref_id: "e1".to_string(),
        },
        &policy,
        &cancel,
    );
    assert!(matches!(stale, Err(DesktopError::StaleRef { ref_id, .. }) if ref_id == "e1"));
}

// ============================================================================
// 4. Hotkey Parsing & UTF-16 Surrogate-Safe Chunking
// ============================================================================

#[test]
fn hotkey_spec_parses_aliases_normalizes_and_maps_virtual_keycodes() {
    let spec = HotkeySpec::parse("Shift+Command+P").unwrap();
    assert_eq!(spec.key, "p");
    assert_eq!(
        spec.modifiers,
        vec![KeyModifier::Command, KeyModifier::Shift]
    );
    assert_eq!(spec.canonical_string(), "cmd+shift+p");
    assert_eq!(spec.virtual_key_code(), Some(0x23));
    assert_eq!(
        spec.modifier_flags(),
        KeyModifier::Command.cg_event_flag() | KeyModifier::Shift.cg_event_flag()
    );

    // Duplicate modifiers deduplicated, Unicode symbols supported.
    let dup = HotkeySpec::parse("⌘+cmd+⌥+alt+left").unwrap();
    assert_eq!(dup.canonical_string(), "cmd+opt+left");
    assert_eq!(dup.virtual_key_code(), Some(0x7B));

    // Escape & Return aliases.
    let esc = HotkeySpec::parse("esc").unwrap();
    assert_eq!(esc.key, "escape");
    assert_eq!(esc.virtual_key_code(), Some(0x35));

    let ret = HotkeySpec::parse("ctrl+enter").unwrap();
    assert_eq!(ret.key, "return");
    assert_eq!(ret.virtual_key_code(), Some(0x24));

    // Literal `+` key (`cmd++`) sets implicit Shift bit on ANSI `=` key.
    let zoom_in = HotkeySpec::parse("cmd++").unwrap();
    assert_eq!(zoom_in.key, "plus");
    assert_eq!(zoom_in.virtual_key_code(), Some(0x18));
    assert_ne!(
        zoom_in.modifier_flags() & KeyModifier::Shift.cg_event_flag(),
        0
    );

    // Invalid specs fail cleanly.
    for bad in [
        "",
        "   ",
        "cmd",
        "cmd+shift",
        "cmd+a+b",
        "cmd+unknownkey",
        "cmd+",
        "+a",
    ] {
        assert!(
            matches!(
                HotkeySpec::parse(bad),
                Err(DesktopError::InvalidArgument { .. })
            ),
            "expected '{bad}' to fail parsing"
        );
    }
}

#[test]
fn unicode_utf16_chunking_respects_20_unit_limit_without_splitting_surrogate_pairs() {
    assert!(chunk_utf16_for_cgevent("", UNICODE_CHUNK_UTF16_UNITS).is_empty());

    // 19 ASCII units + 1 emoji (2 UTF-16 units) = 21 units -> must split BEFORE the emoji!
    let tricky = format!("{}🚀abc", "a".repeat(19));
    let chunks = chunk_utf16_for_cgevent(&tricky, UNICODE_CHUNK_UTF16_UNITS);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].len(), 19);
    assert_eq!(chunks[1].len(), 5); // 2 (🚀) + 3 (abc)

    // Verify every chunk decodes cleanly back to valid UTF-8 and reconstructs original string.
    let mut reconstructed = String::new();
    for chunk in &chunks {
        assert!(chunk.len() <= UNICODE_CHUNK_UTF16_UNITS);
        let piece = String::from_utf16(chunk).expect("chunk must never split a surrogate pair");
        reconstructed.push_str(&piece);
    }
    assert_eq!(reconstructed, tricky);

    // Pure emoji stream (15 emojis = 30 UTF-16 units) -> 2 chunks of 20 and 10 units.
    let emojis = "🎉".repeat(15);
    let emoji_chunks = chunk_utf16_for_cgevent(&emojis, UNICODE_CHUNK_UTF16_UNITS);
    assert_eq!(emoji_chunks.len(), 2);
    assert_eq!(emoji_chunks[0].len(), 20);
    assert_eq!(emoji_chunks[1].len(), 10);
    let rebuilt: String = emoji_chunks
        .iter()
        .map(|c| String::from_utf16(c).unwrap())
        .collect();
    assert_eq!(rebuilt, emojis);
}

// ============================================================================
// 5. Batch Validation, Wait Bounds, Esc Cancellation & RAII Guard
// ============================================================================

#[test]
fn batch_and_action_validation_enforce_limits() {
    assert!(matches!(
        validate_batch(&[]),
        Err(DesktopError::InvalidArgument { .. })
    ));

    let eight: Vec<DesktopAction> = (0..MAX_BATCH_ACTIONS)
        .map(|_| DesktopAction::Wait { duration_ms: 100 })
        .collect();
    assert!(validate_batch(&eight).is_ok());

    let nine: Vec<DesktopAction> = (0..=MAX_BATCH_ACTIONS)
        .map(|_| DesktopAction::Wait { duration_ms: 100 })
        .collect();
    assert!(matches!(
        validate_batch(&nine),
        Err(DesktopError::InvalidArgument { .. })
    ));

    // Wait boundary: 5000ms allowed, 5001ms rejected.
    assert!(
        validate_action(&DesktopAction::Wait {
            duration_ms: MAX_WAIT_MS
        })
        .is_ok()
    );
    assert!(matches!(
        validate_action(&DesktopAction::Wait {
            duration_ms: MAX_WAIT_MS + 1
        }),
        Err(DesktopError::InvalidArgument { .. })
    ));

    // Drag duration boundary & bad click counts / NaN coordinates rejected.
    assert!(matches!(
        validate_action(&DesktopAction::Drag {
            from_x: 0.0,
            from_y: 0.0,
            to_x: 10.0,
            to_y: 10.0,
            button: MouseButton::Left,
            duration_ms: MAX_WAIT_MS + 1,
        }),
        Err(DesktopError::InvalidArgument { .. })
    ));
    assert!(matches!(
        validate_action(&DesktopAction::Click {
            x: 10.0,
            y: 10.0,
            button: MouseButton::Left,
            clicks: 0,
        }),
        Err(DesktopError::InvalidArgument { .. })
    ));
    assert!(matches!(
        validate_action(&DesktopAction::Click {
            x: f64::NAN,
            y: 10.0,
            button: MouseButton::Left,
            clicks: 1,
        }),
        Err(DesktopError::InvalidArgument { .. })
    ));
}

#[test]
fn physical_esc_cancels_batch_mid_execution_and_guard_cleans_up_on_drop() {
    let policy = AccessPolicy::with_exclude_pid(1);
    let win = make_window(
        10,
        500,
        "TextEdit",
        Some("com.apple.TextEdit"),
        Rect::new(0.0, 0.0, 800.0, 600.0),
    );
    let backend = MockDesktopBackend::new().with_windows(vec![win]);
    let cancel = CancellationToken::new();
    let esc_count = Arc::new(AtomicUsize::new(0));
    let esc_count_cb = Arc::clone(&esc_count);

    let guard = backend
        .start_esc_monitor(
            cancel.clone(),
            Arc::new(move || {
                esc_count_cb.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .unwrap();
    assert!(guard.is_active());
    assert!(backend.is_esc_monitor_active());

    // Simulate physical Esc arriving right after the 2nd action completes!
    let backend_for_hook = backend.clone();
    let seen = Arc::new(AtomicUsize::new(0));
    backend.set_action_hook(Some(Arc::new(move |_act| {
        if seen.fetch_add(1, Ordering::SeqCst) == 1 {
            assert!(backend_for_hook.trigger_escape());
        }
    })));

    let actions = vec![
        DesktopAction::MoveMouse { x: 100.0, y: 100.0 },
        DesktopAction::Click {
            x: 100.0,
            y: 100.0,
            button: MouseButton::Left,
            clicks: 1,
        },
        DesktopAction::TypeText {
            text: "never typed".to_string(),
            paste: None,
        },
        DesktopAction::Wait { duration_ms: 1_000 },
    ];

    let err = execute_action_batch(&backend, &actions, &policy, &cancel).unwrap_err();
    assert!(matches!(
        err,
        DesktopError::Aborted {
            completed_actions: 2,
            ..
        }
    ));
    assert_eq!(esc_count.load(Ordering::SeqCst), 1);
    assert_eq!(backend.recorded_actions().len(), 2);

    // Dropping EscMonitorGuard tears down the monitor.
    drop(guard);
    assert!(!backend.is_esc_monitor_active());
    assert!(!backend.trigger_escape());
}

#[test]
fn cancellation_token_wakes_waiting_thread_immediately_without_sleeping() {
    let token = CancellationToken::new();
    let token_worker = token.clone();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let barrier_worker = Arc::clone(&barrier);

    let waiter = std::thread::spawn(move || {
        barrier_worker.wait();
        // Wait up to 5 seconds; cancelled immediately by main thread.
        token_worker.wait_timeout(Duration::from_secs(5))
    });

    barrier.wait();
    token.cancel("physical Esc pressed");

    let was_cancelled = waiter.join().unwrap();
    assert!(was_cancelled);
    assert!(token.is_cancelled());
    assert_eq!(token.reason().as_deref(), Some("physical Esc pressed"));
}

#[test]
fn batch_with_injectable_wait_executes_and_aborts_deterministically() {
    let policy = AccessPolicy::with_exclude_pid(1);
    let win = make_window(
        1,
        100,
        "Safari",
        Some("com.apple.Safari"),
        Rect::new(0.0, 0.0, 1_000.0, 800.0),
    );
    let backend = MockDesktopBackend::new().with_windows(vec![win]);
    let cancel = CancellationToken::new();

    let batch = vec![
        DesktopAction::MoveMouse { x: 10.0, y: 10.0 },
        DesktopAction::Wait { duration_ms: 5_000 },
        DesktopAction::Hotkey {
            spec: HotkeySpec::parse("cmd+r").unwrap(),
        },
    ];

    let mut waited_ms = Vec::new();
    let out = execute_action_batch_with_wait(&backend, &batch, &policy, &cancel, |dur, _| {
        waited_ms.push(dur.as_millis() as u64);
        false
    })
    .unwrap();
    assert_eq!(out.completed.len(), 3);
    assert_eq!(waited_ms, vec![5_000]);

    // Cancel during wait -> aborted after 1 completed action.
    let err = execute_action_batch_with_wait(&backend, &batch, &policy, &cancel, |_, tok| {
        tok.cancel("esc during wait");
        true
    })
    .unwrap_err();
    assert!(matches!(
        err,
        DesktopError::Aborted {
            completed_actions: 1,
            ..
        }
    ));
}

#[test]
fn esc_monitor_guard_stop_is_idempotent() {
    let stopped = Arc::new(AtomicUsize::new(0));
    let stopped_clone = Arc::clone(&stopped);
    let mut guard = EscMonitorGuard::new(move || {
        stopped_clone.fetch_add(1, Ordering::SeqCst);
    });
    assert!(guard.is_active());
    guard.stop();
    assert!(!guard.is_active());
    guard.stop();
    drop(guard);
    assert_eq!(stopped.load(Ordering::SeqCst), 1);
}

// ============================================================================
// 6. End-to-End Mock Flows, TCC Gates & Non-macOS Stub Contract
// ============================================================================

#[test]
fn mock_end_to_end_flow_tcc_hud_settings_screenshot_ax_and_input() {
    let policy = AccessPolicy::with_exclude_pid(10);
    let mut safari = make_window(
        42,
        200,
        "Safari",
        Some("com.apple.Safari"),
        Rect::new(100.0, 50.0, 1_200.0, 800.0),
    );
    safari.is_focused = true;

    let tree = UiNode::new("AXWindow")
        .with_title("Example")
        .with_children(vec![
            UiNode::new("AXTextField")
                .with_title("Address")
                .with_bounds(Rect::new(200.0, 80.0, 600.0, 30.0)),
            UiNode::new("AXButton")
                .with_title("Reload")
                .with_actions(["AXPress"])
                .with_bounds(Rect::new(820.0, 80.0, 40.0, 30.0)),
        ]);

    let backend = MockDesktopBackend::new()
        .with_displays(vec![MockDisplay {
            display_id: 7,
            bounds: Rect::new(0.0, 0.0, 1_440.0, 900.0),
            backing_scale: 2.0,
        }])
        .with_windows(vec![safari])
        .with_ui_tree(42, tree);

    // TCC check + prompt-only request outcomes vs System Settings deep links.
    assert!(backend.tcc_status().unwrap().all_granted());
    backend.set_permission_request_outcome(
        SystemSettingsPane::ScreenRecording,
        TccPermissionRequestOutcome::NeedsSystemSettings,
    );
    backend.set_permission_request_outcome(
        SystemSettingsPane::Accessibility,
        TccPermissionRequestOutcome::PromptShown,
    );
    assert_eq!(
        backend
            .request_tcc_permission(SystemSettingsPane::ScreenRecording)
            .unwrap(),
        TccPermissionRequestOutcome::NeedsSystemSettings
    );
    assert_eq!(
        backend
            .request_tcc_permission(SystemSettingsPane::Accessibility)
            .unwrap(),
        TccPermissionRequestOutcome::PromptShown
    );
    backend.set_permission_request_outcome(
        SystemSettingsPane::Accessibility,
        TccPermissionRequestOutcome::Granted,
    );
    assert_eq!(
        backend
            .request_tcc_permission(SystemSettingsPane::Accessibility)
            .unwrap(),
        TccPermissionRequestOutcome::Granted
    );
    assert_eq!(
        backend.requested_permissions(),
        vec![
            SystemSettingsPane::ScreenRecording,
            SystemSettingsPane::Accessibility,
            SystemSettingsPane::Accessibility,
        ]
    );
    assert!(
        backend.opened_settings_panes().is_empty(),
        "request_tcc_permission must not record an opened System Settings pane"
    );
    backend
        .open_system_settings(SystemSettingsPane::Accessibility)
        .unwrap();
    backend
        .open_system_settings(SystemSettingsPane::ScreenRecording)
        .unwrap();
    assert_eq!(
        backend.opened_settings_panes(),
        vec![
            SystemSettingsPane::Accessibility,
            SystemSettingsPane::ScreenRecording
        ]
    );
    assert_eq!(
        backend.requested_permissions(),
        vec![
            SystemSettingsPane::ScreenRecording,
            SystemSettingsPane::Accessibility,
            SystemSettingsPane::Accessibility,
        ]
    );
    assert!(
        SystemSettingsPane::Accessibility
            .url()
            .contains("Privacy_Accessibility")
    );
    assert!(
        SystemSettingsPane::ScreenRecording
            .url()
            .contains("Privacy_ScreenCapture")
    );

    // HUD lifecycle.
    let hud = HudState::new("Session 1", "Controlling Safari").with_detail("Clicking Reload");
    backend.show_hud(&hud).unwrap();
    assert_eq!(backend.current_hud().as_ref(), Some(&hud));
    backend.hide_hud().unwrap();
    assert_eq!(backend.current_hud(), None);
    assert_eq!(backend.hud_history().len(), 2);

    // Screenshot PNG & JPEG with zoom.
    let png = backend
        .capture_screenshot(
            &ScreenshotRequest::window(42).with_region(Rect::new(200.0, 80.0, 300.0, 200.0)),
            &policy,
        )
        .unwrap();
    assert_eq!(png.format, ImageFormat::Png);
    assert!(png.bytes.starts_with(b"\x89PNG"));
    assert_eq!(png.coordinate_space.image_width, 600);
    assert_eq!(png.coordinate_space.image_height, 400);

    let jpg = backend
        .capture_screenshot(
            &ScreenshotRequest::display(Some(7)).with_format(ImageFormat::jpeg_default()),
            &policy,
        )
        .unwrap();
    assert_eq!(jpg.format.mime_type(), "image/jpeg");
    assert_eq!(jpg.format.extension(), "jpg");
    assert!(jpg.bytes.starts_with(&[0xFF, 0xD8]));

    // Inspect UI + AX actions + keyboard + scroll batch.
    let (snap, _table) = backend
        .inspect_ui(42, &AxInspectOptions::default(), &policy)
        .unwrap();
    assert_eq!(snap.ref_count, 2);

    let cancel = CancellationToken::new();
    let batch = vec![
        DesktopAction::AxSetValue {
            ref_id: "e1".to_string(),
            value: "https://example.com".to_string(),
        },
        DesktopAction::AxPress {
            ref_id: "e2".to_string(),
        },
        DesktopAction::Scroll {
            x: 500.0,
            y: 400.0,
            delta_x: 0,
            delta_y: -120,
        },
        DesktopAction::TypeText {
            text: "hello 世界".to_string(),
            paste: None,
        },
    ];
    let result = execute_action_batch(&backend, &batch, &policy, &cancel).unwrap();
    assert_eq!(result.completed.len(), 4);

    // Missing TCC permissions produce structured PermissionDenied / Unsupported errors.
    backend.set_tcc_status(TccStatus {
        accessibility: false,
        screen_recording: false,
        macos_supported: true,
    });
    assert!(matches!(
        backend.inspect_ui(42, &AxInspectOptions::default(), &policy),
        Err(DesktopError::PermissionDenied {
            permission: TccPermission::Accessibility,
            ..
        })
    ));
    assert!(matches!(
        backend.capture_screenshot(&ScreenshotRequest::display(None), &policy),
        Err(DesktopError::PermissionDenied {
            permission: TccPermission::ScreenRecording,
            ..
        })
    ));

    backend.set_tcc_status(TccStatus {
        accessibility: true,
        screen_recording: true,
        macos_supported: false,
    });
    assert!(matches!(
        backend.capture_screenshot(&ScreenshotRequest::display(None), &policy),
        Err(DesktopError::Unsupported { .. })
    ));
}

#[test]
fn unsupported_stub_returns_unsupported_for_all_operations() {
    let stub = UnsupportedDesktopBackend::new();
    let policy = AccessPolicy::current_process();
    let cancel = CancellationToken::new();

    assert!(matches!(
        stub.tcc_status(),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.request_tcc_permission(SystemSettingsPane::Accessibility),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.open_system_settings(SystemSettingsPane::Accessibility),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.list_windows(&policy),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.focus_window(1, &policy),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.inspect_ui(1, &AxInspectOptions::default(), &policy),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.capture_screenshot(&ScreenshotRequest::display(None), &policy),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.hit_test(0.0, 0.0, &policy),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.perform_action(&DesktopAction::Wait { duration_ms: 1 }, &policy, &cancel),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.start_esc_monitor(cancel, Arc::new(|| {})),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.show_hud(&HudState::new("s", "active")),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.hide_hud(),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.show_overlay_effect(&OverlayEffect::CursorMove { x: 10.0, y: 20.0 }),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.hide_overlay(),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.start_capture_stream(&policy),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.stop_capture_stream(),
        Err(DesktopError::Unsupported { .. })
    ));
    assert_eq!(stub.latest_frame_signature().unwrap(), None);
    assert_eq!(stub.app_identity_for_pid(1).unwrap(), None);
    assert!(matches!(
        stub.resolve_app(&AppTargetQuery {
            app_name: Some("Safari".into()),
            bundle_id: None,
        }),
        Err(DesktopError::Unsupported { .. })
    ));
    assert!(matches!(
        stub.open_app(
            &AppTargetQuery {
                app_name: Some("Safari".into()),
                bundle_id: None,
            },
            &policy
        ),
        Err(DesktopError::Unsupported { .. })
    ));
    stub.invalidate_refs();
}

#[cfg(target_os = "macos")]
#[test]
fn macos_native_backend_safe_non_interactive_smoke() {
    let backend = cypher_desktop_control::native_backend();
    let status = backend.tcc_status().unwrap();
    // On macOS 14+ host, ScreenCaptureKit weak symbol resolves.
    assert!(status.macos_supported);

    // Without NSApp initialized in test process, HUD & virtual cursor overlay calls must be safe no-ops.
    backend
        .show_hud(&HudState::new("Test", "Smoke check"))
        .unwrap();
    backend.hide_hud().unwrap();
    backend
        .show_overlay_effect(&OverlayEffect::CursorMove { x: 120.0, y: 240.0 })
        .unwrap();
    backend
        .show_overlay_effect(&OverlayEffect::Click {
            x: 120.0,
            y: 240.0,
            clicks: 2,
        })
        .unwrap();
    backend
        .show_overlay_effect(&OverlayEffect::Drag {
            from_x: 100.0,
            from_y: 100.0,
            to_x: 200.0,
            to_y: 200.0,
            duration_ms: 80,
        })
        .unwrap();
    backend
        .show_overlay_effect(&OverlayEffect::Scroll {
            x: 150.0,
            y: 150.0,
            delta_x: 0,
            delta_y: -40,
        })
        .unwrap();
    backend
        .show_overlay_effect(&OverlayEffect::HighlightRect {
            bounds: Rect::new(50.0, 60.0, 120.0, 36.0),
        })
        .unwrap();
    backend.hide_overlay().unwrap();

    // Persistent SCStream start/stop is non-crashing (returns PermissionDenied when Screen
    // Recording isn't granted in the test process, or Ok when granted) and stop is idempotent.
    let policy = AccessPolicy::current_process();
    match backend.start_capture_stream(&policy) {
        Ok(()) => backend.stop_capture_stream().unwrap(),
        Err(DesktopError::PermissionDenied {
            permission: TccPermission::ScreenRecording,
            ..
        }) => {
            backend.stop_capture_stream().unwrap();
        }
        Err(other) => panic!("unexpected start_capture_stream error in smoke test: {other:?}"),
    }

    // Clearing refs without an active snapshot is safe.
    backend.invalidate_refs();

    // Listing windows (even without Screen Recording) never includes our own PID or blocked apps.
    if let Ok(windows) = backend.list_windows(&policy) {
        let my_pid = std::process::id();
        for win in &windows {
            assert_ne!(win.pid, my_pid);
            assert!(!policy.is_blocked_bundle_id(win.bundle_id.as_deref()));
        }
    }

    // Confirm DesktopBackend is Send + Sync and object-safe for both native and mock.
    fn assert_backend<B: DesktopBackend + Send + Sync + 'static>(_b: B) {}
    assert_backend(cypher_desktop_control::native_backend());
    assert_backend(MockDesktopBackend::new());
    let _boxed: Box<dyn DesktopBackend> = Box::new(cypher_desktop_control::native_backend());

    // Frame signature probe returns None safely when stream is stopped.
    assert_eq!(backend.latest_frame_signature().unwrap(), None);

    // Self-PID lookup is non-crashing and pre-launch metadata resolution finds Finder without launching.
    let _ = backend.app_identity_for_pid(std::process::id()).unwrap();
    let finder = backend
        .resolve_app(&AppTargetQuery {
            app_name: Some("Finder".into()),
            bundle_id: Some("com.apple.finder".into()),
        })
        .unwrap();
    assert_eq!(finder.bundle_id.as_deref(), Some("com.apple.finder"));
}

#[test]
fn keyboard_actions_reject_blocked_or_self_frontmost_windows() {
    let self_pid = 8_000;
    let policy = AccessPolicy::with_exclude_pid(self_pid);
    let cancel = CancellationToken::new();

    let mut self_focused = make_window(
        1,
        self_pid,
        "Cypher",
        Some("ai.mvp-lab.cypher"),
        Rect::new(0.0, 0.0, 800.0, 600.0),
    );
    self_focused.is_focused = true;

    let backend = MockDesktopBackend::new().with_windows(vec![self_focused]);
    assert_eq!(
        backend.perform_action(
            &DesktopAction::TypeText {
                text: "secret".to_string(),
                paste: None,
            },
            &policy,
            &cancel,
        ),
        Err(DesktopError::SelfBlocked { pid: self_pid })
    );

    let mut keychain_focused = make_window(
        2,
        9_001,
        "Keychain Access",
        Some("com.apple.keychainaccess"),
        Rect::new(0.0, 0.0, 600.0, 500.0),
    );
    keychain_focused.is_focused = true;
    backend.set_windows(vec![keychain_focused]);

    assert_eq!(
        backend.perform_action(
            &DesktopAction::Hotkey {
                spec: HotkeySpec::parse("cmd+c").unwrap(),
            },
            &policy,
            &cancel,
        ),
        Err(DesktopError::AppBlocked {
            bundle_id: "com.apple.keychainaccess".to_string(),
        })
    );
}

#[test]
fn embedded_controls_are_visible_but_never_issue_mutation_refs() {
    let tree = UiNode::new("AXWindow").with_children(vec![
        UiNode::new("AXButton")
            .with_title("Find locally")
            .with_native_token(0),
        UiNode::new("AXTextField")
            .with_title("Address")
            .with_native_token(3),
    ]);
    let out = prune_and_cap_tree(tree, 42, 3, Some(4), None, &AxInspectOptions::default());
    assert_eq!(out.root.children.len(), 2);
    assert_eq!(out.root.children[0].ref_id, None);
    assert_eq!(out.refs.len(), 1);
    assert_eq!(out.refs[0].native_token, Some(3));
}

#[test]
fn ax_pruning_respects_include_non_interactive_false_and_subrole_secure_redaction() {
    let mut subrole_secure = UiNode::new("AXTextField")
        .with_title("PIN")
        .with_value("9999");
    subrole_secure.subrole = Some("AXSecureTextField".to_string());

    let static_label = UiNode::new("AXStaticText").with_title("Decorative caption");
    let action_btn = UiNode::new("AXButton").with_title("Continue");

    let root =
        UiNode::new("AXWindow").with_children(vec![static_label, subrole_secure, action_btn]);

    let pruned = prune_and_cap_tree(
        root,
        1,
        500,
        Some(1),
        None,
        &AxInspectOptions {
            include_non_interactive: false,
            ..AxInspectOptions::default()
        },
    );

    // Static text leaf stripped; subrole-secure field redacted & kept; button kept.
    assert_eq!(pruned.root.children.len(), 2);
    assert_eq!(pruned.root.children[0].title.as_deref(), Some("PIN"));
    assert_eq!(pruned.root.children[0].value, None);
    assert_eq!(pruned.root.children[0].ref_id.as_deref(), Some("e1"));
    assert_eq!(pruned.root.children[1].title.as_deref(), Some("Continue"));
    assert_eq!(pruned.root.children[1].ref_id.as_deref(), Some("e2"));
}

#[test]
fn mock_overlay_effects_and_capture_stream_lifecycle() {
    let policy = AccessPolicy::with_exclude_pid(1_000);
    let cancel = CancellationToken::new();
    let win = make_window(
        50,
        2_000,
        "Notes",
        Some("com.apple.Notes"),
        Rect::new(100.0, 100.0, 600.0, 400.0),
    );
    let ax_bounds = Rect::new(120.0, 140.0, 140.0, 32.0);
    let tree = UiNode::new("AXWindow").with_children(vec![
        UiNode::new("AXButton")
            .with_title("New Note")
            .with_bounds(ax_bounds)
            .with_actions(["AXPress"]),
    ]);
    let backend = MockDesktopBackend::new()
        .with_windows(vec![win])
        .with_ui_tree(50, tree);

    // 1. Capture stream starts cleanly when Screen Recording is granted and stops cleanly.
    assert!(!backend.is_capture_stream_active());
    backend.start_capture_stream(&policy).unwrap();
    assert!(backend.is_capture_stream_active());
    assert_eq!(backend.capture_stream_start_count(), 1);
    backend.stop_capture_stream().unwrap();
    assert!(!backend.is_capture_stream_active());
    assert_eq!(backend.capture_stream_stop_count(), 1);

    // 2. Injected SCStream start error leaves stream inactive without affecting one-shot capture.
    backend.set_stream_start_error(Some(DesktopError::Platform {
        detail: "simulated stream start failure".into(),
    }));
    assert!(matches!(
        backend.start_capture_stream(&policy),
        Err(DesktopError::Platform { .. })
    ));
    assert!(!backend.is_capture_stream_active());
    backend
        .capture_screenshot(&ScreenshotRequest::display(None), &policy)
        .unwrap();

    // 3. Pointer & AX actions emit matching overlay effects; hide_overlay clears visibility.
    backend
        .inspect_ui(50, &AxInspectOptions::default(), &policy)
        .unwrap();
    backend
        .perform_action(
            &DesktopAction::AxPress {
                ref_id: "e1".into(),
            },
            &policy,
            &cancel,
        )
        .unwrap();
    backend
        .perform_action(
            &DesktopAction::Click {
                x: 200.0,
                y: 250.0,
                button: MouseButton::Left,
                clicks: 2,
            },
            &policy,
            &cancel,
        )
        .unwrap();
    backend
        .perform_action(
            &DesktopAction::Scroll {
                x: 220.0,
                y: 260.0,
                delta_x: 0,
                delta_y: -120,
            },
            &policy,
            &cancel,
        )
        .unwrap();
    assert!(backend.is_overlay_visible());
    assert_eq!(
        backend.recorded_overlay_effects(),
        vec![
            OverlayEffect::HighlightRect { bounds: ax_bounds },
            OverlayEffect::Click {
                x: 200.0,
                y: 250.0,
                clicks: 2,
            },
            OverlayEffect::Scroll {
                x: 220.0,
                y: 260.0,
                delta_x: 0,
                delta_y: -120,
            },
        ]
    );

    backend.hide_overlay().unwrap();
    assert!(!backend.is_overlay_visible());
    assert!(backend.overlay_history().last().unwrap().is_none());
}

// ============================================================================
// Computer Use v1.2a: Smart Settle Signatures, open_app & Click Visual Markers
// ============================================================================

#[test]
fn frame_signature_diff_and_stability_thresholds_and_mock_queue() {
    let base = FrameSignature::uniform(1, 100);
    assert_eq!(base.luma.len(), FRAME_SIGNATURE_LEN);

    // Identical or tiny caret-blink-level jitter stays stable and does not trigger change.
    let caret_jitter = FrameSignature::with_block_override(2, 100, 42, 105);
    assert!(!caret_jitter.has_meaningful_change(&base));
    assert!(caret_jitter.is_stable_relative_to(&base));

    // Localized UI button highlight in a single block triggers meaningful change.
    let button_change = FrameSignature::with_block_override(3, 100, 42, 130);
    assert!(button_change.has_meaningful_change(&base));
    assert!(!button_change.is_stable_relative_to(&base));

    // Global subtle shift >= 1.5 luma also triggers meaningful change.
    let global_shift = FrameSignature::uniform(4, 103);
    assert!(global_shift.has_meaningful_change(&base));

    // Dimension mismatch always counts as changed and unstable.
    let mismatch = FrameSignature {
        sequence: 5,
        display_id: None,
        grid_width: 16,
        grid_height: 9,
        luma: vec![100; 144],
    };
    assert!(mismatch.has_meaningful_change(&base));
    assert!(!mismatch.is_stable_relative_to(&base));

    // MockDesktopBackend returns None when stream is inactive, then drains queue when active.
    let policy = AccessPolicy::with_exclude_pid(1_000);
    let backend = MockDesktopBackend::new();
    backend.push_frame_signatures([base.clone(), button_change.clone()]);
    assert_eq!(backend.latest_frame_signature().unwrap(), None);

    backend.start_capture_stream(&policy).unwrap();
    assert_eq!(backend.latest_frame_signature().unwrap(), Some(base));
    assert_eq!(
        backend.latest_frame_signature().unwrap(),
        Some(button_change.clone())
    );
    // Steady state keeps returning last popped frame until new frames arrive.
    assert_eq!(
        backend.latest_frame_signature().unwrap(),
        Some(button_change)
    );
    assert_eq!(backend.frame_signature_probe_count(), 3);
}

#[test]
fn blocked_app_names_and_mock_open_app_lifecycle_and_delayed_window() {
    assert!(!DEFAULT_BLOCKED_APP_NAMES.is_empty());
    assert!(is_default_blocked_app_name("1Password"));
    assert!(is_default_blocked_app_name("1password.app"));
    assert!(is_default_blocked_app_name("  Keychain Access.APP "));
    assert!(!is_default_blocked_app_name("Notes"));
    assert_eq!(normalize_app_name("  Safari.app "), "Safari");

    let self_pid = 1_000;
    let policy = AccessPolicy::with_exclude_pid(self_pid)
        .with_extra_blocked_bundle_ids(["com.example.Vault"]);
    assert!(policy.is_blocked_app_name(Some("Bitwarden")));
    assert!(policy.is_blocked_app_name(Some("com.example.Vault")));
    assert!(matches!(
        policy.check_app_target(Some(self_pid), Some("Any"), None),
        Err(DesktopError::SelfBlocked { pid: 1_000 })
    ));
    assert!(matches!(
        policy.check_app_target(None, Some("1Password"), None),
        Err(DesktopError::AppBlocked { .. })
    ));

    let notes_win = make_window(
        77,
        3_001,
        "Notes",
        Some("com.apple.Notes"),
        Rect::new(100.0, 100.0, 600.0, 400.0),
    );
    let calc_win = make_window(
        88,
        3_002,
        "Calculator",
        Some("com.apple.calculator"),
        Rect::new(200.0, 200.0, 320.0, 420.0),
    );

    let backend = MockDesktopBackend::new()
        .with_windows(vec![notes_win.clone()])
        .with_installed_apps(vec![
            MockInstalledApp::new("Calculator", Some("com.apple.calculator".into()), 3_002)
                .with_launch_window(calc_win.clone(), 2),
        ]);
    backend.set_app_identity_for_pid(
        self_pid,
        ResolvedAppInfo {
            app_name: "Cypher".into(),
            bundle_id: Some("ai.mvp-lab.cypher".into()),
            bundle_path: Some("/Applications/Cypher.app".into()),
            pid: Some(self_pid),
            is_running: true,
        },
    );
    assert_eq!(
        backend
            .app_identity_for_pid(self_pid)
            .unwrap()
            .unwrap()
            .bundle_id
            .as_deref(),
        Some("ai.mvp-lab.cypher")
    );

    // Already running app defaults to background attach (launched=false, activated=false),
    // while explicit activate=true activates it.
    let res_notes = backend
        .resolve_app(&AppTargetQuery {
            app_name: Some("Notes.app".into()),
            bundle_id: None,
        })
        .unwrap();
    assert!(res_notes.is_running);
    let open_notes_bg = backend
        .open_app(
            &AppTargetQuery {
                app_name: Some("Notes".into()),
                bundle_id: None,
            },
            &policy,
        )
        .unwrap();
    assert!(!open_notes_bg.launched);
    assert!(!open_notes_bg.activated);
    assert_eq!(open_notes_bg.pid, Some(3_001));

    let open_notes_fg = backend
        .open_app_with_options(
            &AppTargetQuery {
                app_name: Some("Notes".into()),
                bundle_id: None,
            },
            true,
            &policy,
        )
        .unwrap();
    assert!(!open_notes_fg.launched);
    assert!(open_notes_fg.activated);
    assert_eq!(open_notes_fg.pid, Some(3_001));

    // Cold launch app resolves as not running, launches in background by default
    // (launched=true, activated=false), and spawns window after 2 polls without stealing focus.
    let res_calc = backend
        .resolve_app(&AppTargetQuery {
            app_name: None,
            bundle_id: Some("com.apple.calculator".into()),
        })
        .unwrap();
    assert!(!res_calc.is_running);
    let open_calc = backend
        .open_app(
            &AppTargetQuery {
                app_name: None,
                bundle_id: Some("com.apple.calculator".into()),
            },
            &policy,
        )
        .unwrap();
    assert!(open_calc.launched);
    assert!(!open_calc.activated);
    assert_eq!(open_calc.pid, Some(3_002));

    // Poll 1 & 2: Calculator window not yet visible; Poll 3: appears in background (unfocused).
    assert!(
        !backend
            .list_windows(&policy)
            .unwrap()
            .iter()
            .any(|w| w.window_id == 88)
    );
    assert!(
        !backend
            .list_windows(&policy)
            .unwrap()
            .iter()
            .any(|w| w.window_id == 88)
    );
    let after_appear = backend.list_windows(&policy).unwrap();
    let calc_win = after_appear
        .iter()
        .find(|w| w.window_id == 88)
        .expect("Calculator window should appear after delay");
    assert!(!calc_win.is_focused);

    // Explicit activate=true brings Calculator to front.
    let open_calc_fg = backend
        .open_app_with_options(
            &AppTargetQuery {
                app_name: None,
                bundle_id: Some("com.apple.calculator".into()),
            },
            true,
            &policy,
        )
        .unwrap();
    assert!(!open_calc_fg.launched);
    assert!(open_calc_fg.activated);
    let after_activate = backend.list_windows(&policy).unwrap();
    assert_eq!(after_activate[0].window_id, 88);
    assert!(after_activate[0].is_focused);
}

fn encode_solid_image(w: u32, h: u32, rgb: [u8; 3], format: ImageFormat) -> Vec<u8> {
    let mut out = Vec::new();
    match format {
        ImageFormat::Png => {
            let img = RgbaImage::from_pixel(w, h, Rgba([rgb[0], rgb[1], rgb[2], 255]));
            let enc = image::codecs::png::PngEncoder::new(&mut out);
            enc.write_image(img.as_raw(), w, h, ExtendedColorType::Rgba8)
                .unwrap();
        }
        ImageFormat::Jpeg { quality } => {
            let img = RgbImage::from_pixel(w, h, Rgb(rgb));
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut out,
                (quality * 100.0) as u8,
            );
            enc.encode(img.as_raw(), w, h, ExtendedColorType::Rgb8)
                .unwrap();
        }
    }
    out
}

#[test]
fn click_marker_annotates_png_and_jpeg_accurately_with_offset_and_downscale() {
    // Secondary Retina display at negative X origin (-1440, 200), size 1440x900 @ 2x
    // -> native 2880x1800 -> downscaled to 1280x800 (scale = 1280/1440 = 8/9 px/pt).
    let space = ScreenshotCoordinateSpace::compute(
        Rect::new(-1_440.0, 200.0, 1_440.0, 900.0),
        2.0,
        MAX_SCREENSHOT_DIMENSION,
    )
    .unwrap();
    assert_eq!((space.image_width, space.image_height), (1_280, 800));

    // Logical click at (-720, 650) = exact center -> pixel (640, 400).
    let click_pt = Point::new(-720.0, 650.0);

    // 1. Dark background PNG: verify coral crosshair, coral inner ring (~r=10), white outer halo (~r=12.2).
    let dark_png = encode_solid_image(1_280, 800, [20, 24, 30], ImageFormat::Png);
    let annotated_dark = annotate_screenshot_marker(
        &dark_png,
        ImageFormat::Png,
        &space,
        ScreenshotMarker::Click { point: click_pt },
    )
    .unwrap()
    .expect("in-bounds click should annotate");

    let decoded_dark = image::load_from_memory(&annotated_dark).unwrap().to_rgba8();
    assert_eq!(decoded_dark.dimensions(), (1_280, 800));

    let center_px = decoded_dark.get_pixel(640, 400);
    assert!(
        center_px[0] > 180 && center_px[0] > center_px[1] + 80,
        "center crosshair must be coral-red, got {center_px:?}"
    );
    let inner_ring_px = decoded_dark.get_pixel(650, 400); // dx=+10
    assert!(
        inner_ring_px[0] > 180 && inner_ring_px[0] > inner_ring_px[1] + 80,
        "inner ring at r=10 must be coral-red, got {inner_ring_px:?}"
    );
    let outer_halo_px = decoded_dark.get_pixel(653, 400); // dx=+13 (white halo outside coral)
    assert!(
        outer_halo_px[0] > 160 && outer_halo_px[1] > 160 && outer_halo_px[2] > 160,
        "outer halo at r=13 on dark bg must be bright white, got {outer_halo_px:?}"
    );
    // Distant pixel stays completely untouched.
    assert_eq!(decoded_dark.get_pixel(10, 10).0, [20, 24, 30, 255]);

    // 2. Light background JPEG: verify coral ring remains crisp and red-dominant after JPEG encode.
    let light_jpg = encode_solid_image(
        1_280,
        800,
        [245, 245, 245],
        ImageFormat::Jpeg { quality: 0.85 },
    );
    let annotated_light = annotate_screenshot_marker(
        &light_jpg,
        ImageFormat::Jpeg { quality: 0.85 },
        &space,
        ScreenshotMarker::Click { point: click_pt },
    )
    .unwrap()
    .expect("in-bounds JPEG click should annotate");
    assert!(annotated_light.starts_with(&[0xFF, 0xD8]));
    let decoded_light = image::load_from_memory(&annotated_light)
        .unwrap()
        .to_rgba8();
    let ring_light = decoded_light.get_pixel(650, 400);
    assert!(
        ring_light[0] > ring_light[1] + 70 && ring_light[0] > ring_light[2] + 70,
        "inner coral ring on light JPEG bg must stand out in red, got {ring_light:?}"
    );
    let corner_light = decoded_light.get_pixel(10, 10);
    assert!(corner_light[0] > 235 && corner_light[1] > 235 && corner_light[2] > 235);

    // 3. Out-of-bounds click returns Ok(None) without re-encoding.
    let oob = annotate_screenshot_marker(
        &dark_png,
        ImageFormat::Png,
        &space,
        ScreenshotMarker::Click {
            point: Point::new(500.0, 650.0),
        },
    )
    .unwrap();
    assert!(oob.is_none());
}

#[test]
fn drag_marker_draws_start_ring_line_and_end_reticle() {
    // 1:1 logical=pixel window at origin (100, 50), size 300x200.
    let space = ScreenshotCoordinateSpace::compute(
        Rect::new(100.0, 50.0, 300.0, 200.0),
        1.0,
        MAX_SCREENSHOT_DIMENSION,
    )
    .unwrap();
    let base_png = encode_solid_image(300, 200, [40, 44, 52], ImageFormat::Png);

    // Drag from logical (150, 150) -> pixel (50, 100) to logical (310, 150) -> pixel (210, 100).
    let annotated = annotate_screenshot_marker(
        &base_png,
        ImageFormat::Png,
        &space,
        ScreenshotMarker::Drag {
            from: Point::new(150.0, 150.0),
            to: Point::new(310.0, 150.0),
        },
    )
    .unwrap()
    .expect("drag inside bounds should annotate");

    let decoded = image::load_from_memory(&annotated).unwrap().to_rgba8();
    // Start point center (50, 100) is HOLLOW (stays dark background!), while ring at r=5 (55, 100) is coral.
    assert_eq!(decoded.get_pixel(50, 100).0, [40, 44, 52, 255]);
    let start_ring = decoded.get_pixel(55, 100);
    assert!(
        start_ring[0] > 180 && start_ring[0] > start_ring[1] + 70,
        "drag start hollow ring must be coral-red, got {start_ring:?}"
    );
    // Connecting line midpoint (130, 100) is marked coral-red.
    let line_mid = decoded.get_pixel(130, 100);
    assert!(
        line_mid[0] > 180 && line_mid[0] > line_mid[1] + 70,
        "drag connecting line midpoint must be coral-red, got {line_mid:?}"
    );
    // End point center (210, 100) and target ring (220, 100) are coral-red.
    let end_center = decoded.get_pixel(210, 100);
    let end_ring = decoded.get_pixel(220, 100);
    assert!(
        end_center[0] > 180 && end_center[0] > end_center[1] + 70,
        "drag end center crosshair must be coral-red, got {end_center:?}"
    );
    assert!(
        end_ring[0] > 180 && end_ring[0] > end_ring[1] + 70,
        "drag end target ring must be coral-red, got {end_ring:?}"
    );
    // Off-path pixel stays untouched.
    assert_eq!(decoded.get_pixel(130, 40).0, [40, 44, 52, 255]);
}

#[test]
fn ax_menu_validation_and_policy_enforcement() {
    let self_pid = 42_000;
    let policy = AccessPolicy::with_exclude_pid(self_pid);
    let cancel = CancellationToken::new();

    // Validation rejects empty path, whitespace-only component, and > MAX_AX_MENU_DEPTH.
    assert!(matches!(
        validate_action(&DesktopAction::AxMenu { path: vec![] }),
        Err(DesktopError::InvalidArgument { .. })
    ));
    assert!(matches!(
        validate_action(&DesktopAction::AxMenu {
            path: vec!["Format".into(), "   ".into()],
        }),
        Err(DesktopError::InvalidArgument { .. })
    ));
    assert!(matches!(
        validate_action(&DesktopAction::AxMenu {
            path: vec!["A".into(); 9],
        }),
        Err(DesktopError::InvalidArgument { .. })
    ));
    validate_action(&DesktopAction::AxMenu {
        path: vec!["Format".into(), "Bulleted List".into()],
    })
    .expect("valid ax_menu path");

    // Hard self-PID block and sensitive-app blocklist apply to ax_menu.
    let mut self_focused = make_window(
        1,
        self_pid,
        "Cypher",
        Some("ai.mvp-lab.cypher"),
        Rect::new(0.0, 0.0, 800.0, 600.0),
    );
    self_focused.is_focused = true;
    let backend = MockDesktopBackend::new().with_windows(vec![self_focused]);
    assert_eq!(
        backend.perform_action(
            &DesktopAction::AxMenu {
                path: vec!["File".into(), "New".into()],
            },
            &policy,
            &cancel,
        ),
        Err(DesktopError::SelfBlocked { pid: self_pid })
    );

    let mut op_focused = make_window(
        2,
        9_100,
        "1Password",
        Some("com.1password.1password"),
        Rect::new(0.0, 0.0, 600.0, 500.0),
    );
    op_focused.is_focused = true;
    backend.set_windows(vec![op_focused]);
    assert_eq!(
        backend.perform_action(
            &DesktopAction::AxMenu {
                path: vec!["Edit".into(), "Copy".into()],
            },
            &policy,
            &cancel,
        ),
        Err(DesktopError::AppBlocked {
            bundle_id: "com.1password.1password".into(),
        })
    );

    let mut notes = make_window(
        3,
        5_001,
        "Notes",
        Some("com.apple.Notes"),
        Rect::new(0.0, 0.0, 800.0, 600.0),
    );
    notes.is_focused = true;
    backend.set_windows(vec![notes]);
    let out = backend
        .perform_action(
            &DesktopAction::AxMenu {
                path: vec!["Format".into(), "Bulleted List".into()],
            },
            &policy,
            &cancel,
        )
        .expect("normal focused app succeeds");
    assert_eq!(out.action_kind, "ax_menu");
}

#[test]
fn type_text_is_unicode_only_even_for_long_multiline_and_emoji() {
    for text in [
        "",
        "hi",
        "一二三四五六七八九十abc🚀🍀你好😃\n\r第二行长文第三行文字hello",
    ] {
        let chunks = chunk_utf16_for_cgevent(text, UNICODE_CHUNK_UTF16_UNITS);
        assert!(chunks.iter().all(|c| c.len() <= 20));
        assert_eq!(
            chunks
                .iter()
                .map(|c| String::from_utf16(c).unwrap())
                .collect::<String>(),
            text
        );
        for paste in [None, Some(false), Some(true)] {
            let action = DesktopAction::TypeText {
                text: text.into(),
                paste,
            };
            assert_eq!(validate_action(&action).is_err(), paste == Some(true));
        }
    }

    // Backwards-compatible serde round-trip when `paste` is omitted.
    let parsed: DesktopAction =
        serde_json::from_str(r#"{"type":"type_text","text":"hello"}"#).unwrap();
    assert_eq!(
        parsed,
        DesktopAction::TypeText {
            text: "hello".into(),
            paste: None,
        }
    );
}

#[test]
fn chromium_family_classification_and_background_target_routing_contract() {
    use cypher_desktop_control::{
        CHROMIUM_FAMILY_BUNDLE_IDS, DeliveryRoute, DesktopTarget, FocusMode,
        is_chromium_family_bundle_id,
    };

    // Chromium/Electron family classification is case-insensitive and spares native Cocoa apps.
    assert!(CHROMIUM_FAMILY_BUNDLE_IDS.contains(&"com.google.Chrome"));
    for id in [
        "com.google.Chrome",
        "COM.BRAVE.BROWSER",
        "com.microsoft.VSCode",
        "com.tinyspeck.slackmacgap",
        "company.thebrowser.Browser",
        "com.hnc.Discord",
        "com.github.Electron",
    ] {
        assert!(
            is_chromium_family_bundle_id(Some(id)),
            "expected {id} to classify as Chromium/Electron"
        );
    }
    for native in [
        "com.apple.Notes",
        "com.apple.TextEdit",
        "com.apple.Safari",
        "ai.mvp-lab.cypher.test.CuTestTarget",
    ] {
        assert!(
            !is_chromium_family_bundle_id(Some(native)),
            "expected {native} NOT to classify as Chromium/Electron"
        );
    }
    assert!(!is_chromium_family_bundle_id(None));

    // FocusMode defaults to Background and serializes cleanly.
    assert_eq!(FocusMode::default(), FocusMode::Background);
    assert_eq!(
        serde_json::to_string(&DeliveryRoute::BackgroundPid).unwrap(),
        "\"background_pid\""
    );
    assert_eq!(
        serde_json::to_string(&DeliveryRoute::BackgroundAx).unwrap(),
        "\"background_ax\""
    );
    assert_eq!(
        serde_json::to_string(&DeliveryRoute::GuardedForegroundFallback).unwrap(),
        "\"guarded_foreground_fallback\""
    );
    assert_eq!(
        serde_json::to_string(&DeliveryRoute::Foreground).unwrap(),
        "\"foreground\""
    );

    // Non-activating open_app_with_options preserves existing frontmost window,
    // while explicit activate=true brings target to front.
    let self_pid = 42_000;
    let policy = AccessPolicy::with_exclude_pid(self_pid);
    let mut decoy = make_window(
        100,
        5_001,
        "Decoy",
        Some("com.example.Decoy"),
        Rect::new(100.0, 100.0, 600.0, 500.0),
    );
    decoy.is_focused = true;
    let bg_notes = make_window(
        200,
        5_002,
        "Notes",
        Some("com.apple.Notes"),
        Rect::new(100.0, 100.0, 600.0, 500.0), // Fully occluded behind Decoy!
    );
    let bg_chrome = make_window(
        201,
        5_003,
        "Google Chrome",
        Some("com.google.Chrome"),
        Rect::new(100.0, 100.0, 600.0, 500.0),
    );
    let backend = MockDesktopBackend::new().with_windows(vec![
        decoy.clone(),
        bg_notes.clone(),
        bg_chrome.clone(),
    ]);

    let open_bg = backend
        .open_app_with_options(
            &AppTargetQuery {
                app_name: Some("Notes".into()),
                bundle_id: None,
            },
            false,
            &policy,
        )
        .unwrap();
    assert!(!open_bg.activated);
    assert_eq!(backend.frontmost_pid().unwrap(), Some(decoy.pid));
    assert_eq!(backend.recorded_open_app_activates(), vec![false]);

    // PID-targeted background click on occluded Notes lands cleanly with BackgroundPid route,
    // even though Decoy covers the same coordinates.
    let cancel = CancellationToken::new();
    let notes_target = DesktopTarget::from_window(&bg_notes, FocusMode::Background);
    let click_out = backend
        .perform_action_targeted(
            &DesktopAction::Click {
                x: 200.0,
                y: 200.0,
                button: MouseButton::Left,
                clicks: 1,
            },
            Some(&notes_target),
            &policy,
            &cancel,
        )
        .unwrap();
    assert_eq!(click_out.delivery_route, Some(DeliveryRoute::BackgroundPid));
    assert!(
        click_out.hit_test.is_none(),
        "PID submission is not a measured hit"
    );
    assert_eq!(
        backend.recorded_action_targets().last().unwrap().as_ref(),
        Some(&notes_target)
    );
    assert_eq!(backend.frontmost_pid().unwrap(), Some(decoy.pid));

    // Background ax_menu reports BackgroundAx route without stealing focus.
    let menu_out = backend
        .perform_action_targeted(
            &DesktopAction::AxMenu {
                path: vec!["Actions".into(), "Mark Verified".into()],
            },
            Some(&notes_target),
            &policy,
            &cancel,
        )
        .unwrap();
    assert_eq!(menu_out.delivery_route, Some(DeliveryRoute::BackgroundAx));
    assert_eq!(backend.frontmost_pid().unwrap(), Some(decoy.pid));

    // Never fall back to foreground delivery for Chromium.
    let before = backend.recorded_actions();
    let chrome_target = DesktopTarget::from_window(&bg_chrome, FocusMode::Background);
    let chrome_click = backend
        .perform_action_targeted(
            &DesktopAction::Click {
                x: 200.0,
                y: 200.0,
                button: MouseButton::Left,
                clicks: 1,
            },
            Some(&chrome_target),
            &policy,
            &cancel,
        )
        .unwrap_err();
    assert!(chrome_click.to_string().contains("first-mouse"));
    assert_eq!(backend.recorded_actions(), before);

    // SelfBlocked and AppBlocked are enforced on explicit background targets.
    let self_target = DesktopTarget {
        surface: None,
        ax_identity: None,
        pid: self_pid,
        window_id: 999,
        origin_x: 0.0,
        origin_y: 0.0,
        width: 400.0,
        height: 300.0,
        bundle_id: Some("ai.mvp-lab.cypher".into()),
        app_name: Some("Cypher".into()),
        focus_mode: FocusMode::Background,
        show_overlay: true,
    };
    assert_eq!(
        backend.perform_action_targeted(
            &DesktopAction::TypeText {
                text: "nope".into(),
                paste: None,
            },
            Some(&self_target),
            &policy,
            &cancel,
        ),
        Err(DesktopError::SelfBlocked { pid: self_pid })
    );

    let blocked_target = DesktopTarget {
        surface: None,
        ax_identity: None,
        pid: 8888,
        window_id: 998,
        origin_x: 0.0,
        origin_y: 0.0,
        width: 400.0,
        height: 300.0,
        bundle_id: Some("com.1password.1password".into()),
        app_name: Some("1Password".into()),
        focus_mode: FocusMode::Background,
        show_overlay: true,
    };
    assert_eq!(
        backend.perform_action_targeted(
            &DesktopAction::Click {
                x: 50.0,
                y: 50.0,
                button: MouseButton::Left,
                clicks: 1,
            },
            Some(&blocked_target),
            &policy,
            &cancel,
        ),
        Err(DesktopError::AppBlocked {
            bundle_id: "com.1password.1password".into(),
        })
    );

    // release_background_focus increments mock counter cleanly.
    backend.release_background_focus().unwrap();
    assert_eq!(backend.bg_focus_release_count(), 1);
}

#[test]
fn decision_prompt_sanitization_capping_and_window_surface_serde() {
    use cypher_desktop_control::{DecisionPrompt, SurfaceKind, UserDecision, WindowSurface};

    let prompt = DecisionPrompt::from_parts(
        UserDecision::Notifications,
        Some("  Notifications\n\tPrompt  "),
        &[
            "Not\nNow",
            "Enable Notifications",
            "not now", // duplicate (case-insensitive)
            "Button 3",
            "Button 4",
            "Button 5",
            "Button 6 should be capped",
        ],
    );
    assert_eq!(prompt.title.as_deref(), Some("Notifications Prompt"));
    assert_eq!(
        prompt.buttons,
        vec![
            "Not Now",
            "Enable Notifications",
            "Button 3",
            "Button 4",
            "Button 5"
        ]
    );
    assert!(
        prompt
            .summary
            .starts_with("Notifications Prompt (Not Now / Enable Notifications")
    );
    assert!(prompt.summary.chars().count() <= 160);

    // Fallback category heading when title is absent.
    let fallback = DecisionPrompt::from_parts(
        UserDecision::Location,
        Some("   \n\t "),
        &["Don't Allow", "Allow"],
    );
    assert_eq!(fallback.title, None);
    assert_eq!(fallback.summary, "Location (Don't Allow / Allow)");

    // WindowSurface serializes decisionPrompt when present and skips process-local serials.
    let surface = WindowSurface {
        root_id: 100,
        window_id: 101,
        kind: SurfaceKind::Sheet,
        blocking: true,
        focused_id: 101,
        decision: Some(UserDecision::Notifications),
        decision_prompt: Some(DecisionPrompt::from_parts(
            UserDecision::Notifications,
            Some("Notifications"),
            &["Not Now", "Enable Notifications"],
        )),
        epoch: 12345,
        stamp: 99,
        root_stamp: 77,
    };
    let json = serde_json::to_value(&surface).unwrap();
    assert_eq!(json["decision"], "notifications");
    assert_eq!(
        json["decisionPrompt"]["summary"],
        "Notifications (Not Now / Enable Notifications)"
    );
    assert!(json.get("epoch").is_none());
    assert!(json.get("stamp").is_none());
    assert!(json.get("rootStamp").is_none());
}

#[test]
fn screenshot_request_include_child_windows_defaults_true_and_roundtrips() {
    let req = ScreenshotRequest::window(42);
    assert!(req.include_child_windows);

    let req_no_children = ScreenshotRequest::window(42).with_include_child_windows(false);
    assert!(!req_no_children.include_child_windows);

    // Backwards-compatible serde when `includeChildWindows` is omitted.
    let parsed: ScreenshotRequest =
        serde_json::from_str(r#"{"target":{"kind":"window","window_id":42}}"#).unwrap();
    assert!(parsed.include_child_windows);
}

#[test]
fn text_splitting_preserves_unicode_surrogates_multiline_and_tabs() {
    use cypher_desktop_control::{TextInputSegment, split_text_for_cgevent};

    let segs = split_text_for_cgevent("Hello 世界 🚀\r\nLine 2\nLine 3\tDone\rEnd");
    assert_eq!(segs.len(), 9);
    assert!(
        matches!(&segs[0], TextInputSegment::Unicode(u) if String::from_utf16(u).unwrap() == "Hello 世界 🚀")
    );
    assert_eq!(segs[1], TextInputSegment::Return); // \r\n collapsed to one Return
    assert!(
        matches!(&segs[2], TextInputSegment::Unicode(u) if String::from_utf16(u).unwrap() == "Line 2")
    );
    assert_eq!(segs[3], TextInputSegment::Return);
    assert!(
        matches!(&segs[4], TextInputSegment::Unicode(u) if String::from_utf16(u).unwrap() == "Line 3")
    );
    assert_eq!(segs[5], TextInputSegment::Tab);
    assert!(
        matches!(&segs[6], TextInputSegment::Unicode(u) if String::from_utf16(u).unwrap() == "Done")
    );
    assert_eq!(segs[7], TextInputSegment::Return);
    assert!(
        matches!(&segs[8], TextInputSegment::Unicode(u) if String::from_utf16(u).unwrap() == "End")
    );

    // Long emoji sequence never exceeds 20 UTF-16 code units per chunk and never splits surrogate pairs.
    let emoji_line = "🚀".repeat(25);
    let emoji_segs = split_text_for_cgevent(&emoji_line);
    let mut reconstructed = String::new();
    for seg in emoji_segs {
        match seg {
            TextInputSegment::Unicode(u) => {
                assert!(u.len() <= 20);
                reconstructed.push_str(&String::from_utf16(&u).unwrap());
            }
            _ => panic!("unexpected non-unicode segment"),
        }
    }
    assert_eq!(reconstructed, emoji_line);
}

#[test]
fn system_hotkey_allowlist_permits_common_shortcuts_and_blocks_destructive_chords() {
    use cypher_desktop_control::system::is_eligible_system_hotkey;

    for allowed in [
        "cmd+d",
        "cmd+b",
        "cmd+e",
        "cmd+i",
        "cmd+j",
        "cmd+o",
        "cmd+u",
        "cmd+y",
        "cmd+l",
        "cmd+f",
        "cmd+t",
        "cmd+n",
        "cmd+w",
        "cmd+a",
        "cmd+c",
        "cmd+v",
        "cmd+z",
        "cmd+r",
        "cmd+g",
        "cmd+s",
        "cmd+k",
        "cmd+0",
        "cmd+1",
        "cmd+9",
        "cmd+-",
        "cmd+=",
        "cmd++",
        "cmd+[",
        "cmd+]",
        "cmd+,",
        "cmd+.",
        "cmd+/",
        "cmd+return",
        "cmd+left",
        "cmd+right",
        "cmd+home",
        "cmd+end",
        "cmd+shift+d",
        "cmd+shift+b",
        "cmd+shift+e",
        "cmd+shift+i",
        "cmd+shift+o",
        "cmd+shift+u",
        "cmd+shift+y",
        "cmd+shift+z",
        "cmd+shift+g",
        "cmd+shift+t",
        "cmd+shift+n",
        "cmd+shift+left",
        "cmd+opt+f",
        "cmd+opt+l",
        "return",
        "tab",
        "shift+tab",
        "space",
        "backspace",
        "forwarddelete",
        "esc",
        "left",
        "right",
        "up",
        "down",
        "shift+left",
        "opt+left",
        "opt+shift+right",
        "opt+backspace",
        "home",
        "end",
        "pageup",
        "pagedown",
        "ctrl+a",
        "ctrl+e",
        "ctrl+tab",
        "ctrl+shift+tab",
    ] {
        let spec = HotkeySpec::parse(allowed).unwrap();
        assert!(
            is_eligible_system_hotkey(&spec),
            "expected '{allowed}' to be allowed for system keyboard input"
        );
    }

    for blocked in [
        "cmd+q",
        "cmd+shift+q",
        "cmd+opt+esc",
        "ctrl+cmd+q",
        "cmd+h",
        "cmd+opt+h",
        "cmd+m",
        "cmd+opt+m",
        "cmd+tab",
        "cmd+shift+tab",
        "cmd+space",
        "cmd+opt+space",
        "cmd+shift+space",
        "cmd+backspace",
        "cmd+forwarddelete",
        "cmd+shift+backspace",
        "cmd+shift+forwarddelete",
        "cmd+esc",
        "cmd+shift+esc",
        "opt+esc",
        "shift+esc",
        "cmd+shift+3",
        "cmd+shift+4",
        "cmd+shift+5",
        "cmd+shift+6",
        "ctrl+up",
        "ctrl+down",
        "ctrl+left",
        "ctrl+right",
        "fn+return",
        "cmd+f1",
        "cmd+f5",
    ] {
        let spec = HotkeySpec::parse(blocked).unwrap();
        assert!(
            !is_eligible_system_hotkey(&spec),
            "expected destructive/OS chord '{blocked}' to be blocked"
        );
    }
}

#[test]
fn system_input_structural_verification_multi_window_activation_idle_esc_and_capabilities() {
    use cypher_desktop_control::system::{SystemInput, SystemResult, VisualFrame};
    use std::time::Instant;

    let self_pid = 42_000;
    let policy = AccessPolicy::with_exclude_pid(self_pid);

    let mut decoy = make_window(
        10,
        5_001,
        "Decoy",
        Some("com.example.Decoy"),
        Rect::new(0.0, 0.0, 800.0, 600.0),
    );
    decoy.is_focused = true;
    // Target app has TWO visible windows (multi-window activation must succeed!).
    let maps_win1 = make_window(
        20,
        5_002,
        "Maps",
        Some("com.apple.Maps"),
        Rect::new(50.0, 50.0, 800.0, 600.0),
    );
    let maps_win2 = make_window(
        21,
        5_002,
        "Maps — Directions",
        Some("com.apple.Maps"),
        Rect::new(100.0, 100.0, 700.0, 500.0),
    );

    let backend = MockDesktopBackend::new().with_windows(vec![
        decoy.clone(),
        maps_win1.clone(),
        maps_win2.clone(),
    ]);

    let make_frame = |backend: &MockDesktopBackend, win: &WindowInfo| -> VisualFrame {
        let req = ScreenshotRequest::window(win.window_id);
        let image = backend.capture_screenshot(&req, &policy).unwrap();
        let env = backend.system_environment(win).unwrap();
        VisualFrame {
            generation: 1,
            observed: Instant::now(),
            environment: env,
            request: req,
            image,
        }
    };

    // 1. Multi-window activation + one-step dispatch + non-byte-equality tolerance:
    //    Change screenshot bytes AND bump activity while model was "thinking".
    let frame = make_frame(&backend, &maps_win2);
    backend.set_screenshot_bytes(Some(vec![1, 2, 3, 4, 5, 6, 7, 8])); // Simulated blinking cursor / map tile update!
    backend.sink.lock().unwrap().activity += 5; // Simulated 1px user mouse wiggle during LLM think time!
    let shots_before = backend.recorded_screenshots().len();

    let cancel = CancellationToken::new();
    let auth = || true;
    let res = backend
        .perform_system_input(&SystemInput {
            window: &maps_win2,
            action: &DesktopAction::Click {
                x: 250.0,
                y: 250.0,
                button: MouseButton::Left,
                clicks: 2, // Double-click!
            },
            policy: &policy,
            cancel: &cancel,
            frame: &frame,
            authorized: &auth,
        })
        .expect("multi-window activation + double click should succeed without byte equality");
    assert_eq!(res, SystemResult::Dispatched);
    // Must NOT have re-captured screenshot for byte-for-byte comparison!
    assert_eq!(backend.recorded_screenshots().len(), shots_before);
    assert_eq!(backend.frontmost_pid().unwrap(), Some(maps_win2.pid));
    {
        let sink = backend.sink.lock().unwrap();
        assert_eq!(sink.activations, 1);
        assert_eq!(sink.events.len(), 4);
        assert_eq!(sink.events[0].kind, "down");
        assert_eq!(sink.events[0].click_state, 1);
        assert_eq!(sink.events[1].kind, "up");
        assert_eq!(sink.events[1].click_state, 1);
        assert_eq!(sink.events[2].kind, "down");
        assert_eq!(sink.events[2].click_state, 2);
        assert_eq!(sink.events[3].kind, "up");
        assert_eq!(sink.events[3].click_state, 2);
    }

    // 2. Right-click, Unicode+multiline TypeText, and Cmd+F Hotkey (WITHOUT focused AXTextField / editor == 0!).
    backend.sink.lock().unwrap().events.clear();
    backend.sink.lock().unwrap().editor = 0; // No AXTextField focused!
    let frame_front = make_frame(&backend, &maps_win2);

    assert_eq!(
        backend
            .perform_system_input(&SystemInput {
                window: &maps_win2,
                action: &DesktopAction::Click {
                    x: 300.0,
                    y: 300.0,
                    button: MouseButton::Right,
                    clicks: 1,
                },
                policy: &policy,
                cancel: &cancel,
                frame: &frame_front,
                authorized: &auth,
            })
            .unwrap(),
        SystemResult::Dispatched
    );
    assert_eq!(
        backend
            .perform_system_input(&SystemInput {
                window: &maps_win2,
                action: &DesktopAction::Hotkey {
                    spec: HotkeySpec::parse("cmd+f").unwrap(),
                },
                policy: &policy,
                cancel: &cancel,
                frame: &frame_front,
                authorized: &auth,
            })
            .unwrap(),
        SystemResult::Dispatched
    );
    assert_eq!(
        backend
            .perform_system_input(&SystemInput {
                window: &maps_win2,
                action: &DesktopAction::TypeText {
                    text: "伦敦 🚀\n第二行".into(),
                    paste: None,
                },
                policy: &policy,
                cancel: &cancel,
                frame: &frame_front,
                authorized: &auth,
            })
            .unwrap(),
        SystemResult::Dispatched
    );
    {
        let sink = backend.sink.lock().unwrap();
        // Right click (2) + Cmd+F (2) + Unicode line 1 (2) + Return (2) + Unicode line 2 (2) = 10 events
        assert_eq!(sink.events.len(), 10);
        assert_eq!(sink.events[0].button, MouseButton::Right);
        assert_eq!(sink.events[1].button, MouseButton::Right);
        assert_eq!(sink.events[2].kind, "keyDown");
        assert_eq!(sink.events[2].code, 0x03); // 'f'
        assert_eq!(sink.events[2].flags, KeyModifier::Command.cg_event_flag());
        assert_eq!(sink.events[6].kind, "keyDown");
        assert_eq!(sink.events[6].code, 0x24); // Return for '\n'
    }

    // 3. Pre-dispatch short idle wait: briefly busy then idle -> Dispatched.
    backend.sink.lock().unwrap().events.clear();
    backend.sink.lock().unwrap().busy_polls_before_idle = 2;
    let res_wait = backend
        .perform_system_input(&SystemInput {
            window: &maps_win2,
            action: &DesktopAction::MoveMouse { x: 260.0, y: 260.0 },
            policy: &policy,
            cancel: &cancel,
            frame: &frame_front,
            authorized: &auth,
        })
        .unwrap();
    assert_eq!(res_wait, SystemResult::Dispatched);

    // 4. Physical Esc during pre-dispatch idle wait aborts immediately (does not wait 1.5s).
    let esc_cancel = CancellationToken::new();
    {
        let mut sink = backend.sink.lock().unwrap();
        sink.busy = true;
        sink.cancel_after_busy_polls = Some((2, esc_cancel.clone()));
    }
    let t0 = Instant::now();
    let esc_res = backend.perform_system_input(&SystemInput {
        window: &maps_win2,
        action: &DesktopAction::MoveMouse { x: 260.0, y: 260.0 },
        policy: &policy,
        cancel: &esc_cancel,
        frame: &frame_front,
        authorized: &auth,
    });
    assert!(matches!(esc_res, Err(DesktopError::Aborted { .. })));
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(500),
        "Esc must abort idle wait immediately, took {:?}",
        t0.elapsed()
    );

    // 5. Continuous user activity past idle wait returns recoverable UserActive with 0 events.
    backend.sink.lock().unwrap().events.clear();
    let user_active_res = backend
        .perform_system_input(&SystemInput {
            window: &maps_win2,
            action: &DesktopAction::MoveMouse { x: 260.0, y: 260.0 },
            policy: &policy,
            cancel: &cancel,
            frame: &frame_front,
            authorized: &auth,
        })
        .unwrap();
    assert_eq!(user_active_res, SystemResult::UserActive);
    assert!(backend.sink.lock().unwrap().events.is_empty());
    backend.sink.lock().unwrap().busy = false;

    // 6. Mid-drag user interference aborts immediately and releases held RIGHT mouse button via cleanup!
    backend.sink.lock().unwrap().events.clear();
    backend.sink.lock().unwrap().intervene_after = Some(3);
    let drag_res = backend
        .perform_system_input(&SystemInput {
            window: &maps_win2,
            action: &DesktopAction::Drag {
                from_x: 200.0,
                from_y: 200.0,
                to_x: 400.0,
                to_y: 350.0,
                button: MouseButton::Right,
                duration_ms: 160,
            },
            policy: &policy,
            cancel: &cancel,
            frame: &frame_front,
            authorized: &auth,
        })
        .unwrap();
    assert_eq!(drag_res, SystemResult::Interrupted);
    {
        let mut sink = backend.sink.lock().unwrap();
        sink.intervene_after = None;
        let last = sink
            .events
            .last()
            .expect("cleanup up event must be recorded");
        assert_eq!(last.kind, "up");
        assert_eq!(last.button, MouseButton::Right);
        assert!(last.cleanup, "final release event must be cleanup up");
    }

    // 7. Activation that moves/resizes window returns Reobserve with 0 action events.
    backend.focus_window(decoy.window_id, &policy).unwrap();
    let frame_bg = make_frame(&backend, &maps_win2);
    backend.sink.lock().unwrap().events.clear();
    backend.sink.lock().unwrap().activate_geometry_changes = true;
    let reobs = backend
        .perform_system_input(&SystemInput {
            window: &maps_win2,
            action: &DesktopAction::Click {
                x: 250.0,
                y: 250.0,
                button: MouseButton::Left,
                clicks: 1,
            },
            policy: &policy,
            cancel: &cancel,
            frame: &frame_bg,
            authorized: &auth,
        })
        .unwrap();
    assert_eq!(reobs, SystemResult::Reobserve);
    assert!(backend.sink.lock().unwrap().events.is_empty());
    backend.sink.lock().unwrap().activate_geometry_changes = false;

    // 8. Structural verification catches moved window before sending input -> Reobserve.
    let moved_res = backend
        .perform_system_input(&SystemInput {
            window: &maps_win2, // old bounds before +20 shift above!
            action: &DesktopAction::Click {
                x: 250.0,
                y: 250.0,
                button: MouseButton::Left,
                clicks: 1,
            },
            policy: &policy,
            cancel: &cancel,
            frame: &frame_bg,
            authorized: &auth,
        })
        .unwrap();
    assert_eq!(moved_res, SystemResult::Reobserve);
}

#[test]
fn open_app_multi_window_metadata_bg_click_focus_and_present_window_for_user() {
    use cypher_desktop_control::{DeliveryRoute, DesktopTarget, FocusMode};

    let self_pid = 42_000;
    let policy = AccessPolicy::with_exclude_pid(self_pid);
    let cancel = CancellationToken::new();

    let mut decoy = make_window(
        10,
        5_001,
        "Decoy",
        Some("com.example.Decoy"),
        Rect::new(0.0, 0.0, 800.0, 600.0),
    );
    decoy.is_focused = true;
    let notes1 = make_window(
        20,
        5_002,
        "Notes",
        Some("com.apple.Notes"),
        Rect::new(50.0, 50.0, 600.0, 500.0),
    );
    let notes2 = make_window(
        21,
        5_002,
        "Notes",
        Some("com.apple.Notes"),
        Rect::new(100.0, 100.0, 600.0, 500.0),
    );
    let op = make_window(
        30,
        5_003,
        "1Password",
        Some("com.1password.1password"),
        Rect::new(0.0, 0.0, 500.0, 400.0),
    );

    let backend = MockDesktopBackend::new().with_windows(vec![
        decoy.clone(),
        notes1.clone(),
        notes2.clone(),
        op.clone(),
    ]);

    // 1. open_app exposes preferred_window_id and all visible_window_ids cleanly.
    let opened = backend
        .open_app_with_options(
            &AppTargetQuery {
                app_name: Some("Notes".into()),
                bundle_id: None,
            },
            false,
            &policy,
        )
        .unwrap();
    assert_eq!(opened.preferred_window_id, Some(20));
    assert_eq!(opened.visible_window_ids, vec![20, 21]);

    // 2. Background click reports focus_confirmed: Some(false) without failing when focus wasn't confirmed.
    backend.set_bg_click_focus_confirmed(Some(false));
    let target = DesktopTarget::from_window(&notes1, FocusMode::Background);
    let click = backend
        .perform_action_targeted(
            &DesktopAction::Click {
                x: 150.0,
                y: 150.0,
                button: MouseButton::Left,
                clicks: 1,
            },
            Some(&target),
            &policy,
            &cancel,
        )
        .expect("unconfirmed background focus must NOT return an error");
    assert_eq!(click.delivery_route, Some(DeliveryRoute::BackgroundPid));
    assert_eq!(click.focus_confirmed, Some(false));
    assert!(click.requires_observation);

    // 3. present_window_for_user brings requested window to front & enforces SelfBlocked / AppBlocked.
    assert_eq!(
        backend.present_window_for_user(self_pid, None, &policy),
        Err(DesktopError::SelfBlocked { pid: self_pid })
    );
    assert_eq!(
        backend.present_window_for_user(op.pid, Some(op.window_id), &policy),
        Err(DesktopError::AppBlocked {
            bundle_id: "com.1password.1password".into()
        })
    );
    backend
        .present_window_for_user(notes2.pid, Some(notes2.window_id), &policy)
        .expect("present_window_for_user should succeed for approved window");
    assert_eq!(
        backend.recorded_present_windows(),
        vec![(notes2.pid, Some(notes2.window_id))]
    );
    assert_eq!(backend.frontmost_pid().unwrap(), Some(notes2.pid));
}

#[test]
fn ax_format_compact_for_model_emits_image_coords_and_enforces_byte_budget() {
    use cypher_desktop_control::{
        INSPECT_UI_OUTLINE_MAX_BYTES, MAX_OUTLINE_NODE_TEXT_CHARS, POST_ACTION_OUTLINE_MAX_BYTES,
        ScreenshotCoordinateSpace, UiTreeSnapshot,
    };

    // Retina 2x window (1000x800 logical at origin (100, 50)) -> downscaled to 1280x1024 image.
    let win_bounds = Rect::new(100.0, 50.0, 1000.0, 800.0);
    let space = ScreenshotCoordinateSpace::compute(win_bounds, 2.0, 1280).unwrap();
    assert_eq!(space.image_width, 1280);
    assert_eq!(space.image_height, 1024);

    // Build a realistic tree containing:
    // - enabled button, disabled interactive text field (Catalyst/SwiftUI style),
    //   secure password field (must NEVER expose coords or value),
    //   off-screen button (outside image bounds -> no coords),
    //   long multiline static text (>120 chars), and an AXRow with bounds.
    let mut disabled_from = UiNode::new("AXTextField")
        .with_title("From")
        .with_bounds(Rect::new(200.0, 150.0, 200.0, 40.0)); // center (300, 170) -> img (256, 154)
    disabled_from.enabled = false;

    let secure_pw = UiNode::new("AXSecureTextField")
        .with_title("Password")
        .with_value("top-secret-password")
        .with_bounds(Rect::new(200.0, 220.0, 200.0, 30.0));

    let submit_btn = UiNode::new("AXButton")
        .with_title("Go")
        .with_actions(["AXPress"])
        .with_bounds(Rect::new(500.0, 400.0, 100.0, 50.0)); // center (550, 425) -> img (576, 480)

    let offscreen_btn = UiNode::new("AXButton")
        .with_title("Offscreen")
        .with_bounds(Rect::new(1500.0, 900.0, 80.0, 30.0)); // outside window

    let row = UiNode::new("AXRow")
        .with_label("Northern Line · 30 min")
        .with_bounds(Rect::new(150.0, 500.0, 300.0, 60.0)); // center (300, 530) -> img (256, 614)

    let long_static =
        UiNode::new("AXStaticText").with_value(format!("Line1\nLine2\r\n{}", "A".repeat(200)));

    let root = UiNode::new("AXWindow")
        .with_title("Maps")
        .with_bounds(win_bounds)
        .with_children(vec![
            disabled_from,
            secure_pw,
            submit_btn,
            offscreen_btn,
            row,
            long_static,
        ]);

    let pruned = prune_and_cap_tree(
        root,
        1,
        900,
        Some(42),
        Some("com.apple.Maps"),
        &AxInspectOptions::default(),
    );
    let snap = UiTreeSnapshot {
        generation: 1,
        pid: 900,
        window_id: Some(42),
        bundle_id: Some("com.apple.Maps".into()),
        app_name: "Maps".into(),
        root: pruned.root,
        node_count: pruned.node_count,
        ref_count: pruned.ref_count,
        truncated: pruned.truncated,
    };

    // Without coordinate space: NO @(x,y) emitted.
    let (no_space_outline, no_space_trunc) =
        snap.format_compact_for_model(None, POST_ACTION_OUTLINE_MAX_BYTES);
    assert!(!no_space_trunc);
    assert!(!no_space_outline.contains("@("));
    assert!(!no_space_outline.contains("top-secret-password"));

    // With matching coordinate space: exact integer image pixels @(x,y) emitted for interactive,
    // disabled-interactive, and row nodes, NEVER for AXSecureTextField or off-screen nodes.
    let (outline, truncated) =
        snap.format_compact_for_model(Some(&space), POST_ACTION_OUTLINE_MAX_BYTES);
    assert!(!truncated);
    assert!(
        outline.contains("[e1] AXTextField \"From\" [disabled] @(256,154)"),
        "disabled AXTextField must emit exact image-pixel center:\n{outline}"
    );
    assert!(
        outline.contains("[e3] AXButton \"Go\" @(576,480)"),
        "enabled AXButton must emit exact image-pixel center:\n{outline}"
    );
    assert!(
        outline.contains("AXRow (Northern Line · 30 min) @(256,614)"),
        "AXRow must emit exact image-pixel center:\n{outline}"
    );
    let pw_line = outline
        .lines()
        .find(|l| l.contains("AXSecureTextField"))
        .expect("AXSecureTextField line present");
    assert!(
        !pw_line.contains("@("),
        "secure field must never emit @(x,y): {pw_line}"
    );
    assert!(!pw_line.contains("top-secret-password"));
    let offscreen_line = outline
        .lines()
        .find(|l| l.contains("Offscreen"))
        .expect("Offscreen button line present");
    assert!(
        !offscreen_line.contains("@("),
        "out-of-image bounds must not emit @(x,y): {offscreen_line}"
    );
    let static_line = outline
        .lines()
        .find(|l| l.contains("AXStaticText"))
        .expect("AXStaticText line present");
    assert!(
        static_line.contains("Line1 Line2 ") && static_line.contains('…'),
        "long multiline text should normalize newlines and truncate cleanly: {static_line}"
    );
    // Value inside val="..." must be capped to MAX_OUTLINE_NODE_TEXT_CHARS chars.
    let val_start = static_line.find("val=\"").unwrap() + 5;
    let val_end = static_line[val_start..].find('"').unwrap() + val_start;
    assert!(
        static_line[val_start..val_end].chars().count() <= MAX_OUTLINE_NODE_TEXT_CHARS,
        "single-node value exceeded MAX_OUTLINE_NODE_TEXT_CHARS"
    );

    // Byte budget priority test: 150 huge static text items followed by a crucial bottom button.
    let mut big_children: Vec<UiNode> = (0..150)
        .map(|i| {
            UiNode::new("AXStaticText").with_value(format!(
                "Route step {i}: {}",
                "detailed transit instruction ".repeat(6)
            ))
        })
        .collect();
    big_children.push(
        UiNode::new("AXButton")
            .with_title("Start Navigation")
            .with_actions(["AXPress"])
            .with_bounds(Rect::new(500.0, 700.0, 140.0, 40.0)),
    );
    let big_pruned = prune_and_cap_tree(
        UiNode::new("AXWindow")
            .with_title("Big List")
            .with_children(big_children),
        2,
        900,
        Some(42),
        Some("com.apple.Maps"),
        &AxInspectOptions::default(),
    );
    let big_snap = UiTreeSnapshot {
        generation: 2,
        pid: 900,
        window_id: Some(42),
        bundle_id: Some("com.apple.Maps".into()),
        app_name: "Maps".into(),
        root: big_pruned.root,
        node_count: big_pruned.node_count,
        ref_count: big_pruned.ref_count,
        truncated: big_pruned.truncated,
    };
    let (capped_post, post_trunc) =
        big_snap.format_compact_for_model(Some(&space), POST_ACTION_OUTLINE_MAX_BYTES);
    assert!(post_trunc, "large tree must trigger budget truncation");
    assert!(
        capped_post.len() <= POST_ACTION_OUTLINE_MAX_BYTES,
        "post-action outline must stay <= {} bytes, got {}",
        POST_ACTION_OUTLINE_MAX_BYTES,
        capped_post.len()
    );
    assert!(
        capped_post.contains("Start Navigation") && capped_post.contains("@("),
        "interactive button at the end of a huge static list must be prioritized and kept:\n{capped_post}"
    );
    assert!(
        capped_post.contains("... (omitted ") && capped_post.contains("desktop_inspect_ui"),
        "truncated outline must include omission footer:\n{capped_post}"
    );

    let (capped_inspect, inspect_trunc) =
        big_snap.format_compact_for_model(Some(&space), INSPECT_UI_OUTLINE_MAX_BYTES);
    assert!(inspect_trunc);
    assert!(capped_inspect.len() <= INSPECT_UI_OUTLINE_MAX_BYTES);
}

#[test]
fn cancellation_token_child_tracks_parent_without_cancelling_parent() {
    let parent = CancellationToken::new();
    let child1 = parent.child();
    let child2 = parent.child();
    assert!(!parent.is_cancelled());
    assert!(!child1.is_cancelled());

    child1.cancel("soft timeout");
    assert!(child1.is_cancelled());
    assert_eq!(child1.reason().as_deref(), Some("soft timeout"));
    assert!(
        !parent.is_cancelled(),
        "cancelling child must never cancel parent"
    );
    assert!(
        !child2.is_cancelled(),
        "cancelling sibling must not cancel sibling"
    );

    parent.cancel("physical Esc");
    assert!(parent.is_cancelled());
    assert!(
        child2.is_cancelled(),
        "cancelling parent must immediately cancel child"
    );
    assert_eq!(child2.reason().as_deref(), Some("physical Esc"));
}
